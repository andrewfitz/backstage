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

const EXTRA_IDLE_GRACE: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub(super) struct OwnedDisplay {
    context: OperationContext,
    reservation: Option<(AppOwner, u64)>,
    last_used: Instant,
    plugged: bool,
}

impl DisplayBackend {
    pub(super) fn reserve(
        &self,
        state: &mut State,
        requested: Option<DisplayRequest>,
        context: &OperationContext,
        owner: &AppOwner,
    ) -> BackendResult<(u32, Monitor)> {
        let requested = match requested {
            Some(DisplayRequest::New) => SlotRequest::New,
            Some(DisplayRequest::Existing(slot)) => SlotRequest::Slot(slot),
            None => context
                .settings
                .get("BACKSTAGE_DISPLAY")
                .map(|s| s.parse())
                .transpose()
                .map_err(error)?
                .unwrap_or(SlotRequest::Slot(self.host.primary_slot())),
        };
        let grant = self.policy(state, |policy| policy.grant(requested, actor(owner)))?;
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
        let action = self.policy(&state, |policy| {
            policy.move_app(id.pid, requested, actor(&owner))
        })?;
        if !state.apps.contains_key(&id) {
            return Err(BackendError::new("app is no longer managed"));
        }
        let (slot, monitor) = self.apply_grant(&mut state, action.grant, &request.context)?;
        let app = live_app(&mut state, id)?;
        if app.slot != slot {
            app.native.move_to(monitor)?;
            app.slot = slot;
        }
        if let Some(display) = state.slots.get_mut(&action.from) {
            display.last_used = Instant::now();
        }
        Ok(json!({"ok": true, "pid": id.pid, "display": slot}))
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
        let action = self.policy(&state, |policy| {
            policy.close(slot, actor(&owner), args.has("force"))
        })?;
        let DisplayClose::RehomeThenClose { primary, pids } = action else {
            return Ok(json!({"ok": true, "display": slot}));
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
        Ok(json!({"ok": true, "display": slot, "movedTo": primary,
            "rehomed": moved.iter().map(|id| id.pid).collect::<Vec<_>>()}))
    }

    fn policy<T>(
        &self,
        state: &State,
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
        let creatable = self.host.available_slots()?;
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
        let health = self.host.health().unwrap_or(DisplayHealth {
            on_console: false,
            real_display_on: false,
            adapter_ready: false,
            conflicting_layout: false,
        });
        let transition = state.suspension.observe(self.started.elapsed(), health);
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
        }
        Ok(())
    }

    fn hide_and_unplug(&self, state: &mut State) -> BackendResult<()> {
        if !state.hidden_for_suspend {
            for app in state.apps.values_mut().filter(|app| app.native.live()) {
                app.native.hide()?;
            }
            state.hidden_for_suspend = true;
        }
        for (slot, record) in state.slots.iter_mut().filter(|(_, record)| record.plugged) {
            self.host.unplug(*slot)?;
            record.plugged = false;
        }
        Ok(())
    }

    fn resume(&self, state: &mut State) -> BackendResult<()> {
        for (slot, record) in state.slots.iter_mut().filter(|(_, record)| !record.plugged) {
            self.host.plug(*slot, &record.context)?;
            record.plugged = true;
        }
        for app in state.apps.values_mut().filter(|app| app.native.live()) {
            let monitor = self.host.monitor(app.slot)?;
            app.native.resume(monitor)?;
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
