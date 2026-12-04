//! Active-console CCD placement for daemon-leased monitors.
mod ccd;
mod journal;

use crate::{DriverIdentity, Session};
use anyhow::{Context, Result, bail, ensure};
use ccd::{Config, TopologyLock, status, verify_gdi};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::ERROR_BAD_CONFIGURATION;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    fn horizontal(self) -> (i64, i64) {
        let x = i64::from(self.x);
        (x, x + i64::from(self.width))
    }

    fn vertical(self) -> (i64, i64) {
        let y = i64::from(self.y);
        (y, y + i64::from(self.height))
    }

    fn shared_edge(self, other: Self) -> i64 {
        let (left, right) = self.horizontal();
        let (top, bottom) = self.vertical();
        let (other_left, other_right) = other.horizontal();
        let (other_top, other_bottom) = other.vertical();
        if right == other_left || left == other_right {
            (bottom.min(other_bottom) - top.max(other_top)).max(0)
        } else if bottom == other_top || top == other_bottom {
            (right.min(other_right) - left.max(other_left)).max(0)
        } else {
            0
        }
    }

    fn overlaps(self, other: Self) -> bool {
        let (a_left, a_right) = self.horizontal();
        let (a_top, a_bottom) = self.vertical();
        let (b_left, b_right) = other.horizontal();
        let (b_top, b_bottom) = other.vertical();
        a_left.max(b_left) < a_right.min(b_right) && a_top.max(b_top) < a_bottom.min(b_bottom)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Path {
    pub adapter_instance: String,
    pub monitor_path: String,
    pub gdi_name: String,
    pub connector: u32,
    pub edid: Option<(u16, u16)>,
    pub output_technology: i32,
    pub available: bool,
    pub clone_group: Option<u16>,
    pub source: (u64, u32),
    pub target: (u64, u32),
    pub bounds: Rect,
    pub mode: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Snapshot {
    pub paths: Vec<Path>,
}

// Try both ends of every original edge at each length. Touching other edges is
// allowed. The hidden rectangle may never intersect an original desktop area.
fn candidates(hidden: Rect, originals: &[Rect], shared: u32) -> Vec<(i32, i32)> {
    let mut positions = Vec::new();
    let width = i64::from(hidden.width);
    let height = i64::from(hidden.height);
    let edge = i64::from(shared);
    assert!(shared > 0);

    for original in originals {
        let (left, right) = original.horizontal();
        let (top, bottom) = original.vertical();
        let mut append = |x: i64, y: i64| {
            if let (Ok(x), Ok(y)) = (i32::try_from(x), i32::try_from(y)) {
                let rect = Rect { x, y, ..hidden };
                if (x, y) != (0, 0)
                    && rect.horizontal().1 <= i64::from(i32::MAX)
                    && rect.vertical().1 <= i64::from(i32::MAX)
                    && !positions.contains(&(x, y))
                    && originals.iter().all(|original| {
                        !rect.overlaps(*original) && rect.shared_edge(*original) <= edge
                    })
                {
                    positions.push((x, y));
                }
            }
        };
        if edge <= height.min(bottom - top) {
            for y in [top - height + edge, bottom - edge] {
                append(left - width, y);
                append(right, y);
            }
        }
        if edge <= width.min(right - left) {
            for x in [left - width + edge, right - edge] {
                append(x, top - height);
                append(x, bottom);
            }
        }
    }
    positions
}

const EDID_PRODUCT_BASE: u16 = 0xB500;
const MAX_MODE_DIMENSION: u32 = 3840;
const EDID_MANUFACTURER_CID: u16 = (3 << 10) | (9 << 5) | 4;
type Endpoint = (u64, u32);

impl Path {
    fn slot(&self, instance: &str) -> Result<Option<u8>> {
        if !self.adapter_instance.eq_ignore_ascii_case(instance) {
            return Ok(None);
        }
        let (manufacturer, product) = self
            .edid
            .context("Backstage target has no valid EDID IDs")?;
        let slot = product
            .checked_sub(EDID_PRODUCT_BASE)
            .filter(|slot| (1..=8).contains(slot))
            .with_context(|| format!("Invalid Backstage EDID product code {product:#06x}"))?;
        // CCD's connector instance numbers the targets of a connector type.
        // The driver's per-slot EDID product code identifies the slot.
        ensure!(
            manufacturer == EDID_MANUFACTURER_CID
                || manufacturer == EDID_MANUFACTURER_CID.swap_bytes(),
            "Invalid Backstage EDID manufacturer {manufacturer:#06x} for slot {slot}"
        );
        ensure!(
            self.available && !self.monitor_path.is_empty(),
            "Backstage CCD target for slot {slot} is unavailable or has no monitor path"
        );
        ensure!(
            (1..=MAX_MODE_DIMENSION).contains(&self.bounds.width)
                && (1..=MAX_MODE_DIMENSION).contains(&self.bounds.height),
            "Invalid Backstage CCD bounds {}x{} for slot {slot}",
            self.bounds.width,
            self.bounds.height
        );
        Ok(Some(slot as u8))
    }

    fn physical(&self) -> bool {
        // Indirect, remote, forced, and unclassified paths cannot serve as
        // positive evidence of a physical console.
        self.available
            && !self.monitor_path.is_empty()
            && matches!(
                DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY(self.output_technology),
                DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HD15
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_SVIDEO
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_COMPOSITE_VIDEO
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_COMPONENT_VIDEO
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DVI
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_D_JPN
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_SDI
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EXTERNAL
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_SDTVDONGLE
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_USB_TUNNEL
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
            )
    }
}

impl Snapshot {
    fn adapter_slots(&self, instance: &str) -> Result<BTreeMap<u8, &Path>> {
        let mut owned = BTreeMap::new();
        for path in &self.paths {
            if let Some(slot) = path.slot(instance)? {
                ensure!(
                    owned.insert(slot, path).is_none(),
                    "Ambiguous Backstage slot {slot}"
                );
            }
        }
        Ok(owned)
    }

    fn physical_console(&self, instance: &str) -> Result<bool> {
        for path in &self.paths {
            if !path.adapter_instance.eq_ignore_ascii_case(instance)
                && path.physical()
                && verify_gdi(path)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn separate_desktop(&self, path: &Path) -> bool {
        self.paths.iter().all(|other| {
            std::ptr::eq(path, other)
                || (path.source != other.source
                    && !path.gdi_name.eq_ignore_ascii_case(&other.gdi_name)
                    && !path.bounds.overlaps(other.bounds)
                    && (path.clone_group.is_none() || path.clone_group != other.clone_group))
        })
    }

    fn independent(&self, path: &Path) -> bool {
        (path.bounds.x, path.bounds.y) != (0, 0) && self.separate_desktop(path)
    }

    fn leased_slots(&self, instance: &str, expected: &[u8]) -> Result<BTreeMap<u8, &Path>> {
        let requested: BTreeSet<u8> = expected.iter().copied().collect();
        ensure!(
            requested.len() == expected.len(),
            "A Backstage lease slot was requested twice"
        );
        let selected: BTreeMap<_, _> = self
            .adapter_slots(instance)?
            .into_iter()
            .filter(|(slot, _)| requested.contains(slot))
            .collect();
        ensure!(
            selected.len() == requested.len(),
            "A leased Backstage slot is inactive"
        );
        Ok(selected)
    }

    fn protected<'a>(&'a self, targets: &'a BTreeSet<Endpoint>) -> impl Iterator<Item = &'a Path> {
        self.paths
            .iter()
            .filter(|path| !targets.contains(&path.target))
    }

    fn same_protected_paths(&self, other: &Self, leased_targets: &BTreeSet<Endpoint>) -> bool {
        self.protected(leased_targets)
            .eq(other.protected(leased_targets))
    }

    fn validate(&self, instance: &str, expected: &[u8]) -> Result<BTreeMap<u8, &Path>> {
        let owned = self.leased_slots(instance, expected)?;
        ensure!(
            self.physical_console(instance)?,
            "No verified physical console display"
        );
        for path in owned.values() {
            ensure!(
                self.independent(path),
                "Backstage display is primary or shares a desktop source or region"
            );
            ensure!(
                verify_gdi(path)?,
                "Backstage CCD and GDI source bounds disagree"
            );
        }
        Ok(owned)
    }

    fn source_group(&self, source: Endpoint) -> Vec<&Path> {
        self.paths
            .iter()
            .filter(|path| path.source == source)
            .collect()
    }

    fn move_source(&mut self, source: Endpoint, (x, y): (i32, i32)) {
        for path in self.paths.iter_mut().filter(|path| path.source == source) {
            path.bounds.x = x;
            path.bounds.y = y;
        }
    }
}

fn utf16(value: &[u16]) -> Result<String> {
    let end = value
        .iter()
        .position(|&unit| unit == 0)
        .context("Unterminated Windows string")?;
    Ok(String::from_utf16(&value[..end])?)
}

fn require_console() -> Result<()> {
    ensure!(
        Session::read()?.is_active_console(),
        "Interactive console is unavailable"
    );
    Ok(())
}

/// Include daemon display-on and graphics-loss events when determining whether
/// the console is ready. A false observation restarts the stabilization period.
#[derive(Default)]
pub struct ResumeGate {
    ready_since: Option<Instant>,
}

impl ResumeGate {
    pub fn observe(&mut self, now: Instant, console_ready: bool) -> bool {
        if !console_ready {
            self.ready_since = None;
            return false;
        }
        now.saturating_duration_since(*self.ready_since.get_or_insert(now))
            >= Duration::from_secs(3)
    }
}

/// Opaque CCD observation taken immediately before plugging a monitor.
pub struct Baseline(Snapshot);

impl Baseline {
    fn repairs(
        &self,
        current: &Snapshot,
        instance: &str,
        owned: &BTreeMap<u8, &Path>,
        targets: &BTreeSet<Endpoint>,
    ) -> Result<Vec<journal::Repair>> {
        let prior = self.0.adapter_slots(instance)?;
        let mut new_slots = 0;
        for (slot, path) in owned {
            if let Some(previous) = prior.get(slot) {
                ensure!(
                    previous.target == path.target && previous.monitor_path == path.monitor_path,
                    "An existing Backstage slot changed identity during plug"
                );
            } else {
                new_slots += 1;
            }
        }
        ensure!(
            new_slots > 0,
            "No new leased Backstage slot appeared during plug"
        );
        journal::plug_repairs(&self.0, current, instance, targets)
    }
}

/// One independent physical desktop region verified against GDI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysicalMonitor {
    pub bounds: Rect,
    pub primary: bool,
}

/// Equality covers the observed CCD identity and mode of all active paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedLayout {
    snapshot: Snapshot,
    slots: BTreeMap<u8, (Endpoint, Rect)>,
}

impl VerifiedLayout {
    pub fn bounds(&self, slot: u8) -> Option<Rect> {
        self.slots.get(&slot).map(|(_, bounds)| *bounds)
    }

    /// Exact monitor device interface of this verified CCD target.
    pub fn monitor_interface(&self, slot: u8) -> Option<&str> {
        let (target, _) = self.slots.get(&slot)?;
        self.snapshot
            .paths
            .iter()
            .find(|path| path.target == *target)
            .map(|path| path.monitor_path.as_str())
    }

    /// Compare to a layout from before a single controlled unplug. Every
    /// remaining active path and verified slot must match the earlier layout.
    pub fn agrees_after_unplug(&self, previous: &Self, removed_slot: u8) -> bool {
        let Some((target, _)) = previous.slots.get(&removed_slot) else {
            return false;
        };
        previous
            .slots
            .iter()
            .filter(|(slot, _)| **slot != removed_slot)
            .eq(&self.slots)
            && previous
                .snapshot
                .paths
                .iter()
                .filter(|path| path.target != *target)
                .eq(&self.snapshot.paths)
    }
}

/// Serializes CCD writes through the journal. The daemon serializes lease changes,
/// stops coordinate I/O and hides managed windows before repairing a changed layout
/// or releasing leases in response to display loss.
pub struct Topology {
    journal_path: PathBuf,
}

impl Topology {
    pub fn new(journal_path: impl Into<PathBuf>) -> Self {
        Self {
            journal_path: journal_path.into(),
        }
    }

    pub fn capture_baseline(&self, driver: &DriverIdentity) -> Result<Baseline> {
        require_console()?;
        let snapshot = Config::active()?.snapshot()?;
        ensure!(
            snapshot.physical_console(driver.instance_id())?,
            "No verified physical console display"
        );
        Ok(Baseline(snapshot))
    }

    pub fn physical_console_ready(&self, driver: &DriverIdentity) -> Result<bool> {
        if !Session::read()?.is_active_console() {
            return Ok(false);
        }
        Config::active()?
            .snapshot()?
            .physical_console(driver.instance_id())
    }

    /// Enumerate usable physical targets even when an unrelated owned slot is
    /// inactive or unsafe. A source shared with any other target is excluded.
    pub fn physical_monitors(&self, driver: &DriverIdentity) -> Result<Vec<PhysicalMonitor>> {
        require_console()?;
        let snapshot = Config::active()?.snapshot()?;
        let mut monitors = Vec::new();
        for path in &snapshot.paths {
            if !path
                .adapter_instance
                .eq_ignore_ascii_case(driver.instance_id())
                && path.physical()
                && snapshot.separate_desktop(path)
                && verify_gdi(path)?
            {
                monitors.push(PhysicalMonitor {
                    bounds: path.bounds,
                    primary: (path.bounds.x, path.bounds.y) == (0, 0),
                });
            }
        }
        require_console()?;
        Ok(monitors)
    }

    pub fn verify(&self, driver: &DriverIdentity, expected_slots: &[u8]) -> Result<VerifiedLayout> {
        require_console()?;
        let snapshot = Config::active()?.snapshot()?;
        let slots = snapshot
            .validate(driver.instance_id(), expected_slots)?
            .into_iter()
            .map(|(slot, path)| (slot, (path.target, path.bounds)))
            .collect();
        require_console()?;
        Ok(VerifiedLayout { snapshot, slots })
    }

    pub fn place(
        &self,
        driver: &DriverIdentity,
        expected_slots: &[u8],
        baseline: Option<&Baseline>,
    ) -> Result<VerifiedLayout> {
        ensure!(
            !expected_slots.is_empty(),
            "No leased Backstage slots to place"
        );
        require_console()?;
        let _ccd_lock = TopologyLock::acquire()?;
        require_console()?;
        let mut journal = journal::Guard::open(&self.journal_path)?;
        journal.require_clear()?;
        let instance = driver.instance_id();
        let mut config = Config::active()?;
        let initial = config.snapshot()?;
        let owned = initial.validate(instance, expected_slots)?;
        let targets = owned.values().map(|path| path.target).collect();
        let repairs = match baseline {
            Some(baseline) => baseline.repairs(&initial, instance, &owned, &targets)?,
            None => Vec::new(),
        };
        let saved = Config::saved()?.snapshot()?;
        let persist = initial.same_protected_paths(&saved, &targets);
        let mut repaired = initial.clone();
        for repair in &repairs {
            config.move_source(repair.path(), repair.destination, true)?;
            repaired.move_source(repair.source(), repair.destination);
        }
        let obstacles: Vec<Rect> = repaired
            .protected(&targets)
            .map(|path| path.bounds)
            .collect();
        let hidden: Vec<&Path> = owned.values().copied().collect();
        let max_edge = hidden
            .iter()
            .map(|path| path.bounds.width.max(path.bounds.height))
            .max()
            .context("No active Backstage paths")?;
        for shared in 1..=max_edge {
            // Explore alternate anchors for the first slot, extending the
            // resulting connected layout in slot order.
            for first in candidates(hidden[0].bounds, &obstacles, shared) {
                let mut occupied = obstacles.clone();
                occupied.push(Rect {
                    x: first.0,
                    y: first.1,
                    ..hidden[0].bounds
                });
                for path in hidden.iter().skip(1) {
                    let Some((x, y)) = candidates(path.bounds, &occupied, shared)
                        .into_iter()
                        .next()
                    else {
                        break;
                    };
                    occupied.push(Rect {
                        x,
                        y,
                        ..path.bounds
                    });
                }
                let positions = &occupied[obstacles.len()..];
                if positions.len() != hidden.len() {
                    continue;
                }
                let mut desired = repaired.clone();
                for (path, bounds) in hidden.iter().zip(positions) {
                    let origin = (bounds.x, bounds.y);
                    config.move_source(path, origin, false)?;
                    desired.move_source(path.source, origin);
                }
                if desired != initial || (persist && saved != desired) {
                    let validation = config.set(SDC_VALIDATE);
                    if validation == ERROR_BAD_CONFIGURATION.0 as i32 {
                        continue;
                    }
                    status(validation).context("Validate Backstage placement")?;
                    journal.prepare(instance, expected_slots, &initial, &repairs)?;
                    apply_if_unchanged(&config, &initial, &saved, persist)
                        .context("Apply Backstage placement")?;
                }
                let verified = self.verify(driver, expected_slots)?;
                ensure!(
                    verified.snapshot == desired,
                    "Active CCD topology differs from placement"
                );
                ensure!(
                    Config::saved()?.snapshot()? == *expected_saved(&saved, &desired, persist),
                    "Saved CCD topology differs from expected placement state"
                );
                require_console()?;
                journal.finish()?;
                return Ok(verified);
            }
        }
        bail!("CCD rejected Backstage placement");
    }

    /// Retry interrupted repairs while their exact pre-write physical
    /// source group is still active. Call after releasing and unplugging the slots.
    pub fn recover(&self, driver: &DriverIdentity) -> Result<()> {
        require_console()?;
        let _ccd_lock = TopologyLock::acquire()?;
        require_console()?;
        let mut journal = journal::Guard::open(&self.journal_path)?;
        // Unplug can invalidate a monitor handle while CCD publishes the new
        // topology. A home with no pending repair has no CCD recovery work.
        if !journal.has_pending()? {
            return Ok(());
        }
        let instance = driver.instance_id();
        let mut config = Config::active()?;
        let current = config.snapshot()?;
        ensure!(
            current.physical_console(instance)?,
            "No verified physical console display"
        );
        let repairs = journal.applicable(instance, &current)?;
        if !repairs.is_empty() {
            let mut desired = current.clone();
            for repair in repairs {
                config.move_source(repair.path(), repair.destination, true)?;
                desired.move_source(repair.source(), repair.destination);
            }
            // A later edit can invalidate the old geometry even though the
            // source we would repair still matches. Retire that repair.
            if !no_new_overlaps(&current, &desired) {
                return journal.finish();
            }
            let validation = config.set(SDC_VALIDATE);
            if validation == ERROR_BAD_CONFIGURATION.0 as i32 {
                return journal.finish();
            }
            status(validation).context("Validate Backstage layout recovery")?;
            let saved = Config::saved()?.snapshot()?;
            // Recovery owns a position repair only while the saved and active
            // states agree. Keep any other persisted state intact.
            let persist = current == saved;
            apply_if_unchanged(&config, &current, &saved, persist)
                .context("Apply Backstage layout recovery")?;
            ensure!(
                Config::active()?.snapshot()? == desired,
                "CCD changed during recovery"
            );
            ensure!(
                Config::saved()?.snapshot()? == *expected_saved(&saved, &desired, persist),
                "Saved CCD topology differs from expected recovery state"
            );
        }
        journal.finish()
    }
}

fn apply_if_unchanged(
    config: &Config,
    active: &Snapshot,
    saved: &Snapshot,
    persist: bool,
) -> Result<()> {
    require_console()?;
    ensure!(
        Config::saved()?.snapshot()? == *saved,
        "Saved CCD topology changed before apply"
    );
    ensure!(
        Config::active()?.snapshot()? == *active,
        "Active CCD topology changed before apply"
    );
    require_console()?;
    let flags = if persist {
        SDC_APPLY | SDC_SAVE_TO_DATABASE
    } else {
        SDC_APPLY
    };
    status(config.set(flags))
}

fn expected_saved<'a>(saved: &'a Snapshot, desired: &'a Snapshot, persist: bool) -> &'a Snapshot {
    if persist { desired } else { saved }
}

fn no_new_overlaps(before: &Snapshot, after: &Snapshot) -> bool {
    for (index, path) in after.paths.iter().enumerate() {
        for (other_index, other) in after.paths.iter().enumerate().skip(index + 1) {
            if path.source != other.source
                && path.bounds.overlaps(other.bounds)
                && !before.paths[index]
                    .bounds
                    .overlaps(before.paths[other_index].bounds)
            {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests;
