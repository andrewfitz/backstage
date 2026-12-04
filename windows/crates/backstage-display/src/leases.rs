use serde::Serialize;

/// The daemon's session and current input-desktop status.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Session {
    pub process: u32,
    pub console: u32,
    pub input_desktop_is_default: bool,
}

impl Session {
    pub fn is_active_console(self) -> bool {
        self.process != 0 && self.process == self.console && self.input_desktop_is_default
    }
}

#[cfg(any(windows, test))]
mod engine {
    use std::collections::{BTreeMap, BTreeSet};

    use anyhow::{Context, Result, bail, ensure};
    use serde::{Deserialize, Serialize};

    use super::Session;
    use crate::protocol::{Lease, check_slot};
    use crate::request::RequestPending;
    use crate::{DisplayMode, DriverState, MAX_SLOTS, SlotState};

    #[derive(Clone, Copy, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Record {
        pub lease: Lease,
        pub session: u32,
        pub mode: DisplayMode,
    }

    pub(crate) type Records = BTreeMap<u32, Record>;

    pub(crate) trait Transport {
        fn session(&self) -> Result<Session>;
        fn state(&self) -> Result<DriverState>;
        fn plug(&self, slot: u32, mode: DisplayMode) -> Result<Lease>;
        fn claim(&self, slot: u32, lease: Lease) -> Result<Lease>;
        fn unplug(&self, slot: u32) -> Result<()>;
        fn set_linger(&self, slot: u32, seconds: u32) -> Result<()>;
    }

    pub(crate) trait Store {
        fn save(&self, records: &Records) -> Result<()>;
    }

    #[derive(Debug, Serialize)]
    pub struct SlotDiagnostic {
        pub slot: u32,
        pub driver: SlotState,
        pub journaled: bool,
        pub cleanup_pending: bool,
        pub request_uncertain: bool,
    }

    pub(crate) struct Engine<D, J> {
        pub device: D,
        pub journal: J,
        records: Records,
        cleanup: BTreeSet<u32>,
        ambiguous: BTreeSet<u32>,
        default_home: bool,
        allow_handoff: bool,
    }

    impl<D: Transport, J: Store> Engine<D, J> {
        pub(crate) fn new(device: D, journal: J, records: Records, default_home: bool) -> Self {
            Self {
                device,
                journal,
                records,
                cleanup: BTreeSet::new(),
                ambiguous: BTreeSet::new(),
                default_home,
                allow_handoff: true,
            }
        }

        #[cfg(any(test, feature = "e1-frame-probe"))]
        pub(crate) fn without_handoff(mut self) -> Result<Self> {
            ensure!(
                self.records.is_empty() && self.cleanup.is_empty() && self.ambiguous.is_empty(),
                "A fresh E1 lease journal is required"
            );
            self.allow_handoff = false;
            Ok(self)
        }

        pub(crate) fn diagnostics(&self, state: &DriverState) -> Vec<SlotDiagnostic> {
            state
                .slots
                .iter()
                .copied()
                .enumerate()
                .map(|(index, driver)| {
                    let slot = index as u32 + 1;
                    SlotDiagnostic {
                        slot,
                        driver,
                        journaled: self.records.contains_key(&slot),
                        cleanup_pending: self.cleanup.contains(&slot),
                        request_uncertain: self.ambiguous.contains(&slot),
                    }
                })
                .collect()
        }

        fn check_home_slot(&self, slot: u32) -> Result<()> {
            check_slot(slot)?;
            ensure!(
                self.default_home || slot != 1,
                "display 1 is reserved for the default home"
            );
            Ok(())
        }

        pub(crate) fn choose_primary(&self, requested: Option<u32>) -> Result<u32> {
            if let Some(slot) = requested {
                self.check_home_slot(slot)?;
                return Ok(slot);
            }
            if self.default_home {
                return Ok(1);
            }
            let state = self.device.state()?;
            (2..=6)
                .find(|&slot| {
                    let driver = state.slots[(slot - 1) as usize];
                    (driver.is_free() || self.is_committed(slot, driver))
                        && !self.cleanup.contains(&slot)
                })
                .context("displays 2 through 6 are all in use")
        }

        pub(crate) fn acquire_primary(
            &mut self,
            requested: Option<u32>,
            mode: DisplayMode,
        ) -> Result<u32> {
            if requested.is_some() || self.default_home {
                let slot = self.choose_primary(requested)?;
                self.ensure(slot, mode)?;
                return Ok(slot);
            }
            for slot in 2..=6 {
                let driver = self.device.state()?.slot(slot)?;
                if self.cleanup.contains(&slot)
                    || !(driver.is_free() || self.is_committed(slot, driver))
                {
                    continue;
                }
                match self.ensure(slot, mode) {
                    Ok(()) => return Ok(slot),
                    Err(error) => {
                        if error.is::<RequestPending>() {
                            return Err(error);
                        }
                        let current = self.device.state()?.slot(slot)?;
                        if self.cleanup.contains(&slot) || current.is_owned() || current.is_free() {
                            return Err(error);
                        }
                        // A different owner won this startup race. Try the next slot.
                    }
                }
            }
            bail!("displays 2 through 6 are all in use");
        }

        pub(crate) fn available_slots(&self) -> Result<Vec<u32>> {
            let state = self.device.state()?;
            Ok((1..=MAX_SLOTS)
                .filter(|&slot| {
                    let driver = state.slots[(slot - 1) as usize];
                    self.check_home_slot(slot).is_ok()
                        && !self.cleanup.contains(&slot)
                        && (driver.is_free() || self.is_committed(slot, driver))
                })
                .collect())
        }

        pub(crate) fn owned_mode(&self, slot: u32) -> Result<Option<DisplayMode>> {
            self.check_home_slot(slot)?;
            let session = self.device.session()?;
            let state = self.device.state()?;
            let driver = state.slot(slot)?;
            if session.is_active_console()
                && state.active_console_session_id == session.process
                && self.is_committed(slot, driver)
            {
                return Ok(driver.mode());
            }
            Ok(None)
        }

        fn is_committed(&self, slot: u32, driver: SlotState) -> bool {
            driver.is_owned()
                && !self.cleanup.contains(&slot)
                && self.records.get(&slot).is_some_and(|record| {
                    record.session == driver.owner_session_id && Some(record.mode) == driver.mode()
                })
        }

        fn save(&mut self, slot: u32, record: Option<Record>) -> Result<()> {
            let mut next = self.records.clone();
            if let Some(record) = record {
                next.insert(slot, record);
            } else if next.remove(&slot).is_none() {
                return Ok(());
            }
            self.journal
                .save(&next)
                .with_context(|| format!("Save Backstage display {slot} lease journal"))?;
            self.records = next;
            Ok(())
        }

        pub(crate) fn ensure(&mut self, slot: u32, mode: DisplayMode) -> Result<()> {
            self.check_home_slot(slot)?;
            mode.check()?;
            let session = self.device.session()?;
            let state = self.device.state()?;
            ensure!(
                session.is_active_console() && state.active_console_session_id == session.process,
                "Backstage displays require the unlocked local console"
            );
            let mut driver = state.slot(slot)?;
            if self.ambiguous.contains(&slot) {
                self.unplug(slot)?;
                bail!(
                    "Display {slot} ownership reconciled after an uncertain driver request; retry explicitly"
                );
            }
            if self.cleanup.contains(&slot) {
                self.unplug(slot)?;
                driver = self.device.state()?.slot(slot)?;
            }

            if self.is_committed(slot, driver) {
                ensure!(
                    driver.mode() == Some(mode),
                    "display {slot} already has a different mode"
                );
                return Ok(());
            }
            ensure!(
                !driver.is_owned(),
                "display {slot} has an uncommitted Backstage lease"
            );

            let mut acquired = None;
            if self.allow_handoff
                && driver.is_lingering()
                && let Some(record) = self.records.get(&slot)
                && record.session == session.process
                && driver.owner_session_id == session.process
                && driver.mode() == Some(record.mode)
            {
                match self.device.claim(slot, record.lease) {
                    Ok(lease) => acquired = Some(lease),
                    Err(error) if error.is::<RequestPending>() => {
                        return Err(self.mark_ambiguous(slot, error));
                    }
                    Err(error) => {
                        driver = match self.device.state().and_then(|state| state.slot(slot)) {
                            Ok(driver) if driver.is_free() => driver,
                            _ => return Err(self.rollback(slot, error)),
                        };
                    }
                }
            }
            if acquired.is_some() && driver.mode() != Some(mode) {
                // The old lease has been authenticated. Remove it before replacing the mode.
                self.cleanup.insert(slot);
                self.unplug(slot)?;
                driver = self.device.state()?.slot(slot)?;
                acquired = None;
            }
            let lease = match acquired {
                Some(lease) => lease,
                None => {
                    ensure!(
                        driver.is_free(),
                        "display {slot} is in use by another lease"
                    );
                    self.device
                        .plug(slot, mode)
                        .map_err(|error| self.rollback(slot, error))?
                }
            };

            // Publish a rotated token before asking the driver to keep the monitor after exit.
            // Failed operations never report a usable display, even if cleanup needs a retry.
            self.cleanup.insert(slot);
            let result = (|| {
                ensure!(lease.0 != [0; 16], "Backstage returned an empty lease");
                self.save(
                    slot,
                    Some(Record {
                        lease,
                        session: session.process,
                        mode,
                    }),
                )?;
                if self.allow_handoff {
                    let seconds = if self.default_home && slot == 1 {
                        15
                    } else {
                        0
                    };
                    self.device.set_linger(slot, seconds)?;
                }
                let state = self.device.state()?;
                let driver = state.slot(slot)?;
                ensure!(
                    self.device.session()?.is_active_console()
                        && state.active_console_session_id == session.process
                        && driver.is_owned()
                        && driver.owner_session_id == session.process
                        && driver.mode() == Some(mode),
                    "Backstage display {slot} changed ownership or mode during acquisition"
                );
                Ok(())
            })();
            if let Err(error) = result {
                return Err(self.rollback(slot, error));
            }
            self.cleanup.remove(&slot);
            Ok(())
        }

        fn mark_ambiguous(&mut self, slot: u32, error: anyhow::Error) -> anyhow::Error {
            self.cleanup.insert(slot);
            self.ambiguous.insert(slot);
            error.context(format!(
                "Display {slot} quarantined until driver ownership can be reconciled"
            ))
        }

        fn rollback(&mut self, slot: u32, error: anyhow::Error) -> anyhow::Error {
            if error.is::<RequestPending>() {
                return self.mark_ambiguous(slot, error);
            }
            self.cleanup.insert(slot);
            // Use the same handle to clear linger and remove the slot. A failed or
            // malformed reply may follow an IOCTL that changed kernel state.
            let cleanup = (|| {
                let driver = self.device.state()?.slot(slot)?;
                if driver.is_owned() {
                    self.remove_owned(slot)?;
                } else if !driver.is_free() {
                    // An unrelated handle owns it. Preserve any existing token for a
                    // lingering display and let the normal token check decide.
                    self.cleanup.remove(&slot);
                    return Ok(());
                }
                self.cleanup.remove(&slot);
                self.save(slot, None)
            })();
            match cleanup {
                Ok(()) => error,
                Err(cleanup_error) => {
                    if cleanup_error.is::<RequestPending>() {
                        self.ambiguous.insert(slot);
                    }
                    error.context(format!("display {slot} rollback failed: {cleanup_error:#}"))
                }
            }
        }

        fn remove_owned(&self, slot: u32) -> Result<()> {
            // UNPLUG is authoritative. Also clear linger so a close during a
            // failed explicit removal will not leave an unmanaged monitor.
            if self.allow_handoff
                && let Err(error) = self.device.set_linger(slot, 0)
                && error.is::<RequestPending>()
            {
                return Err(error);
            }
            self.device.unplug(slot)
        }

        pub(crate) fn unplug(&mut self, slot: u32) -> Result<()> {
            self.check_home_slot(slot)?;
            let driver = self.device.state()?.slot(slot)?;
            if driver.is_owned() {
                // The current handle authorizes cleanup. Quarantine the slot
                // until removal succeeds if the driver rejects this attempt.
                self.cleanup.insert(slot);
                if let Err(error) = self.remove_owned(slot) {
                    return Err(if error.is::<RequestPending>() {
                        self.mark_ambiguous(slot, error)
                    } else {
                        error
                    });
                }
            } else if driver.is_lingering() && self.records.contains_key(&slot) {
                bail!("display {slot} is lingering without an owned handle");
            }
            self.save(slot, None)?;
            self.cleanup.remove(&slot);
            self.ambiguous.remove(&slot);
            Ok(())
        }
    }
}

#[cfg(windows)]
pub use engine::SlotDiagnostic;

#[cfg(all(windows, test))]
pub(crate) use engine::Record;
#[cfg(windows)]
pub(crate) use engine::{Records, Store, Transport};

#[cfg(windows)]
mod native {
    use std::path::Path;

    use anyhow::Result;
    use serde::Serialize;

    use super::{Session, SlotDiagnostic, engine::Engine};
    use crate::journal::Journal;
    use crate::{DevicePin, DisplayMode, DriverDevice, DriverIdentity, DriverState, DriverVersion};

    #[derive(Debug, Serialize)]
    pub struct Diagnostics {
        pub device: DriverIdentity,
        pub version: DriverVersion,
        pub session: Session,
        pub driver_console_session: u32,
        pub slots: Vec<SlotDiagnostic>,
    }

    /// One daemon home's ownership of driver slots. Keep it alive for the full
    /// daemon lifetime. Each mutation is serialized by an exclusive borrow.
    pub struct DisplayLeases(Engine<DriverDevice, Journal>);

    impl DisplayLeases {
        #[cfg(feature = "e1-linger-trace")]
        pub fn trace_e1_linger(&mut self, trace: crate::E1LingerTrace) {
            self.0.device.e1_linger_trace = Some(trace);
        }

        pub fn open(home: &Path, default_home: bool, pin: Option<&DevicePin>) -> Result<Self> {
            let device = DriverDevice::open(pin, true)?;
            let (journal, records) = Journal::open(home, device.identity().instance_id())?;
            Ok(Self(Engine::new(device, journal, records, default_home)))
        }

        /// Open a fresh E1 proof lease with the driver's zero-linger default.
        /// The fixture keeps this handle for the entire proof and never hands it off.
        #[cfg(feature = "e1-frame-probe")]
        pub fn into_e1_without_handoff(self) -> Result<Self> {
            Ok(Self(self.0.without_handoff()?))
        }

        pub fn identity(&self) -> &DriverIdentity {
            self.0.device.identity()
        }

        pub fn state(&self) -> Result<DriverState> {
            self.0.device.state()
        }

        /// Choose a primary once per daemon. Acquisition still rechecks the
        /// exact slot and uses the driver to arbitrate races across homes.
        pub fn choose_primary(&self, requested: Option<u32>) -> Result<u32> {
            self.0.choose_primary(requested)
        }

        /// Acquire an initial primary slot. For an unpinned additional home,
        /// try the next shared slot if another daemon wins the startup race.
        pub fn acquire_primary(
            &mut self,
            requested: Option<u32>,
            mode: DisplayMode,
        ) -> Result<u32> {
            self.0.acquire_primary(requested, mode)
        }

        pub fn available_slots(&self) -> Result<Vec<u32>> {
            self.0.available_slots()
        }

        /// Acquire this exact slot, adopting its authenticated lingering lease
        /// when possible. The caller is responsible for topology health checks.
        pub fn ensure(&mut self, slot: u32, mode: DisplayMode) -> Result<()> {
            self.0.ensure(slot, mode)
        }

        pub fn unplug(&mut self, slot: u32) -> Result<()> {
            self.0.unplug(slot)
        }

        pub fn owned_mode(&self, slot: u32) -> Result<Option<DisplayMode>> {
            self.0.owned_mode(slot)
        }

        pub fn diagnostics(&self) -> Result<Diagnostics> {
            let state = self.state()?;
            Ok(Diagnostics {
                device: self.identity().clone(),
                version: self.0.device.version(),
                session: Session::read()?,
                driver_console_session: state.active_console_session_id,
                slots: self.0.diagnostics(&state),
            })
        }
    }
}

#[cfg(windows)]
pub use native::{Diagnostics, DisplayLeases};

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use anyhow::{Result, ensure};

    use super::Session;
    use super::engine::{Engine, Records, Store, Transport};
    use crate::protocol::Lease;
    use crate::request::RequestPending;
    use crate::{DisplayMode, DriverState, SlotState};

    const MODE: DisplayMode = DisplayMode {
        width: 1024,
        height: 768,
        scale_percent: 100,
    };
    const SESSION: u32 = 3;
    const OLD: Lease = Lease([1; 16]);
    const NEW: Lease = Lease([2; 16]);

    #[derive(Clone)]
    struct Device(Rc<Fixture>);

    #[derive(Default)]
    struct Fixture {
        state: RefCell<DriverState>,
        saved: RefCell<Records>,
        calls: RefCell<Vec<&'static str>>,
        fail_save: Cell<bool>,
        fail_unplug: Cell<bool>,
        fail_linger: Cell<bool>,
        fail_plug_reply: Cell<bool>,
        ambiguous_claim: Cell<Option<bool>>,
        pending: Cell<bool>,
        slot_raced: Cell<bool>,
        locked_desktop: Cell<bool>,
    }

    impl Fixture {
        fn new() -> Rc<Self> {
            let fixture = Rc::new(Self::default());
            fixture.state.borrow_mut().active_console_session_id = SESSION;
            fixture
        }

        fn engine(self: &Rc<Self>, default_home: bool) -> Engine<Device, Device> {
            Engine::new(
                Device(self.clone()),
                Device(self.clone()),
                self.saved.borrow().clone(),
                default_home,
            )
        }

        fn linger(&self, slot: u32, session: u32, lease: Lease) {
            self.state.borrow_mut().slots[(slot - 1) as usize] =
                SlotState::occupied(MODE, session, false, true);
            self.saved.borrow_mut().insert(
                slot,
                super::engine::Record {
                    lease,
                    session,
                    mode: MODE,
                },
            );
        }

        fn called(&self, call: &'static str) {
            self.calls.borrow_mut().push(call);
        }
    }

    impl Transport for Device {
        fn session(&self) -> Result<Session> {
            Ok(Session {
                process: SESSION,
                console: SESSION,
                input_desktop_is_default: !self.0.locked_desktop.get(),
            })
        }

        fn state(&self) -> Result<DriverState> {
            if self.0.pending.get() {
                return Err(RequestPending.into());
            }
            let state = self.0.state.borrow().clone();
            state.check()?;
            Ok(state)
        }

        fn plug(&self, slot: u32, mode: DisplayMode) -> Result<Lease> {
            self.0.called("plug");
            let mut state = self.0.state.borrow_mut();
            let state = &mut state.slots[(slot - 1) as usize];
            if self.0.slot_raced.replace(false) {
                *state = SlotState::occupied(mode, SESSION, false, false);
            }
            ensure!(state.is_free(), "slot busy");
            *state = SlotState::occupied(mode, SESSION, true, false);
            ensure!(!self.0.fail_plug_reply.get(), "malformed plug reply");
            Ok(NEW)
        }

        fn claim(&self, slot: u32, lease: Lease) -> Result<Lease> {
            self.0.called("claim");
            ensure!(lease.0 == OLD.0, "wrong lease");
            if let Some(completed) = self.0.ambiguous_claim.take() {
                if completed {
                    self.0.state.borrow_mut().slots[(slot - 1) as usize] =
                        SlotState::occupied(MODE, SESSION, true, false);
                }
                self.0.pending.set(true);
                return Err(RequestPending.into());
            }
            self.0.state.borrow_mut().slots[(slot - 1) as usize] =
                SlotState::occupied(MODE, SESSION, true, false);
            Ok(NEW)
        }

        fn unplug(&self, slot: u32) -> Result<()> {
            self.0.called("unplug");
            ensure!(!self.0.fail_unplug.get(), "failed unplug");
            let mut state = self.0.state.borrow_mut();
            let state = &mut state.slots[(slot - 1) as usize];
            assert!(
                state.is_owned(),
                "must never remove another handle's display"
            );
            *state = SlotState::default();
            Ok(())
        }

        fn set_linger(&self, _: u32, seconds: u32) -> Result<()> {
            self.0.called(match seconds {
                0 => "linger zero",
                15 => "linger default",
                _ => panic!("unexpected linger"),
            });
            ensure!(
                seconds == 0 || !self.0.fail_linger.get(),
                "failed to enable linger"
            );
            Ok(())
        }
    }

    impl Store for Device {
        fn save(&self, records: &Records) -> Result<()> {
            self.0.called("save");
            ensure!(!self.0.fail_save.get(), "failed save");
            self.0.saved.replace(records.clone());
            Ok(())
        }
    }

    #[test]
    fn e1_fresh_lease_skips_linger_on_acquire_and_unplug() {
        let fixture = Fixture::new();
        fixture.fail_linger.set(true);
        let mut leases = fixture.engine(true).without_handoff().unwrap();
        leases.ensure(1, MODE).unwrap();
        assert_eq!(leases.owned_mode(1).unwrap(), Some(MODE));
        leases.unplug(1).unwrap();
        assert_eq!(*fixture.calls.borrow(), ["plug", "save", "unplug", "save"]);
        assert!(fixture.saved.borrow().is_empty());
        assert!(fixture.state.borrow().slot(1).unwrap().is_free());
    }

    #[test]
    fn e1_fresh_lease_refuses_a_prior_handoff() {
        let fixture = Fixture::new();
        fixture.linger(1, SESSION, OLD);
        assert!(fixture.engine(true).without_handoff().is_err());
        fixture.saved.borrow_mut().clear();
        let mut leases = fixture.engine(true).without_handoff().unwrap();
        assert!(leases.ensure(1, MODE).is_err());
        assert!(fixture.calls.borrow().is_empty());
        assert!(fixture.state.borrow().slot(1).unwrap().is_lingering());
    }

    #[test]
    fn recover_rotates_token_before_enabling_linger() {
        let fixture = Fixture::new();
        fixture.linger(1, SESSION, OLD);
        let mut leases = fixture.engine(true);
        leases.ensure(1, MODE).unwrap();
        assert_eq!(*fixture.calls.borrow(), ["claim", "save", "linger default"]);
        assert_eq!(leases.owned_mode(1).unwrap(), Some(MODE));
        assert_eq!(fixture.saved.borrow()[&1].lease.0, NEW.0);
        let state = fixture.state.borrow();
        let diagnostics = serde_json::to_string(&leases.diagnostics(&state)).unwrap();
        assert!(!diagnostics.contains("lease"));
    }

    #[test]
    fn failed_rotated_token_persistence_removes_monitor_without_linger() {
        let fixture = Fixture::new();
        fixture.linger(1, SESSION, OLD);
        fixture.fail_save.set(true);
        let mut leases = fixture.engine(true);
        assert!(leases.ensure(1, MODE).is_err());
        assert_eq!(
            &fixture.calls.borrow()[..4],
            ["claim", "save", "linger zero", "unplug"]
        );
        assert_eq!(leases.owned_mode(1).unwrap(), None);
        assert!(fixture.state.borrow().slot(1).unwrap().is_free());

        fixture.fail_save.set(false);
        leases.ensure(1, MODE).unwrap();
        assert_eq!(fixture.saved.borrow()[&1].lease.0, NEW.0);
    }

    #[test]
    fn failed_rollback_quarantines_the_display_until_cleanup_can_retry() {
        let fixture = Fixture::new();
        fixture.fail_save.set(true);
        fixture.fail_unplug.set(true);
        let mut leases = fixture.engine(true);
        assert!(leases.ensure(2, MODE).is_err());
        assert_eq!(leases.owned_mode(2).unwrap(), None);
        assert!(!leases.available_slots().unwrap().contains(&2));
        fixture.fail_save.set(false);
        fixture.fail_unplug.set(false);
        leases.ensure(2, MODE).unwrap();
        assert_eq!(leases.owned_mode(2).unwrap(), Some(MODE));
    }

    #[test]
    fn acquired_slots_with_bad_ioctl_replies_are_removed() {
        let fixture = Fixture::new();
        fixture.fail_plug_reply.set(true);
        let mut leases = fixture.engine(true);
        assert!(leases.ensure(1, MODE).is_err());
        assert!(fixture.state.borrow().slot(1).unwrap().is_free());
        assert_eq!(*fixture.calls.borrow(), ["plug", "linger zero", "unplug"]);
    }

    #[test]
    fn failed_linger_removes_committed_token_and_monitor() {
        let fixture = Fixture::new();
        fixture.fail_linger.set(true);
        let mut leases = fixture.engine(true);
        assert!(leases.ensure(1, MODE).is_err());
        assert!(fixture.state.borrow().slot(1).unwrap().is_free());
        assert!(fixture.saved.borrow().is_empty());
    }

    #[test]
    fn exact_slot_race_never_takes_over_or_moves_to_a_different_slot() {
        let fixture = Fixture::new();
        fixture.slot_raced.set(true);
        let mut leases = fixture.engine(false);
        assert_eq!(leases.choose_primary(None).unwrap(), 2);
        assert!(leases.ensure(2, MODE).is_err());
        assert_eq!(leases.owned_mode(2).unwrap(), None);
        assert_eq!(leases.choose_primary(None).unwrap(), 3);
        assert_eq!(*fixture.calls.borrow(), ["plug"]);
        assert!(!leases.available_slots().unwrap().contains(&1));
        assert!(leases.choose_primary(Some(1)).is_err());
    }

    #[test]
    fn new_unpinned_home_retries_a_concurrent_primary_acquisition() {
        let fixture = Fixture::new();
        fixture.slot_raced.set(true);
        let mut leases = fixture.engine(false);
        assert_eq!(leases.acquire_primary(None, MODE).unwrap(), 3);
        assert_eq!(leases.owned_mode(2).unwrap(), None);
        assert_eq!(leases.owned_mode(3).unwrap(), Some(MODE));
        assert_eq!(
            *fixture.calls.borrow(),
            ["plug", "plug", "save", "linger zero"]
        );
    }

    #[test]
    fn lingering_lease_from_another_session_is_never_claimed() {
        let fixture = Fixture::new();
        fixture.linger(1, SESSION + 1, OLD);
        let mut leases = fixture.engine(true);
        assert!(leases.ensure(1, MODE).is_err());
        assert!(fixture.calls.borrow().is_empty());
    }

    #[test]
    fn wrong_lingering_token_is_never_used_to_unplug_or_replug() {
        let fixture = Fixture::new();
        fixture.linger(1, SESSION, NEW);
        let mut leases = fixture.engine(true);
        assert!(leases.ensure(1, MODE).is_err());
        assert!(fixture.state.borrow().slot(1).unwrap().is_lingering());
        assert_eq!(*fixture.calls.borrow(), ["claim"]);
    }

    #[test]
    fn timed_out_claim_retains_token_and_reconciles_without_replay() {
        for completed in [false, true] {
            let fixture = Fixture::new();
            fixture.linger(1, SESSION, OLD);
            fixture.ambiguous_claim.set(Some(completed));
            let mut leases = fixture.engine(true);
            assert!(leases.ensure(1, MODE).unwrap_err().is::<RequestPending>());
            assert!(leases.ensure(1, MODE).unwrap_err().is::<RequestPending>());
            assert_eq!(*fixture.calls.borrow(), ["claim"]);
            assert_eq!(fixture.saved.borrow()[&1].lease.0, OLD.0);

            fixture.pending.set(false);
            assert_eq!(leases.owned_mode(1).unwrap(), None);
            if !completed {
                assert!(leases.ensure(1, MODE).is_err());
                assert_eq!(*fixture.calls.borrow(), ["claim"]);
                assert_eq!(fixture.saved.borrow()[&1].lease.0, OLD.0);
                fixture.state.borrow_mut().slots[0] = SlotState::default();
            }
            assert!(leases.ensure(1, MODE).is_err());
            assert!(fixture.state.borrow().slot(1).unwrap().is_free());
            assert!(fixture.saved.borrow().is_empty());
            assert!(!fixture.calls.borrow().contains(&"plug"));
            leases.ensure(1, MODE).unwrap();
            assert_eq!(leases.owned_mode(1).unwrap(), Some(MODE));
        }
    }

    #[test]
    fn inactive_desktop_blocks_plug_but_allows_owned_unplug() {
        let fixture = Fixture::new();
        let mut leases = fixture.engine(true);
        leases.ensure(1, MODE).unwrap();
        fixture.locked_desktop.set(true);
        assert!(leases.ensure(2, MODE).is_err());
        leases.unplug(1).unwrap();
        assert!(fixture.saved.borrow().is_empty());
    }
}
