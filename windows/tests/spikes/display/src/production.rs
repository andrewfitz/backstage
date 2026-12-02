use std::io::{self, Write};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use backstage_display::topology::{Topology, VerifiedLayout};
use backstage_display::{DevicePin, DisplayLeases, DisplayMode, DriverDevice, DriverIdentity};
use serde_json::{Value, json};
use windows::Win32::System::SystemInformation::GetTickCount64;

use crate::device::{DevicePin as ProbePin, GuestPin, Plug, Session, parse_guid};
use crate::topology::Snapshot;
use crate::windows_topology::Config;

const DISPLAY_WAIT: Duration = Duration::from_secs(10);
const CLEANUP_WAIT: Duration = Duration::from_secs(23);
const POLL_DELAY: Duration = Duration::from_millis(125);

fn emit(event: &str, data: Value) -> Result<()> {
    let mut output = io::stdout().lock();
    let ms = unsafe { GetTickCount64() };
    writeln!(output, "{}", json!({"event":event,"ms":ms,"data":data}))?;
    output.flush()?;
    Ok(())
}

fn snapshot() -> Result<Snapshot> {
    Config::active()?.snapshot()
}

fn all_free(inspector: &DriverDevice) -> Result<bool> {
    Ok(inspector.state()?.slots.iter().all(|slot| slot.is_free()))
}

fn require_console(inspector: &DriverDevice) -> Result<()> {
    let session = Session::read()?;
    session.require_console()?;
    ensure!(
        inspector.state()?.active_console_session_id == session.console,
        "Windows and the Backstage driver disagree on the active console session"
    );
    Ok(())
}

fn wait_until<T>(limit: Duration, mut check: impl FnMut() -> Result<T>) -> Result<T> {
    let start = Instant::now();
    loop {
        match check() {
            Ok(value) => return Ok(value),
            Err(error) if start.elapsed() >= limit => return Err(error),
            Err(_) => thread::sleep(POLL_DELAY),
        }
    }
}

fn checked_layout(
    topology: &Topology,
    driver: &DriverIdentity,
    slot: u8,
    mode: DisplayMode,
) -> Result<VerifiedLayout> {
    let layout = topology.verify(driver, &[slot])?;
    let bounds = layout
        .bounds(slot)
        .context("Missing verified Backstage bounds")?;
    ensure!(
        (bounds.width, bounds.height) == (mode.width, mode.height),
        "CCD used a different source size for Backstage display {slot}"
    );
    Ok(layout)
}

struct Trial<'a> {
    inspector: &'a DriverDevice,
    pin: &'a DevicePin,
    initial: &'a Snapshot,
    home: &'a Path,
    topology: Topology,
    other_topology: Topology,
    primary: Option<DisplayLeases>,
    other: Option<DisplayLeases>,
    slot: u8,
    other_slot: u8,
    mode: DisplayMode,
}

impl Trial<'_> {
    fn driver(&self) -> &DriverIdentity {
        self.inspector.identity()
    }

    fn check_originals(&self) -> Result<()> {
        snapshot()?.check_originals(self.initial, self.driver().instance_id())
    }

    fn run(&mut self, guest: &GuestPin) -> Result<()> {
        let slot = self.slot;
        let other_slot = self.other_slot;
        let driver = self.inspector.identity();

        require_console(self.inspector)?;
        let baseline = self.topology.capture_baseline(driver)?;
        ensure!(
            snapshot()? == *self.initial && all_free(self.inspector)?,
            "Console topology or slot ownership changed before production PLUG"
        );
        let primary = self.primary.as_mut().context("Missing primary handle")?;
        primary.ensure(u32::from(slot), self.mode)?;
        wait_until(DISPLAY_WAIT, || {
            checked_layout(&self.topology, driver, slot, self.mode)
        })
        .context("Wait for the primary's distinct CCD desktop")?;
        let placed = self.topology.place(driver, &[slot], Some(&baseline))?;
        self.check_originals()?;
        ensure!(
            checked_layout(&self.topology, driver, slot, self.mode)? == placed,
            "Production placement and verification disagree"
        );
        let reasserted = self.topology.place(driver, &[slot], None)?;
        ensure!(
            reasserted == placed,
            "Reassertion moved an unchanged primary layout"
        );
        emit(
            "production-placed",
            json!({"slot":slot,"mode":self.mode,"verified":true,"reasserted":true}),
        )?;

        require_console(self.inspector)?;
        let baseline = self.other_topology.capture_baseline(driver)?;
        let other = self
            .other
            .as_mut()
            .context("Missing additional-home handle")?;
        ensure!(
            !other.available_slots()?.contains(&u32::from(slot))
                && other.ensure(u32::from(slot), self.mode).is_err(),
            "An additional home could acquire the primary home's owned slot"
        );
        ensure!(
            self.primary
                .as_ref()
                .context("Missing primary handle")?
                .owned_mode(u32::from(slot))?
                == Some(self.mode),
            "Additional-home acquisition changed primary ownership"
        );
        ensure!(
            other.acquire_primary(Some(u32::from(other_slot)), self.mode)? == u32::from(other_slot),
            "Additional home acquired an unexpected display"
        );
        wait_until(DISPLAY_WAIT, || {
            checked_layout(&self.other_topology, driver, other_slot, self.mode)
        })
        .context("Wait for the additional home's distinct CCD desktop")?;
        let primary = self.primary.as_mut().context("Missing primary handle")?;
        ensure!(
            !primary.available_slots()?.contains(&u32::from(other_slot))
                && primary.ensure(u32::from(other_slot), self.mode).is_err(),
            "The primary home could acquire the additional home's owned slot"
        );
        let primary_bounds = checked_layout(&self.topology, driver, slot, self.mode)?.bounds(slot);
        ensure!(
            primary_bounds == placed.bounds(slot),
            "Plugging the additional display moved the first home"
        );
        let other_layout = self
            .other_topology
            .place(driver, &[other_slot], Some(&baseline))?;
        ensure!(
            checked_layout(&self.other_topology, driver, other_slot, self.mode)? == other_layout
                && checked_layout(&self.topology, driver, slot, self.mode)?.bounds(slot)
                    == primary_bounds,
            "Additional-home placement changed the primary display"
        );
        self.check_originals()?;
        self.other
            .as_mut()
            .context("Missing additional-home handle")?
            .unplug(u32::from(other_slot))?;
        wait_until(DISPLAY_WAIT, || {
            ensure!(
                self.inspector
                    .state()?
                    .slot(u32::from(other_slot))?
                    .is_free(),
                "Additional display did not unplug"
            );
            ensure!(
                snapshot()?.paths.len() == self.initial.paths.len() + 1,
                "Additional desktop is still active"
            );
            self.check_originals()
        })?;
        emit(
            "production-multiple-homes",
            json!({"primarySlot":slot,"additionalSlot":other_slot,"excludedOccupied":true,"releasedAdditional":true}),
        )?;

        if slot == 1 {
            require_console(self.inspector)?;
            let before = checked_layout(&self.topology, driver, slot, self.mode)?;
            drop(self.primary.take());
            let start = Instant::now();
            let lingering = wait_until(Duration::from_secs(2), || {
                let state = self.inspector.state()?.slot(u32::from(slot))?;
                ensure!(
                    state.is_lingering() && (1..=15_000).contains(&state.linger_remaining_ms),
                    "Default slot did not enter linger"
                );
                Ok(state)
            })?;
            guest.verify()?;
            require_console(self.inspector)?;
            let observed = self.inspector.state()?.slot(u32::from(slot))?;
            ensure!(
                observed.is_lingering() && observed.linger_remaining_ms > 3000,
                "The claim window expired before reopening"
            );
            let mut replacement = DisplayLeases::open(self.home, true, Some(self.pin))?;
            replacement.ensure(u32::from(slot), self.mode)?;
            self.primary = Some(replacement);
            ensure!(
                start.elapsed() < Duration::from_millis(u64::from(lingering.linger_remaining_ms)),
                "The default-home claim exceeded the original linger window"
            );
            ensure!(
                checked_layout(&self.topology, driver, slot, self.mode)? == before,
                "Reopening the journal changed the default display layout"
            );
            self.check_originals()?;
            emit(
                "production-reopened",
                json!({"slot":slot,"lingerRemainingMs":lingering.linger_remaining_ms,"unchanged":true}),
            )?;
        }
        Ok(())
    }

    fn cleanup(&mut self) -> Result<()> {
        let mut failures = Vec::new();
        if let Some(mut other) = self.other.take()
            && let Err(error) = other.unplug(u32::from(self.other_slot))
        {
            failures.push(format!("release additional home: {error:#}"));
        }
        if let Some(mut primary) = self.primary.take()
            && let Err(error) = primary.unplug(u32::from(self.slot))
        {
            failures.push(format!("release primary: {error:#}"));
        }
        wait_until(CLEANUP_WAIT, || {
            ensure!(
                all_free(self.inspector)?,
                "A driver slot is still allocated"
            );
            Ok(())
        })
        .context("Wait for production driver cleanup")?;
        for (role, topology) in [
            ("additional", &self.other_topology),
            ("primary", &self.topology),
        ] {
            if let Err(error) = topology.recover(self.driver()) {
                failures.push(format!("recover {role} CCD transaction: {error:#}"));
            }
        }
        wait_until(DISPLAY_WAIT, || {
            ensure!(
                snapshot()? == *self.initial,
                "Original active CCD topology did not return"
            );
            Ok(())
        })?;
        emit(
            "production-cleanup",
            json!({"allSlotsFree":true,"originalTopologyRestored":true,"releaseErrors":failures}),
        )?;
        ensure!(
            failures.is_empty(),
            "Production display cleanup reported {}",
            failures.join("; ")
        );
        Ok(())
    }
}

/// Execute only while holding the spike's console-level experiment lock.
pub(crate) fn execute(
    guest: &GuestPin,
    pin: &ProbePin,
    private_home_root: &Path,
    plug: Plug,
) -> Result<()> {
    guest.verify()?;
    Session::read()?.require_console()?;
    plug.check()?;
    ensure!(
        parse_guid(&pin.class)? == parse_guid("75af3b33-656e-4d8b-b70a-2b58b93ebb38")?,
        "Expected the production Backstage interface class"
    );
    let device_pin = DevicePin {
        instance_id: pin.instance.clone(),
        interface_path: Some(pin.path.clone()),
    };
    let inspector = DriverDevice::probe(Some(&device_pin))?;
    let discovered = DriverDevice::probe(None)?;
    ensure!(
        inspector
            .identity()
            .instance_id()
            .eq_ignore_ascii_case(discovered.identity().instance_id())
            && inspector
                .identity()
                .interface_path()
                .eq_ignore_ascii_case(discovered.identity().interface_path()),
        "Automatic discovery disagreed with the pinned production driver"
    );
    require_console(&inspector)?;
    let initial = snapshot()?;
    ensure!(
        !initial.paths.is_empty()
            && all_free(&inspector)?
            && initial.originals(inspector.identity().instance_id()).len() == initial.paths.len()
            && initial
                .paths
                .iter()
                .all(|path| !path.monitor_path.is_empty()),
        "Production E2 needs identifiable original console outputs and eight free driver slots"
    );
    let workspace = tempfile::Builder::new()
        .prefix("backstage-e2-production-")
        .tempdir_in(private_home_root)
        .context("Create a temporary workspace in the private probe directory")?;
    let home = workspace.path().join("primary");
    let other_home = workspace.path().join("additional");
    let slot = u8::try_from(plug.slot)?;
    let other_slot = if slot == 2 { 3 } else { 2 };
    let mode = DisplayMode {
        width: plug.width,
        height: plug.height,
        scale_percent: plug.scale_percent,
    };
    let mut trial = Trial {
        inspector: &inspector,
        pin: &device_pin,
        initial: &initial,
        home: &home,
        topology: Topology::new(home.join("layout.json")),
        other_topology: Topology::new(other_home.join("layout.json")),
        primary: Some(DisplayLeases::open(&home, true, Some(&device_pin))?),
        other: Some(DisplayLeases::open(&other_home, false, None)?),
        slot,
        other_slot,
        mode,
    };
    let result = trial
        .run(guest)
        .context("Run display E2 using the production client and CCD provider");
    let cleanup = trial.cleanup().map_err(|error| {
        let path = workspace.keep();
        error.context(format!(
            "Production E2 cleanup evidence retained in {}",
            path.display()
        ))
    });
    match (result, cleanup) {
        (Ok(()), cleanup) => cleanup,
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(cleanup)) => {
            Err(error.context(format!("Production E2 cleanup also failed: {cleanup:#}")))
        }
    }
}
