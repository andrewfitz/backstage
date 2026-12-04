use anyhow::{Result, ensure};

fn additional_slot(primary: u8) -> u8 {
    // The protected trial uses slots 1 and 4 as primary slots, 2 and 3 for
    // the independent scale runs, and 8 for the control contract. Keep distinct
    // monitor identities for the additional-home measurements at 100% and 200%.
    match primary {
        1 => 5,
        4 => 6,
        2 => 3,
        _ => 2,
    }
}

fn check_mode(
    expected_size: (u32, u32),
    expected_percent: u32,
    actual_size: (u32, u32),
    actual_percent: i32,
) -> Result<()> {
    ensure!(
        actual_size == expected_size,
        "Windows used {}x{} for the Backstage slot; expected {}x{}",
        actual_size.0,
        actual_size.1,
        expected_size.0,
        expected_size.1
    );
    ensure!(
        i32::try_from(expected_percent)? == actual_percent,
        "Windows used {actual_percent}% effective scale for the Backstage slot; expected {expected_percent}%"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{additional_slot, check_mode};

    #[test]
    fn protected_scale_runs_use_fresh_additional_monitors() {
        let first = additional_slot(1);
        let second = additional_slot(4);
        assert_ne!(first, second);
        assert!(![1, 2, 3, 4, 8].contains(&first));
        assert!(![1, 2, 3, 4, 8].contains(&second));
        assert!(
            (1..=8)
                .all(|slot| (1..=8).contains(&additional_slot(slot))
                    && additional_slot(slot) != slot)
        );
    }

    #[test]
    fn native_mode_requires_exact_dimensions_and_effective_scale() {
        let mode = (1920, 1080);
        assert!(check_mode(mode, 100, mode, 100).is_ok());
        assert!(check_mode(mode, 200, mode, 200).is_ok());
        assert!(check_mode(mode, 200, mode, 100).is_err());
        assert!(check_mode(mode, 100, mode, 200).is_err());
        assert!(check_mode(mode, 100, (1920, 1200), 100).is_err());
    }
}

#[cfg(windows)]
pub(crate) use native::execute;
#[cfg(all(windows, feature = "e1-frames"))]
pub(crate) use native::{e1_firstparty, q35_default_lease};
#[cfg(all(windows, feature = "e3-probe"))]
pub(crate) use native::{e3_owned, e8_pre_show};

#[cfg(windows)]
mod native {
    use std::io::{self, Write};
    use std::path::Path;
    use std::thread;
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, ensure};
    use backstage_display::topology::{Topology, VerifiedLayout};
    use backstage_display::{DevicePin, DisplayLeases, DisplayMode, DriverDevice, DriverIdentity};
    use serde_json::{Value, json};
    use windows::Win32::System::SystemInformation::GetTickCount64;

    use super::additional_slot;
    use crate::device::{DevicePin as ProbePin, GuestPin, Plug, Session, parse_guid};
    use crate::topology::Snapshot;
    use crate::windows_topology::{Config, scale, window_dpi};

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

    fn report_two_home_topology(phase: &str) -> Result<()> {
        let active = match snapshot() {
            Ok(snapshot) => json!({"snapshot":snapshot}),
            Err(error) => json!({"error":format!("{error:#}")}),
        };
        // The saved query is independent of the active query. Its result
        // belongs to the set of connected monitors at the time of that query.
        let saved = match Config::saved().and_then(|config| config.snapshot()) {
            Ok(snapshot) => json!({"snapshot":snapshot}),
            Err(error) => json!({"error":format!("{error:#}")}),
        };
        emit(
            "production-two-home-topology",
            json!({"phase":phase,"active":active,"saved":saved}),
        )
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
    ) -> Result<VerifiedLayout> {
        topology.verify(driver, &[slot])
    }

    fn report_targets(
        driver: &DriverIdentity,
        primary: u8,
        additional: u8,
        phase: &str,
        previous: &mut Option<Value>,
    ) -> Result<()> {
        let observed = match Config::active()
            .and_then(|config| config.target_inventory(driver.instance_id()))
        {
            Ok(targets) => json!({"targets":targets}),
            Err(error) => json!({"error":format!("{error:#}")}),
        };
        if previous.as_ref() != Some(&observed) {
            emit(
                "production-target-inventory",
                json!({"phase":phase,"primarySlot":primary,"additionalSlot":additional,"observed":observed}),
            )?;
            *previous = Some(observed);
        }
        Ok(())
    }

    fn measure_mode(
        layout: &VerifiedLayout,
        driver: &DriverIdentity,
        slot: u8,
        expected: DisplayMode,
    ) -> Result<()> {
        let bounds = layout
            .bounds(slot)
            .context("Missing verified Backstage bounds")?;
        let current = snapshot()?;
        let mut matches = current.paths.iter().filter(|path| {
            path.adapter_instance
                .eq_ignore_ascii_case(driver.instance_id())
                && (
                    path.bounds.x,
                    path.bounds.y,
                    path.bounds.width,
                    path.bounds.height,
                ) == (bounds.x, bounds.y, bounds.width, bounds.height)
        });
        let path = matches
            .next()
            .context("The verified slot disappeared before measuring its mode")?;
        ensure!(
            matches.next().is_none(),
            "Multiple CCD paths match the verified Backstage slot"
        );
        // scale() checks the exact GDI monitor bounds against this CCD path before
        // retrieving the effective shell scale from that monitor.
        let actual_scale = scale(path)?;
        let measured_dpi = window_dpi(path)?;
        let actual_size = (path.bounds.width, path.bounds.height);
        emit(
            "production-native-mode",
            json!({
                "slot": slot,
                "requested": expected,
                "ccd": {"width":actual_size.0,"height":actual_size.1},
                "gdi": {"width":actual_size.0,"height":actual_size.1},
                "effectiveDpi": measured_dpi,
                "scalePercent": actual_scale,
            }),
        )?;
        ensure!(
            measured_dpi * 100 == expected.scale_percent * 96,
            "Windows reported {measured_dpi} DPI for this slot"
        );
        super::check_mode(
            (expected.width, expected.height),
            expected.scale_percent,
            actual_size,
            actual_scale,
        )
    }

    struct Trial<'a> {
        inspector: &'a DriverDevice,
        pin: &'a DevicePin,
        initial: &'a Snapshot,
        initial_saved: &'a Snapshot,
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
            let instance = self.driver().instance_id();
            snapshot()?
                .check_originals(self.initial, instance)
                .context("Check original active CCD paths")?;
            Config::saved()?
                .snapshot()?
                .check_originals(self.initial_saved, instance)
                .context("Check original saved CCD paths")
        }

        fn check_restored(&self) -> Result<()> {
            snapshot()?.check_restored(
                &Config::saved()?.snapshot()?,
                self.initial,
                self.initial_saved,
            )
        }

        fn run(&mut self, guest: &GuestPin) -> Result<()> {
            let slot = self.slot;
            let other_slot = self.other_slot;
            let driver = self.inspector.identity();

            require_console(self.inspector)?;
            let baseline = self.topology.capture_baseline(driver)?;
            self.check_restored()
                .context("Check console topology before production PLUG")?;
            ensure!(
                all_free(self.inspector)?,
                "Slot ownership changed before production PLUG"
            );
            let primary = self.primary.as_mut().context("Missing primary handle")?;
            primary.ensure(u32::from(slot), self.mode)?;
            wait_until(DISPLAY_WAIT, || {
                checked_layout(&self.topology, driver, slot)
            })
            .context("Wait for the primary's distinct CCD desktop")?;
            let placed = self.topology.place(driver, &[slot], Some(&baseline))?;
            self.check_originals()?;
            ensure!(
                checked_layout(&self.topology, driver, slot)? == placed,
                "Production placement and verification disagree"
            );
            measure_mode(&placed, driver, slot, self.mode)?;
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
            self.check_originals()
                .context("Check console topology before additional-home PLUG")?;
            ensure!(
                checked_layout(&self.topology, driver, slot)? == placed,
                "The primary layout changed before additional-home PLUG"
            );
            report_targets(driver, slot, other_slot, "before-additional", &mut None)?;
            report_two_home_topology("before-additional")?;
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
                other.acquire_primary(Some(u32::from(other_slot)), self.mode)?
                    == u32::from(other_slot),
                "Additional home acquired an unexpected display"
            );
            let mut arrival_targets = None;
            let mut previous_layout = None;
            let both = wait_until(DISPLAY_WAIT, || {
                let verified = self.other_topology.verify(driver, &[slot, other_slot]);
                // Inventory reads CCD independently. Sample after verification so
                // the successful arrival observation is included in the trace.
                report_targets(
                    driver,
                    slot,
                    other_slot,
                    "after-additional",
                    &mut arrival_targets,
                )?;
                let layout = match verified {
                    Ok(layout) => layout,
                    Err(error) => {
                        previous_layout = None;
                        return Err(error);
                    }
                };
                let stable = previous_layout.as_ref() == Some(&layout);
                emit(
                    "production-two-home-layout",
                    json!({
                        "primarySlot":slot,
                        "additionalSlot":other_slot,
                        "expectedPrimaryBounds":placed.bounds(slot),
                        "observedPrimaryBounds":layout.bounds(slot),
                        "observedAdditionalBounds":layout.bounds(other_slot),
                        "stable":stable,
                    }),
                )?;
                if stable {
                    return Ok(layout);
                }
                previous_layout = Some(layout);
                anyhow::bail!("The verified two-home CCD layout has not stabilized")
            })
            .context("Wait for both homes' distinct CCD desktops")?;
            report_two_home_topology("additional-arrived")?;
            let primary_bounds = both.bounds(slot);
            ensure!(
                primary_bounds == placed.bounds(slot),
                "Plugging the additional display moved the first home from {:?} to {:?}",
                placed.bounds(slot),
                primary_bounds,
            );
            let primary = self.primary.as_mut().context("Missing primary handle")?;
            ensure!(
                !primary.available_slots()?.contains(&u32::from(other_slot))
                    && primary.ensure(u32::from(other_slot), self.mode).is_err(),
                "The primary home could acquire the additional home's owned slot"
            );
            let other_layout = self
                .other_topology
                .place(driver, &[other_slot], Some(&baseline))?;
            ensure!(
                checked_layout(&self.other_topology, driver, other_slot)? == other_layout
                    && checked_layout(&self.topology, driver, slot)?.bounds(slot) == primary_bounds,
                "Additional-home placement changed the primary display"
            );
            report_two_home_topology("additional-placed")?;
            measure_mode(&other_layout, driver, other_slot, self.mode)?;
            self.check_originals()?;
            self.other
                .as_mut()
                .context("Missing additional-home handle")?
                .unplug(u32::from(other_slot))?;
            let mut departure_targets = None;
            wait_until(DISPLAY_WAIT, || {
                report_targets(
                    driver,
                    slot,
                    other_slot,
                    "after-additional-unplug",
                    &mut departure_targets,
                )?;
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
                Ok(())
            })?;
            report_two_home_topology("additional-departed")?;
            wait_until(DISPLAY_WAIT, || {
                ensure!(
                    checked_layout(&self.topology, driver, slot)? == placed,
                    "Unplugging the additional display changed the primary layout"
                );
                ensure!(
                    self.primary
                        .as_ref()
                        .context("Missing primary handle")?
                        .owned_mode(u32::from(slot))?
                        == Some(self.mode),
                    "Unplugging the additional display changed primary ownership"
                );
                self.check_originals()
            })?;
            emit(
                "production-multiple-homes",
                json!({"primarySlot":slot,"additionalSlot":other_slot,"excludedOccupied":true,"releasedAdditional":true}),
            )?;

            if slot == 1 {
                require_console(self.inspector)?;
                let before = checked_layout(&self.topology, driver, slot)?;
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
                self.check_originals()
                    .context("Check console topology before reclaiming the primary lease")?;
                let mut replacement = DisplayLeases::open(self.home, true, Some(self.pin))?;
                replacement.ensure(u32::from(slot), self.mode)?;
                self.primary = Some(replacement);
                ensure!(
                    start.elapsed()
                        < Duration::from_millis(u64::from(lingering.linger_remaining_ms)),
                    "The default-home claim exceeded the original linger window"
                );
                ensure!(
                    checked_layout(&self.topology, driver, slot)? == before,
                    "Reopening the journal changed the default display layout"
                );
                self.check_originals()?;
                measure_mode(&before, driver, slot, self.mode)?;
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
            wait_until(DISPLAY_WAIT, || self.check_restored())?;
            emit(
                "production-cleanup",
                json!({
                    "allSlotsFree":true,
                    "originalTopologyRestored":true,
                    "originalSavedTopologyRestored":true,
                    "releaseErrors":failures,
                }),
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
        execute_trial(guest, pin, private_home_root, plug, |trial| {
            trial.run(guest)
        })
    }

    #[cfg(feature = "e1-frames")]
    pub(crate) fn e1_firstparty(
        guest: &GuestPin,
        pin: &ProbePin,
        private_home_root: &Path,
        capture: &crate::e1_frames::Capture<'_>,
        q35: Option<&crate::topology::Q35ConsoleProof>,
    ) -> Result<()> {
        let plug = Plug {
            slot: 1,
            width: 1920,
            height: 1080,
            scale_percent: 100,
        };
        execute_trial(guest, pin, private_home_root, plug, |trial| {
            if let Some(proof) = q35 {
                let owner = trial
                    .primary
                    .take()
                    .context("Missing frame proof lease handle")?;
                trial.primary = Some(owner.into_e1_without_handoff()?);
                return e1_q35_frames(trial, capture, proof);
            }
            let driver = trial.inspector.identity();
            Config::active()?.require_e1_capture_scope(None)?;
            let baseline = trial.topology.capture_baseline(driver)?;
            trial.check_restored()?;
            require_console(trial.inspector)?;
            let owner = trial
                .primary
                .as_mut()
                .context("Missing frame proof lease handle")?;
            ensure!(all_free(trial.inspector)?, "Driver slot ownership changed");
            owner.ensure(u32::from(trial.slot), trial.mode)?;
            let slots = [trial.slot];
            wait_until(DISPLAY_WAIT, || trial.topology.verify(driver, &slots))?;
            let placed = trial.topology.place(driver, &slots, Some(&baseline))?;
            let bounds = placed
                .bounds(trial.slot)
                .context("Missing leased slot bounds")?;
            let path = snapshot()?.layout_target(driver.instance_id())?.clone();
            ensure!(
                (
                    path.bounds.x,
                    path.bounds.y,
                    path.bounds.width,
                    path.bounds.height
                ) == (bounds.x, bounds.y, bounds.width, bounds.height)
                    && (bounds.width, bounds.height) == (plug.width, plug.height)
                    && !path.monitor_path.is_empty(),
                "Could not bind the exact leased slot to a CCD monitor interface"
            );
            let verify = || {
                require_console(trial.inspector)?;
                trial.check_originals()?;
                let active = Config::active()?;
                let current = active.snapshot()?;
                ensure!(
                    trial.topology.verify(driver, &slots)? == placed
                        && current.layout_target(driver.instance_id())? == &path
                        && trial
                            .primary
                            .as_ref()
                            .context("Missing frame proof lease")?
                            .owned_mode(u32::from(trial.slot))?
                            == Some(trial.mode),
                    "The E1 slot lease or its display identity changed"
                );
                active.require_e1_capture_scope(Some(path.target))?;
                crate::windows_topology::require_nonprimary_monitor(&path)
            };
            verify()?;
            let frames = capture.run(trial.home, &path, driver, trial.slot, verify)?;
            emit(
                "e1-frames",
                json!({
                    "source":"IddCxFrameCapture",
                    "slot":trial.slot,
                    "path":path,
                    "frames":frames,
                }),
            )
        })?;
        emit("complete", json!({"ok":true}))
    }

    #[cfg(feature = "e1-frames")]
    pub(crate) fn q35_default_lease(
        guest: &GuestPin,
        pin: &ProbePin,
        private_home_root: &Path,
        proof: &crate::topology::Q35ConsoleProof,
    ) -> Result<()> {
        let plug = Plug {
            slot: 1,
            width: 1920,
            height: 1080,
            scale_percent: 100,
        };
        #[cfg(feature = "e1-linger-trace")]
        let trace = backstage_display::E1LingerTrace::default();
        let result = execute_trial(guest, pin, private_home_root, plug, |trial| {
            trial.check_restored()?;
            let original = Config::active()?;
            original.verify_e1_q35_console(
                &original.snapshot()?,
                trial.driver().instance_id(),
                proof,
            )?;
            let console = Session::read()?.console;
            require_console(trial.inspector)?;
            let owner = trial
                .primary
                .as_mut()
                .context("Missing default-home lease handle")?;
            #[cfg(feature = "e1-linger-trace")]
            owner.trace_e1_linger(trace.clone());
            let acquire = Instant::now();
            emit("q35-default-lease-acquiring", json!({"slot":1}))?;
            let result = owner.ensure(1, trial.mode);
            emit(
                "q35-default-lease-acquire-result",
                json!({
                    "slot":1, "elapsedMs":acquire.elapsed().as_millis(), "ok":result.is_ok(),
                }),
            )?;
            result?;
            ensure!(
                owner.owned_mode(1)? == Some(trial.mode),
                "Default-home lease readback differs from the requested slot or mode"
            );
            trial.check_originals()?;
            require_console(trial.inspector)?;
            let closed_at = Instant::now();
            drop(trial.primary.take());
            emit("q35-default-lease-owner-closed", json!({"slot":1}))?;
            let linger = wait_until(Duration::from_secs(2), || {
                Session::read()?.require_console()?;
                let state = trial.inspector.state()?;
                let slot = state.slot(1)?;
                ensure!(
                    state.active_console_session_id == console
                        && slot.owner_session_id == console
                        && slot.is_lingering()
                        && slot.mode() == Some(trial.mode)
                        && (1..=15_000).contains(&slot.linger_remaining_ms),
                    "Default-home slot did not enter its 15-second handoff window"
                );
                Ok(slot.linger_remaining_ms)
            })?;
            let observed_ms = closed_at.elapsed().as_millis();
            ensure!(
                observed_ms + u128::from(linger) >= 14_000,
                "The observed handoff window was shorter than the configured 15 seconds"
            );
            emit(
                "q35-default-lease-lingering",
                json!({
                    "slot":1, "remainingMs":linger, "afterCloseMs":observed_ms,
                }),
            )?;
            wait_until(
                Duration::from_secs(18).saturating_sub(closed_at.elapsed()),
                || {
                    Session::read()?.require_console()?;
                    let state = trial.inspector.state()?;
                    ensure!(
                        state.active_console_session_id == console
                            && state.slots.iter().all(|slot| slot.is_free()),
                        "Default-home slot did not naturally expire and return all slots to free"
                    );
                    Ok(())
                },
            )?;
            let expired_ms = closed_at.elapsed().as_millis();
            ensure!(
                (14_000..=18_000).contains(&expired_ms),
                "Default-home slot expired outside the 15-second observation window"
            );
            wait_until(DISPLAY_WAIT, || trial.check_restored())?;
            let restored = Config::active()?;
            restored.verify_e1_q35_console(
                &restored.snapshot()?,
                trial.driver().instance_id(),
                proof,
            )?;
            emit(
                "q35-default-lease-expired",
                json!({
                    "slot":1, "afterCloseMs":expired_ms, "naturalExpiry":true,
                }),
            )
        });
        #[cfg(feature = "e1-linger-trace")]
        eprintln!(
            "{}",
            json!({
                "event":"e1-set-linger-timing", "slot":1, "seconds":15,
                "markers":trace.snapshot(),
            })
        );
        result?;
        emit("complete", json!({"ok":true}))
    }

    #[cfg(feature = "e1-frames")]
    fn e1_q35_frames(
        trial: &mut Trial<'_>,
        capture: &crate::e1_frames::Capture<'_>,
        proof: &crate::topology::Q35ConsoleProof,
    ) -> Result<()> {
        let driver = trial.inspector.identity();
        let instance = driver.instance_id();
        trial.check_restored()?;
        let original = Config::active()?;
        original.require_e1_capture_scope(None)?;
        original.verify_e1_q35_console(&original.snapshot()?, instance, proof)?;
        require_console(trial.inspector)?;
        ensure!(all_free(trial.inspector)?, "Driver slot ownership changed");
        trial
            .primary
            .as_mut()
            .context("Missing frame proof lease handle")?
            .ensure(u32::from(trial.slot), trial.mode)?;

        let verify_extension = || {
            require_console(trial.inspector)?;
            trial.check_originals()?;
            let active = Config::active()?;
            let layout = active.snapshot()?;
            active.verify_e1_q35_console(&layout, instance, proof)?;
            let path = layout.layout_target(instance)?;
            active.require_e1_capture_scope(Some(path.target))?;
            crate::windows_topology::require_nonprimary_monitor(path)?;
            let targets = active.target_inventory(instance)?;
            let [target] = targets.as_slice() else {
                anyhow::bail!("Expected the exact leased Backstage target");
            };
            const CID: u16 = (3 << 10) | (9 << 5) | 4;
            ensure!(
                target["edidIdsValid"] == true
                    && (target["edidManufactureId"] == CID
                        || target["edidManufactureId"] == CID.swap_bytes())
                    && target["edidProductCodeId"] == 0xB500 + u32::from(trial.slot)
                    && target["targetAvailable"] == true
                    && !path.monitor_path.is_empty()
                    && (path.bounds.width, path.bounds.height)
                        == (trial.mode.width, trial.mode.height)
                    && trial
                        .primary
                        .as_ref()
                        .context("Missing frame proof lease")?
                        .owned_mode(u32::from(trial.slot))?
                        == Some(trial.mode),
                "The Q35 E1 lease does not identify the exact Backstage slot and extent"
            );
            Ok(path.clone())
        };
        let path = wait_until(DISPLAY_WAIT, &verify_extension)?;
        let verify = || {
            ensure!(
                verify_extension()? == path,
                "The Q35 E1 leased target changed"
            );
            Ok(())
        };
        let frames = capture.run(trial.home, &path, driver, trial.slot, verify)?;
        emit(
            "e1-frames",
            json!({
                "source": "IddCxFrameCapture", "slot": trial.slot, "path": path, "frames": frames,
            }),
        )
    }

    #[cfg(feature = "e3-probe")]
    pub(crate) fn e3_owned(
        guest: &GuestPin,
        pin: &ProbePin,
        private_home_root: &Path,
        case: &str,
        phase: &str,
    ) -> Result<()> {
        let case = crate::e3::Case::parse(case, phase)?;
        owned_fixture(guest, pin, private_home_root, case)
    }

    #[cfg(feature = "e3-probe")]
    pub(crate) fn e8_pre_show(
        guest: &GuestPin,
        pin: &ProbePin,
        private_home_root: &Path,
    ) -> Result<()> {
        owned_fixture(guest, pin, private_home_root, crate::e3::Case::pre_show())?;
        emit("complete", json!({"ok":true}))
    }

    #[cfg(feature = "e3-probe")]
    fn owned_fixture(
        guest: &GuestPin,
        pin: &ProbePin,
        private_home_root: &Path,
        case: crate::e3::Case,
    ) -> Result<()> {
        let plug = Plug {
            slot: 1,
            width: 1920,
            height: 1080,
            scale_percent: 100,
        };
        execute_trial(guest, pin, private_home_root, plug, |trial| {
            let driver = trial.inspector.identity();
            let baseline = trial.topology.capture_baseline(driver)?;
            trial.check_restored()?;
            require_console(trial.inspector)?;
            let primary = trial.primary.as_mut().context("Missing primary handle")?;
            ensure!(all_free(trial.inspector)?, "Driver slot ownership changed");
            primary.ensure(1, trial.mode)?;
            wait_until(DISPLAY_WAIT, || trial.topology.verify(driver, &[1]))?;
            let (placed, diagnostic_saved) = if case.wider_diagnostic() {
                use crate::topology::{DIAGNOSTIC_CONSOLE, DIAGNOSTIC_LEASE};
                use crate::windows_topology::temporary_wider_e3_edge;
                ensure!(
                    primary.owned_mode(1)? == Some(trial.mode),
                    "The exact diagnostic slot lease changed before placement"
                );
                let (active_before, active_after, saved_before, saved_after) =
                    temporary_wider_e3_edge(
                        driver.instance_id(),
                        trial.initial,
                        trial.initial_saved,
                    )?;
                let layout = trial.topology.verify(driver, &[1])?;
                emit(
                    "diagnostic-edge-placement",
                    json!({
                        "sharedEdgePixels":64, "persisted":false,
                        "primaryBounds":DIAGNOSTIC_CONSOLE, "slotBounds":DIAGNOSTIC_LEASE,
                        "activeBefore":active_before, "activeAfter":active_after,
                        "savedBefore":saved_before, "savedAfter":saved_after,
                    }),
                )?;
                (layout, Some(saved_after))
            } else {
                (trial.topology.place(driver, &[1], Some(&baseline))?, None)
            };
            let bounds = placed.bounds(1).context("Missing leased slot bounds")?;
            let current = snapshot()?;
            let path = current.layout_target(driver.instance_id())?.clone();
            ensure!(
                (
                    path.bounds.x,
                    path.bounds.y,
                    path.bounds.width,
                    path.bounds.height
                ) == (bounds.x, bounds.y, bounds.width, bounds.height)
                    && path.monitor_path.is_ascii()
                    && !path.monitor_path.is_empty(),
                "Could not bind the exact leased slot to a CCD monitor interface"
            );
            let verify = || {
                require_console(trial.inspector)?;
                trial.check_originals()?;
                if let Some(saved) = &diagnostic_saved {
                    ensure!(
                        Config::saved()?.snapshot()? == *saved,
                        "Saved topology changed during the temporary wider-edge diagnostic"
                    );
                }
                ensure!(
                    trial.topology.verify(driver, &[1])? == placed
                        && snapshot()?.layout_target(driver.instance_id())? == &path
                        && trial
                            .primary
                            .as_ref()
                            .context("Missing primary lease")?
                            .owned_mode(1)?
                            == Some(trial.mode),
                    "The E3 slot lease or its display identity changed"
                );
                Ok(())
            };
            verify()?;
            crate::e3::run(case, &path, verify)
        })
    }

    fn execute_trial(
        guest: &GuestPin,
        pin: &ProbePin,
        private_home_root: &Path,
        plug: Plug,
        run: impl FnOnce(&mut Trial<'_>) -> Result<()>,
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
        let initial_saved = Config::saved()?.snapshot()?;
        ensure!(
            !initial.paths.is_empty()
                && all_free(&inspector)?
                && initial.originals(inspector.identity().instance_id()).len()
                    == initial.paths.len()
                && initial
                    .paths
                    .iter()
                    .all(|path| !path.monitor_path.is_empty()),
            "The trial needs identifiable original console outputs and eight free driver slots"
        );
        let workspace = tempfile::Builder::new()
            .prefix("backstage-e2-production-")
            .tempdir_in(private_home_root)
            .context("Create a temporary workspace in the private probe directory")?;
        let home = workspace.path().join("primary");
        let other_home = workspace.path().join("additional");
        let slot = u8::try_from(plug.slot)?;
        let other_slot = additional_slot(slot);
        let mode = DisplayMode {
            width: plug.width,
            height: plug.height,
            scale_percent: plug.scale_percent,
        };
        let mut trial = Trial {
            inspector: &inspector,
            pin: &device_pin,
            initial: &initial,
            initial_saved: &initial_saved,
            home: &home,
            topology: Topology::new(home.join("layout.json")),
            other_topology: Topology::new(other_home.join("layout.json")),
            primary: Some(DisplayLeases::open(&home, true, Some(&device_pin))?),
            other: Some(DisplayLeases::open(&other_home, false, None)?),
            slot,
            other_slot,
            mode,
        };
        let result = run(&mut trial);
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
}
