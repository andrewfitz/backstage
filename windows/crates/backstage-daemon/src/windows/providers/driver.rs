//! Daemon-owned driver leases and verified CCD monitor geometry.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

use backstage_backend::{BackendError, BackendResult, OperationContext};
use backstage_core::placement::DisplayHealth;
use backstage_display::{
    DevicePin, DisplayLeases, DisplayMode, DriverDevice, FrameDiagnostics, MAX_SLOTS, Session,
    topology::{PhysicalMonitor, Rect, Topology, VerifiedLayout},
};
use backstage_launch::{Monitor, Window};
use serde_json::Value;
use windows_sys::Win32::{
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow},
    UI::WindowsAndMessaging::GetWindowThreadProcessId,
};

use crate::{error, lock_error};

pub(super) struct DriverAdapter {
    primary: u32,
    topology: Topology,
    topology_journal: PathBuf,
    state: Mutex<LeaseState>,
}

struct LeaseState {
    leases: DisplayLeases,
    placed: BTreeSet<u32>,
    cleanup: BTreeSet<u32>,
    layout: Option<VerifiedLayout>,
    layout_invalid: bool,
    lease_epoch: u64,
}

impl LeaseState {
    fn invalidate_layout(&mut self) {
        if !self.layout_invalid {
            self.lease_epoch = self.lease_epoch.wrapping_add(1);
            self.layout_invalid = true;
        }
    }

    fn publish_layout(&mut self, layout: VerifiedLayout) {
        self.lease_epoch = self.lease_epoch.wrapping_add(1);
        self.layout = Some(layout);
        self.layout_invalid = false;
    }
}

impl DriverAdapter {
    pub(super) fn open(
        home: &Path,
        default_home: bool,
        pin: Option<&DevicePin>,
    ) -> BackendResult<Self> {
        let leases = DisplayLeases::open(home, default_home, pin).map_err(error)?;
        let primary = leases.choose_primary(None).map_err(error)?;
        let topology_journal = home.join("display-layout.json");
        Ok(Self {
            primary,
            topology: Topology::new(&topology_journal),
            topology_journal,
            state: Mutex::new(LeaseState {
                leases,
                placed: BTreeSet::new(),
                cleanup: BTreeSet::new(),
                layout: None,
                layout_invalid: false,
                lease_epoch: 0,
            }),
        })
    }

    pub(super) fn primary_slot(&self) -> u32 {
        self.primary
    }

    pub(super) fn available_slots(&self) -> BackendResult<Vec<u32>> {
        let state = self.state()?;
        let mut slots = state.leases.available_slots().map_err(error)?;
        slots.retain(|slot| !state.cleanup.contains(slot));
        Ok(slots)
    }

    /// Console and CCD facts. The caller also gates effects on power and input
    /// protection signals, which an active physical CCD path cannot establish.
    pub(super) fn health(&self) -> BackendResult<DisplayHealth> {
        let mut state = self.state()?;
        let session = Session::read().map_err(error)?;
        let on_console = session.is_active_console();
        let driver = state.leases.state();
        let adapter_ready = driver
            .as_ref()
            .is_ok_and(|driver| on_console && driver.active_console_session_id == session.process);
        let real_display_on = on_console
            && self
                .physical_monitors(&state)
                .is_ok_and(|monitors| !monitors.is_empty());
        // A failed initial plug can leave cleanup work without a daemon slot
        // record. Retry only once there are no successfully placed leases.
        if adapter_ready && real_display_on && state.placed.is_empty() {
            let _ = self
                .retry_cleanup(&mut state)
                .and_then(|()| self.recover_if_unplugged(&state));
        }
        if !state.placed.is_empty() && (!adapter_ready || !real_display_on) {
            state.invalidate_layout();
        }
        let conflicting_layout = on_console
            && (!state.cleanup.is_empty()
                || self.topology_journal.try_exists().map_err(error)?
                || (!state.placed.is_empty() && self.current_layout(&mut state).is_err()));
        Ok(DisplayHealth {
            on_console,
            real_display_on,
            adapter_ready,
            conflicting_layout,
        })
    }

    pub(super) fn plug(&self, slot: u32, context: &OperationContext) -> BackendResult<Monitor> {
        let slot_id = slot_id(slot)?;
        let mut state = self.state()?;
        self.retry_cleanup(&mut state)?;
        self.recover_if_unplugged(&state)?;
        if self.topology_journal.try_exists().map_err(error)? {
            return Err(BackendError::new("hidden display layout needs recovery"));
        }
        if !state.placed.is_empty() {
            let layout = self.current_layout(&mut state)?;
            if state.placed.contains(&slot) {
                return bounds(&layout, slot_id);
            }
        }

        let screen = self.physical_primary(&state)?;
        let mode = requested_mode(context, screen)?;
        let mut expected = state.placed.clone();
        expected.insert(slot);
        let expected_ids = slots(&expected)?;
        let old_slot = state
            .leases
            .state()
            .map_err(error)?
            .slot(slot)
            .map_err(error)?;
        let already_active = old_slot.is_lingering()
            && old_slot.mode() == Some(mode)
            && self
                .topology
                .verify(state.leases.identity(), &expected_ids)
                .is_ok();
        let baseline = if already_active {
            None
        } else {
            Some(
                self.topology
                    .capture_baseline(state.leases.identity())
                    .map_err(error)?,
            )
        };

        let attempt = (|| {
            state.leases.ensure(slot, mode).map_err(error)?;
            // A PLUG reply precedes publication of the CCD/GDI path.
            self.await_layout(&state, &expected)?;
            let placed = self
                .topology
                .place(state.leases.identity(), &expected_ids, baseline.as_ref())
                .map_err(error)?;
            let layout = self.verified_layout(&state, &expected)?;
            if layout != placed {
                return Err(BackendError::new(
                    "hidden display layout changed after placement",
                ));
            }
            let monitor = bounds(&layout, slot_id)?;
            Ok((layout, monitor))
        })();
        match attempt {
            Ok((layout, monitor)) => {
                state.placed.insert(slot);
                state.publish_layout(layout);
                Ok(monitor)
            }
            Err(failure) => {
                state.cleanup.insert(slot);
                let rollback = self
                    .retry_cleanup(&mut state)
                    .and_then(|()| self.recover_if_unplugged(&state));
                Err(match rollback {
                    Ok(()) => failure,
                    Err(cleanup) => BackendError::new(format!(
                        "{}. Display {slot} cleanup also failed: {}",
                        failure.error, cleanup.error
                    )),
                })
            }
        }
    }

    pub(super) fn unplug(&self, slot: u32) -> BackendResult<()> {
        let removed = slot_id(slot)?;
        let mut state = self.state()?;
        if state.placed.contains(&slot) {
            // Check for an unplanned change before editing any native lease.
            let _ = self.current_layout(&mut state);
        }
        if state.placed.contains(&slot) || state.cleanup.contains(&slot) {
            state.leases.unplug(slot).map_err(error)?;
            if state.placed.remove(&slot) {
                self.layout_after_unplug(&mut state, removed);
            }
            state.cleanup.remove(&slot);
        }
        self.retry_cleanup(&mut state)?;
        self.recover_if_unplugged(&state)
    }

    pub(super) fn monitor(&self, slot: u32) -> BackendResult<Monitor> {
        let slot_id = slot_id(slot)?;
        let mut state = self.state()?;
        if !state.placed.contains(&slot) {
            return Err(BackendError::new(
                "hidden display has no verified local lease",
            ));
        }
        bounds(&self.current_layout(&mut state)?, slot_id)
    }

    /// Verify the full CCD identity last published for an owned lease.
    /// Drift invalidates new scopes until the daemon removes and rebuilds the
    /// affected displays.
    pub(super) fn lease_epoch(&self, slot: u32) -> BackendResult<u64> {
        let mut state = self.state()?;
        if !state.placed.contains(&slot) {
            return Err(BackendError::new(
                "hidden display has no verified local lease",
            ));
        }
        self.current_layout(&mut state)?;
        Ok(state.lease_epoch)
    }

    pub(super) fn user_monitor(&self) -> BackendResult<Monitor> {
        let state = self.state()?;
        to_monitor(self.physical_primary(&state)?)
    }

    pub(super) fn physical_monitor_of(&self, window: &Window) -> BackendResult<Option<Monitor>> {
        let hwnd = window.hwnd as _;
        let mut pid = 0;
        let owner = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if owner == 0 || pid != window.pid {
            return Ok(None);
        }
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
        if monitor.is_null() {
            return Ok(None);
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
            return Err(error(std::io::Error::last_os_error()));
        }
        let rect = info.rcMonitor;
        let native = Monitor {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        let state = self.state()?;
        let physical = self.physical_monitors(&state)?;
        let mut matches = 0;
        for monitor in physical {
            matches += usize::from(to_monitor(monitor.bounds)? == native);
        }
        let current_owner = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        let current_monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
        Ok((matches == 1
            && current_owner == owner
            && pid == window.pid
            && current_monitor == monitor)
            .then_some(native))
    }

    pub(super) fn diagnostics(&self) -> BackendResult<Value> {
        let state = self.state()?;
        let driver = state.leases.diagnostics().map_err(error)?;
        Ok(serde_json::json!({
            "driver": driver,
            "primaryDisplay": self.primary,
            "placedSlots": state.placed,
            "pendingUnplug": state.cleanup,
            "pendingLayoutRecovery": self.topology_journal.try_exists().map_err(error)?,
        }))
    }

    pub(super) fn frame_diagnostics(&self) -> BackendResult<FrameDiagnostics> {
        let identity = self.state()?.leases.identity().clone();
        Ok(DriverDevice::observe_frames(&identity))
    }

    fn state(&self) -> BackendResult<MutexGuard<'_, LeaseState>> {
        self.state.lock().map_err(lock_error)
    }

    fn physical_monitors(&self, state: &LeaseState) -> BackendResult<Vec<PhysicalMonitor>> {
        self.topology
            .physical_monitors(state.leases.identity())
            .map_err(error)
    }

    fn physical_primary(&self, state: &LeaseState) -> BackendResult<Rect> {
        let mut primary = self
            .physical_monitors(state)?
            .into_iter()
            .filter(|monitor| monitor.primary);
        let first = primary.next().filter(|_| primary.next().is_none());
        first
            .map(|monitor| monitor.bounds)
            .ok_or_else(|| BackendError::new("no verified primary physical monitor"))
    }

    fn verified_layout(
        &self,
        state: &LeaseState,
        expected: &BTreeSet<u32>,
    ) -> BackendResult<VerifiedLayout> {
        let layout = self
            .topology
            .verify(state.leases.identity(), &slots(expected)?)
            .map_err(error)?;
        for &slot in expected {
            let mode = state
                .leases
                .owned_mode(slot)
                .map_err(error)?
                .ok_or_else(|| {
                    BackendError::new(format!("display {slot} lease is no longer owned"))
                })?;
            let rect = layout.bounds(slot_id(slot)?).ok_or_else(|| {
                BackendError::new(format!("display {slot} has no verified CCD path"))
            })?;
            if (rect.width, rect.height) != (mode.width, mode.height) {
                return Err(BackendError::new(format!(
                    "display {slot} CCD bounds differ from its lease mode"
                )));
            }
        }
        Ok(layout)
    }

    fn current_layout(&self, state: &mut LeaseState) -> BackendResult<VerifiedLayout> {
        if !state.layout_invalid {
            let observed = self.verified_layout(state, &state.placed);
            if let Ok(layout) = observed
                && state.layout.as_ref() == Some(&layout)
                && state.cleanup.is_empty()
                && !self.topology_journal.try_exists().map_err(error)?
            {
                return Ok(layout);
            }
            state.invalidate_layout();
        }
        Err(BackendError::new("hidden display layout changed"))
    }

    fn layout_after_unplug(&self, state: &mut LeaseState, removed: u8) {
        state.lease_epoch = state.lease_epoch.wrapping_add(1);
        if state.placed.is_empty() {
            state.layout = None;
            state.layout_invalid = false;
            return;
        }
        if state.layout_invalid {
            return;
        }
        if let Some(previous) = &state.layout {
            // The IOCTL can complete before the removed path disappears from CCD.
            // Until then, publish no fresh authorization for surviving leases.
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Ok(layout) = self.verified_layout(state, &state.placed)
                    && layout.agrees_after_unplug(previous, removed)
                {
                    state.layout = Some(layout);
                    return;
                }
                if Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
        state.layout_invalid = true;
    }

    fn await_layout(&self, state: &LeaseState, expected: &BTreeSet<u32>) -> BackendResult<()> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match self.verified_layout(state, expected) {
                Ok(_) => return Ok(()),
                Err(failure) if Instant::now() >= deadline => return Err(failure),
                Err(_) => thread::sleep(Duration::from_millis(25)),
            }
        }
    }

    fn retry_cleanup(&self, state: &mut LeaseState) -> BackendResult<()> {
        let pending = std::mem::take(&mut state.cleanup);
        let mut first_error = Ok(());
        for slot in pending {
            if let Err(failure) = state.leases.unplug(slot) {
                state.cleanup.insert(slot);
                first_error = first_error.and(Err(error(failure)));
            }
        }
        first_error
    }

    fn recover_if_unplugged(&self, state: &LeaseState) -> BackendResult<()> {
        if state.placed.is_empty()
            && state.cleanup.is_empty()
            && self.topology_journal.try_exists().map_err(error)?
        {
            self.topology
                .recover(state.leases.identity())
                .map_err(error)?;
        }
        Ok(())
    }
}

fn requested_mode(context: &OperationContext, screen: Rect) -> BackendResult<DisplayMode> {
    let setting = |key: &str, default, allowed: std::ops::RangeInclusive<u32>| {
        let Some(value) = context.settings.get(key) else {
            return Ok(default);
        };
        value
            .parse::<u32>()
            .ok()
            .filter(|value| allowed.contains(value))
            .ok_or_else(|| {
                BackendError::new(format!(
                    "{key} must be {} through {}",
                    allowed.start(),
                    allowed.end()
                ))
            })
    };
    Ok(DisplayMode {
        width: setting("BACKSTAGE_WIDTH", screen.width.clamp(800, 3840), 800..=3840)?,
        height: setting(
            "BACKSTAGE_HEIGHT",
            screen.height.clamp(600, 2160),
            600..=2160,
        )?,
        scale_percent: 100 * setting("BACKSTAGE_SCALE", 1, 1..=2)?,
    })
}

fn slots(expected: &BTreeSet<u32>) -> BackendResult<Vec<u8>> {
    expected.iter().copied().map(slot_id).collect()
}

fn slot_id(slot: u32) -> BackendResult<u8> {
    if !(1..=MAX_SLOTS).contains(&slot) {
        return Err(BackendError::new(format!("invalid display slot {slot}")));
    }
    u8::try_from(slot).map_err(error)
}

fn bounds(layout: &VerifiedLayout, slot: u8) -> BackendResult<Monitor> {
    to_monitor(
        layout.bounds(slot).ok_or_else(|| {
            BackendError::new("hidden monitor is missing from the verified layout")
        })?,
    )
}

fn to_monitor(rect: Rect) -> BackendResult<Monitor> {
    let right = i32::try_from(i64::from(rect.x) + i64::from(rect.width)).map_err(error)?;
    let bottom = i32::try_from(i64::from(rect.y) + i64::from(rect.height)).map_err(error)?;
    Ok(Monitor {
        left: rect.x,
        top: rect.y,
        right,
        bottom,
    })
}
