use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use backstage_backend::{
    BackendError, BackendMode, BackendResult, CommandRequest, DisplayRequest, OperationContext,
};
use backstage_core::{
    args::Args,
    placement::{DisplayHealth, DisplayTransition},
    registry::AppOwner,
    session::ProcessIdentity,
};
use backstage_launch::Monitor;
use serde_json::{Value, json};

use super::{DisplayBackend, State, live_app, suspended};
use crate::{
    error,
    parity::{
        DisplayActor, DisplayApp, DisplayClose, DisplayGrant, DisplayPolicy,
        DisplayRequest as SlotRequest, ExtraDisplay, Reservation,
    },
};

const EXTRA_IDLE_GRACE: Duration = Duration::from_secs(1800);

#[derive(Clone)]
pub(super) struct OwnedDisplay {
    context: OperationContext,
    reservation: Option<(AppOwner, u64)>,
    last_used: Instant,
    plugged: bool,
    bounds: Monitor,
}

impl DisplayBackend {
    pub(super) fn reserve(
        &self,
        state: &mut State,
        requested: Option<DisplayRequest>,
        context: &OperationContext,
        owner: &AppOwner,
    ) -> BackendResult<(u32, Monitor)> {
        let recent = || {
            state
                .apps
                .values()
                .filter(|app| &app.owner == owner && app.native.live())
                .max_by_key(|app| app.registered)
                .map(|app| app.slot)
                .unwrap_or_else(|| self.host.primary_slot())
        };
        let requested = match requested {
            Some(DisplayRequest::New) => SlotRequest::New,
            Some(DisplayRequest::Existing(slot)) => SlotRequest::Slot(slot),
            None => context
                .settings
                .get("BACKSTAGE_DISPLAY")
                .map(|s| s.parse())
                .transpose()
                .map_err(error)?
                .unwrap_or_else(|| SlotRequest::Slot(recent())),
        };
        let grant = self.policy(state, context, |policy| {
            policy.grant(requested, actor(owner))
        })?;
        self.apply_grant(state, grant, context)
    }

    pub(super) fn move_app(
        &self,
        id: ProcessIdentity,
        request: &CommandRequest,
        args: &Args,
    ) -> BackendResult<Value> {
        let requested = args
            .opt("display")
            .ok_or_else(|| BackendError::new("move needs --display N or new"))?
            .parse::<SlotRequest>()
            .map_err(error)?;
        let owner = AppOwner::Agent(request.context.session.clone());
        let mut state = self.state()?;
        let action = self.policy(&state, &request.context, |policy| {
            policy.move_app(id.pid, requested, actor(&owner))
        })?;
        if !state.apps.contains_key(&id) {
            return Err(BackendError::new("app is no longer managed"));
        }
        let (slot, monitor) = self.apply_grant(&mut state, action.grant, &request.context)?;
        let app = live_app(&mut state, id)?;
        let moved = usize::from(app.slot != slot);
        if app.slot != slot {
            app.native.move_to(monitor)?;
            app.slot = slot;
        }
        let current = app.native.windows()?;
        let windows_moved = if moved == 0 {
            0
        } else {
            current.iter().filter(|window| !window.minimized).count()
        };
        let windows = super::window_summaries(&current, Some(monitor));
        if let Some(display) = state.slots.get_mut(&action.from) {
            display.last_used = Instant::now();
        }
        Ok(
            json!({"ok": true, "pid": id.pid, "from": action.from, "display": slot, "moved": windows_moved, "windows": windows}),
        )
    }

    pub(super) fn close_display(
        &self,
        request: &CommandRequest,
        args: &Args,
    ) -> BackendResult<Value> {
        let slot = request
            .display
            .ok_or_else(|| BackendError::new("close-display requires a display slot"))?;
        let owner = AppOwner::Agent(request.context.session.clone());
        let mut state = self.state()?;
        let action = self.policy(&state, &request.context, |policy| {
            policy.close(slot, actor(&owner), args.has("force"))
        })?;
        let DisplayClose::RehomeThenClose { primary, pids } = action else {
            return Ok(
                json!({"ok": true, "display": slot, "closed": true, "moved": [], "movedTo": self.host.primary_slot()}),
            );
        };
        let previous = self.host.monitor(slot)?;
        let primary_monitor = if pids.is_empty() {
            None
        } else {
            Some(self.host.monitor(primary)?)
        };
        let mut moved = Vec::new();
        let migration = (|| {
            for (id, app) in state
                .apps
                .iter_mut()
                .filter(|(id, app)| app.slot == slot && pids.contains(&id.pid))
            {
                app.native
                    .move_to(primary_monitor.expect("a rehome has a primary monitor"))?;
                app.slot = primary;
                moved.push(*id);
            }
            self.host.unplug(slot)
        })();
        if let Err(failure) = migration {
            for id in moved {
                if let Some(app) = state.apps.get_mut(&id) {
                    app.native.move_to(previous)?;
                    app.slot = slot;
                }
            }
            return Err(failure);
        }
        state.slots.remove(&slot);
        Ok(
            json!({"ok": true, "display": slot, "closed": true, "movedTo": primary,
            "moved": moved.iter().map(|id| id.pid).collect::<Vec<_>>()}),
        )
    }

    fn policy<T>(
        &self,
        state: &State,
        context: &OperationContext,
        decide: impl FnOnce(&DisplayPolicy<'_>) -> Result<T, crate::parity::DisplayError>,
    ) -> BackendResult<T> {
        if !state.suspension.pixels_available() || !self.host.health()?.allows_pixels() {
            return Err(suspended());
        }
        let primary = self.host.primary_slot();
        let extras = state
            .slots
            .iter()
            .filter(|(slot, _)| **slot != primary)
            .map(|(&slot, record)| ExtraDisplay {
                slot,
                reservation: record
                    .reservation
                    .as_ref()
                    .map(|(owner, until_epoch)| Reservation {
                        owner,
                        until_epoch: *until_epoch,
                    }),
                closing: false,
            })
            .collect::<Vec<_>>();
        let apps = state
            .apps
            .iter()
            .map(|(id, app)| DisplayApp {
                pid: id.pid,
                owner: &app.owner,
                mode: BackendMode::Display,
                slot: Some(app.slot),
                live: app.native.live(),
            })
            .collect::<Vec<_>>();
        let configured = context
            .settings
            .get("BACKSTAGE_EXTRA_DISPLAYS")
            .map(|slots| {
                slots
                    .split(',')
                    .filter_map(|slot| slot.trim().parse::<u32>().ok())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| (2..=6).collect());
        let creatable = self
            .host
            .available_slots()?
            .into_iter()
            .filter(|slot| configured.contains(slot))
            .collect::<Vec<_>>();
        let policy = DisplayPolicy {
            available: true,
            primary,
            creatable: &creatable,
            extras: &extras,
            apps: &apps,
            pending_launches: &[],
            now_epoch: wall_epoch(),
        };
        decide(&policy).map_err(error)
    }

    fn apply_grant(
        &self,
        state: &mut State,
        grant: DisplayGrant<'_>,
        context: &OperationContext,
    ) -> BackendResult<(u32, Monitor)> {
        let slot = grant.slot;
        let monitor = if grant.create || !state.slots.get(&slot).is_some_and(|slot| slot.plugged) {
            self.host.plug(slot, context)?
        } else {
            self.host.monitor(slot)?
        };
        let record = state.slots.entry(slot).or_insert_with(|| OwnedDisplay {
            context: context.clone(),
            reservation: None,
            last_used: Instant::now(),
            plugged: true,
            bounds: monitor,
        });
        record.plugged = true;
        if grant.refresh_idle_lease {
            record.last_used = Instant::now();
        }
        if let Some(reservation) = grant.reservation {
            let until = context
                .settings
                .get("BACKSTAGE_RESERVATION_SECONDS")
                .and_then(|value| value.parse::<u64>().ok())
                .map_or(reservation.until_epoch, |value| {
                    wall_epoch().saturating_add(value)
                });
            record.reservation = Some((reservation.owner.clone(), until));
        }
        Ok((slot, monitor))
    }

    pub(super) fn reap_slots(&self, state: &mut State) -> BackendResult<()> {
        if !state.suspension.pixels_available() {
            return Ok(());
        }
        let primary = self.host.primary_slot();
        let wall = wall_epoch();
        let slots = state
            .slots
            .iter_mut()
            .filter_map(|(&slot, record)| {
                if slot == primary {
                    return None;
                }
                let used = state.apps.values().any(|app| app.slot == slot);
                if used {
                    record.last_used = Instant::now();
                }
                let reserved = record
                    .reservation
                    .as_ref()
                    .is_some_and(|(_, until)| *until > wall);
                let grace = record
                    .context
                    .settings
                    .get("BACKSTAGE_EXTRA_DISPLAY_GRACE")
                    .and_then(|value| value.parse::<u64>().ok())
                    .map(Duration::from_secs)
                    .unwrap_or(EXTRA_IDLE_GRACE);
                (!used && !reserved && record.last_used.elapsed() >= grace).then_some(slot)
            })
            .collect::<Vec<_>>();
        for slot in slots {
            self.host.unplug(slot)?;
            state.slots.remove(&slot);
        }
        Ok(())
    }

    pub(super) fn update_topology(&self, state: &mut State) -> BackendResult<()> {
        self.update_topology_at(state, self.started.elapsed())
    }

    fn update_topology_at(&self, state: &mut State, now: Duration) -> BackendResult<()> {
        let health = self.host.health().unwrap_or(DisplayHealth {
            on_console: false,
            real_display_on: false,
            adapter_ready: false,
            conflicting_layout: false,
        });
        let transition = state.suspension.observe(now, health);
        if transition != DisplayTransition::None {
            state.topology_epoch = state.topology_epoch.wrapping_add(1);
        }
        if !state.suspension.pixels_available() {
            self.hide_and_unplug(state)?;
        } else if transition == DisplayTransition::Resume {
            if let Err(failure) = self.resume(state) {
                state.suspension.resume_failed();
                state.hidden_for_suspend = false;
                self.hide_and_unplug(state)?;
                return Err(failure);
            }
            state.hidden_for_suspend = false;
        } else if let Err(failure) = self.reconcile_slots(state) {
            state.suspension.resume_failed();
            state.topology_epoch = state.topology_epoch.wrapping_add(1);
            self.hide_and_unplug(state)?;
            return Err(failure);
        }
        Ok(())
    }

    fn hide_and_unplug(&self, state: &mut State) -> BackendResult<()> {
        let hides = state
            .apps
            .values_mut()
            .filter(|app| app.native.live())
            .map(|app| app.native.hide());
        self.unplug_after_hiding(&mut state.slots, &mut state.hidden_for_suspend, hides)
    }

    fn unplug_after_hiding(
        &self,
        slots: &mut BTreeMap<u32, OwnedDisplay>,
        hidden: &mut bool,
        hides: impl Iterator<Item = BackendResult<()>>,
    ) -> BackendResult<()> {
        if !*hidden {
            // Keep trying other apps even when one cannot confirm its hide.
            hides.fold(Ok(()), Result::and)?;
            *hidden = true;
        }
        for (slot, record) in slots.iter_mut().filter(|(_, record)| record.plugged) {
            self.host.unplug(*slot)?;
            record.plugged = false;
        }
        Ok(())
    }

    fn resume(&self, state: &mut State) -> BackendResult<()> {
        for (slot, record) in state.slots.iter_mut().filter(|(_, record)| !record.plugged) {
            record.bounds = self.host.plug(*slot, &record.context)?;
            record.plugged = true;
        }
        for app in state.apps.values_mut().filter(|app| app.native.live()) {
            let monitor = self.host.monitor(app.slot)?;
            app.native.resume(monitor)?;
        }
        Ok(())
    }

    fn reconcile_slots(&self, state: &mut State) -> BackendResult<()> {
        for (&slot, record) in state.slots.iter_mut() {
            let monitor = self.host.monitor(slot)?;
            if monitor != record.bounds {
                state.topology_epoch = state.topology_epoch.wrapping_add(1);
                for app in state
                    .apps
                    .values_mut()
                    .filter(|app| app.slot == slot && app.native.live())
                {
                    app.native.resume(monitor)?;
                }
                record.bounds = monitor;
            }
        }
        Ok(())
    }
}

fn actor(owner: &AppOwner) -> DisplayActor<'_> {
    if *owner == AppOwner::User {
        DisplayActor::trusted_user()
    } else {
        DisplayActor::for_session(owner).expect("an agent owner is not the reserved user owner")
    }
}

fn wall_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::display::{DisplayHost, ManagedAudio};
    use backstage_backend::Cancellation;
    use backstage_launch::Window;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    #[derive(Default)]
    struct Host {
        console: AtomicBool,
        fail_secondary: AtomicBool,
        slots: Mutex<std::collections::BTreeMap<u32, Monitor>>,
    }

    impl DisplayHost for Host {
        fn health(&self) -> BackendResult<DisplayHealth> {
            Ok(DisplayHealth {
                on_console: self.console.load(Ordering::Acquire),
                real_display_on: true,
                adapter_ready: true,
                conflicting_layout: false,
            })
        }

        fn available_slots(&self) -> BackendResult<Vec<u32>> {
            Ok(vec![1, 8])
        }
        fn primary_slot(&self) -> u32 {
            1
        }

        fn monitor(&self, slot: u32) -> BackendResult<Monitor> {
            self.slots
                .lock()
                .unwrap()
                .get(&slot)
                .copied()
                .ok_or_else(|| BackendError::new("test slot is unplugged"))
        }

        fn user_monitor(&self) -> BackendResult<Monitor> {
            Ok(Monitor {
                left: 0,
                top: 0,
                right: 1600,
                bottom: 900,
            })
        }

        fn physical_monitor_of(&self, _: &Window) -> BackendResult<Option<Monitor>> {
            self.user_monitor().map(Some)
        }

        fn plug(&self, slot: u32, _: &OperationContext) -> BackendResult<Monitor> {
            if slot == 8 && self.fail_secondary.load(Ordering::Acquire) {
                return Err(BackendError::new("simulated plug failure"));
            }
            let left = i32::try_from(slot).unwrap() * 2000;
            let monitor = Monitor {
                left,
                top: 0,
                right: left + 1600,
                bottom: 900,
            };
            self.slots.lock().unwrap().insert(slot, monitor);
            Ok(monitor)
        }

        fn unplug(&self, slot: u32) -> BackendResult<()> {
            self.slots.lock().unwrap().remove(&slot);
            Ok(())
        }

        fn diagnostics(&self) -> BackendResult<Value> {
            Ok(json!({}))
        }

        fn execute(
            &self,
            _: &CommandRequest,
            _: &[Window],
            _: &dyn Cancellation,
        ) -> BackendResult<Value> {
            panic!("this test does not execute desktop commands")
        }

        fn audio_available(&self) -> bool {
            false
        }
        fn audio_measurement_available(&self) -> bool {
            false
        }
        fn mute(&self, _: ProcessIdentity, _: &[u32]) -> BackendResult<Box<dyn ManagedAudio>> {
            panic!("this test does not change audio")
        }
    }

    #[test]
    fn failed_hide_attempts_both_apps_and_keeps_slots_until_retry_succeeds() {
        let home = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::default());
        host.console.store(true, Ordering::Release);
        let backend = DisplayBackend::new(home.path().into(), host.clone(), None).unwrap();
        let mut state = backend.state().unwrap();
        let mut context = OperationContext {
            session: "agent".into(),
            ..Default::default()
        };
        context
            .settings
            .insert("BACKSTAGE_EXTRA_DISPLAYS".into(), "8".into());
        let owner = AppOwner::Agent(context.session.clone());
        backend.reserve(&mut state, None, &context, &owner).unwrap();
        backend
            .reserve(&mut state, Some(DisplayRequest::New), &context, &owner)
            .unwrap();

        let mut visible = [true; 2];
        let first_attempt = visible.iter_mut().enumerate().map(|(app, visible)| {
            if app == 0 {
                return Err(BackendError::new("simulated hide failure"));
            }
            *visible = false;
            Ok(())
        });
        let State {
            slots,
            hidden_for_suspend,
            ..
        } = &mut *state;
        assert!(
            backend
                .unplug_after_hiding(slots, hidden_for_suspend, first_attempt)
                .is_err()
        );
        assert_eq!(visible, [true, false]);
        assert!(!*hidden_for_suspend);
        assert_eq!(host.slots.lock().unwrap().len(), 2);
        assert!(slots.values().all(|slot| slot.plugged));

        let retry = visible.iter_mut().map(|visible| {
            *visible = false;
            Ok(())
        });
        backend
            .unplug_after_hiding(slots, hidden_for_suspend, retry)
            .unwrap();
        assert_eq!(visible, [false, false]);
        assert!(*hidden_for_suspend);
        assert!(host.slots.lock().unwrap().is_empty());
        assert_eq!(slots.len(), 2);
        assert!(slots.values().all(|slot| !slot.plugged));
    }

    #[test]
    fn failed_resume_unplugs_partial_leases_and_retries_after_console_recovery() {
        let home = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::default());
        host.console.store(true, Ordering::Release);
        let backend = DisplayBackend::new(home.path().into(), host.clone(), None).unwrap();
        let mut state = backend.state().unwrap();
        let mut context = OperationContext {
            session: "agent".into(),
            ..Default::default()
        };
        context
            .settings
            .insert("BACKSTAGE_EXTRA_DISPLAYS".into(), "8".into());
        let owner = AppOwner::Agent(context.session.clone());
        assert_eq!(
            backend
                .reserve(&mut state, None, &context, &owner)
                .unwrap()
                .0,
            1
        );
        assert_eq!(
            backend
                .reserve(&mut state, Some(DisplayRequest::New), &context, &owner)
                .unwrap()
                .0,
            8
        );
        assert_eq!(host.slots.lock().unwrap().len(), 2);
        host.console.store(false, Ordering::Release);
        backend
            .update_topology_at(&mut state, Duration::from_secs(1))
            .unwrap();
        assert!(!state.suspension.pixels_available());
        assert!(host.slots.lock().unwrap().is_empty());
        host.console.store(true, Ordering::Release);
        host.fail_secondary.store(true, Ordering::Release);
        backend
            .update_topology_at(&mut state, Duration::from_secs(2))
            .unwrap();
        assert!(
            backend
                .update_topology_at(&mut state, Duration::from_secs(5))
                .is_err()
        );
        assert!(!state.suspension.pixels_available());
        assert!(host.slots.lock().unwrap().is_empty());
        host.fail_secondary.store(false, Ordering::Release);
        backend
            .update_topology_at(&mut state, Duration::from_secs(6))
            .unwrap();
        backend
            .update_topology_at(&mut state, Duration::from_secs(9))
            .unwrap();
        assert!(state.suspension.pixels_available());
        assert_eq!(host.slots.lock().unwrap().len(), 2);
    }
}
