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

use super::{AppTransfer, DisplayBackend, PendingPlacement, State, suspended};
use crate::{
    error, lock_error,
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
    pub(super) plugged: bool,
    pub(super) bounds: Monitor,
    pub(super) version: Option<(u64, u64)>,
    pending_unplug: Option<PendingUnplug>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingUnplug {
    Suspend,
    Close,
}

struct PolicyInputs {
    primary: u32,
    console_version: u64,
    creatable: Vec<u32>,
    live: BTreeMap<ProcessIdentity, (Instant, bool)>,
}

impl PolicyInputs {
    fn live(&self, id: &ProcessIdentity, registered: Instant) -> bool {
        self.live
            .get(id)
            .filter(|(seen, _)| *seen == registered)
            .is_none_or(|(_, live)| *live)
    }

    fn decide<T>(
        &self,
        state: &State,
        decide: impl FnOnce(&DisplayPolicy<'_>) -> Result<T, crate::parity::DisplayError>,
    ) -> BackendResult<T> {
        if !state.pixels_available()
            || state
                .console_version
                .is_some_and(|version| version != self.console_version)
        {
            return Err(suspended());
        }
        let extras = state
            .slots
            .iter()
            .filter(|(slot, _)| **slot != self.primary)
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
                live: self.live(id, app.registered),
            })
            .collect::<Vec<_>>();
        let pending = state.pending_launches.iter().copied().collect::<Vec<_>>();
        decide(&DisplayPolicy {
            available: true,
            primary: self.primary,
            creatable: &self.creatable,
            extras: &extras,
            apps: &apps,
            pending_launches: &pending,
            now_epoch: wall_epoch(),
        })
        .map_err(error)
    }
}

impl DisplayBackend {
    pub(super) fn reserve(
        &self,
        requested: Option<DisplayRequest>,
        context: &OperationContext,
        owner: &AppOwner,
    ) -> BackendResult<(PendingPlacement<'_>, Monitor)> {
        let _transition = self.slot_transitions.lock().map_err(lock_error)?;
        let inputs = self.policy_inputs(context)?;
        let mut state = self.state()?;
        let requested = match requested {
            Some(DisplayRequest::New) => SlotRequest::New,
            Some(DisplayRequest::Existing(slot)) => SlotRequest::Slot(slot),
            None => context
                .settings
                .get("BACKSTAGE_DISPLAY")
                .map(|s| s.parse())
                .transpose()
                .map_err(error)?
                .unwrap_or_else(|| {
                    let recent = state
                        .apps
                        .iter()
                        .filter(|(id, app)| &app.owner == owner && inputs.live(id, app.registered))
                        .max_by_key(|(_, app)| app.registered)
                        .map_or(inputs.primary, |(_, app)| app.slot);
                    SlotRequest::Slot(recent)
                }),
        };
        let grant = inputs.decide(&state, |policy| policy.grant(requested, actor(owner)))?;
        let pending = self.hold_placement(&mut state, grant.slot)?;
        let existing = state.slots.get(&grant.slot).cloned();
        drop(state);
        let monitor = self.apply_grant(grant, existing, context, inputs.console_version)?;
        Ok((pending, monitor))
    }

    pub(super) fn move_app(
        &self,
        id: ProcessIdentity,
        request: &CommandRequest,
        args: &Args,
    ) -> BackendResult<Value> {
        self.host.window_placement_ready()?;
        let requested = args
            .opt("display")
            .ok_or_else(|| BackendError::new("move needs --display N or new"))?
            .parse::<SlotRequest>()
            .map_err(error)?;
        let owner = AppOwner::Agent(request.context.session.clone());
        let _transition = self.slot_transitions.lock().map_err(lock_error)?;
        let inputs = self.policy_inputs(&request.context)?;
        let (action, pending, existing, registered) = {
            let mut state = self.state()?;
            let action = inputs.decide(&state, |policy| {
                policy.move_app(id.pid, requested, actor(&owner))
            })?;
            let exact = state
                .apps
                .get(&id)
                .ok_or_else(|| BackendError::new("app is no longer managed"))?;
            if exact.owner != owner || exact.slot != action.from {
                return Err(BackendError::new("app placement changed before move"));
            }
            let registered = exact.registered;
            let existing = state.slots.get(&action.grant.slot).cloned();
            let pending = self.hold_placement(&mut state, action.grant.slot)?;
            (action, pending, existing, registered)
        };

        let slot = pending.slot;
        let monitor = self.apply_grant(
            action.grant,
            existing,
            &request.context,
            inputs.console_version,
        )?;
        let mut transfer = self.transfer_app(id)?;
        let app = transfer.app();
        if app.registered != registered || app.slot != action.from || !app.native.live() {
            return Err(BackendError::new("app placement changed before move"));
        }
        let moved = app.slot != slot;
        if moved {
            app.native.move_to(monitor)?;
            app.slot = slot;
            if let Some(display) = self.state()?.slots.get_mut(&action.from) {
                display.last_used = Instant::now();
            }
        }
        let current = app.native.windows()?;
        let windows_moved = if moved {
            current.iter().filter(|window| !window.minimized).count()
        } else {
            0
        };
        let windows = super::window_summaries(&current, Some(monitor));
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
        let _transition = self.slot_transitions.lock().map_err(lock_error)?;
        let inputs = self.policy_inputs(&request.context)?;
        let (primary, apps, _pending) = {
            let mut state = self.state()?;
            let action = inputs.decide(&state, |policy| {
                policy.close(slot, actor(&owner), args.has("force"))
            })?;
            let DisplayClose::RehomeThenClose { primary, pids } = action else {
                return Ok(
                    json!({"ok": true, "display": slot, "closed": true, "moved": [], "movedTo": inputs.primary}),
                );
            };
            if !state.busy_apps.is_empty() || state.pending_launches.contains(&primary) {
                return Err(placement_in_progress());
            }
            let apps = state
                .apps
                .iter()
                .filter(|(id, app)| app.slot == slot && pids.contains(&id.pid))
                .map(|(&id, app)| (id, app.registered))
                .collect::<Vec<_>>();
            let pending = self.hold_placement(&mut state, slot)?;
            (primary, apps, pending)
        };

        let previous = if apps.is_empty() {
            None
        } else {
            self.host.window_placement_ready()?;
            Some(self.verified_lease(slot)?)
        };
        let mut moved = Vec::new();
        let mut unplug_failed = false;
        let migration = (|| {
            if !apps.is_empty() {
                let destination = self.verified_lease(primary)?;
                for (id, registered) in apps {
                    let mut transfer = self.transfer_app(id)?;
                    let app = transfer.app();
                    if app.slot != slot || app.registered != registered {
                        return Err(BackendError::new("app placement changed during close"));
                    }
                    if app.native.live() {
                        if self.verified_lease(primary)? != destination {
                            return Err(suspended());
                        }
                        app.native.move_to(destination.0)?;
                        app.slot = primary;
                        moved.push((id, transfer));
                    }
                }
            }
            let unplug = self.unplug_slot(slot, moved.len(), Some(slot));
            // A cleanup failure does not tell us whether the lease survived.
            unplug_failed = unplug.is_err();
            if !unplug? {
                return Err(placement_in_progress());
            }
            Ok(())
        })();
        if let Err(mut failure) = migration {
            let mut remaining = Vec::new();
            for (id, transfer) in &mut moved {
                let app = transfer.app();
                if !unplug_failed
                    && let Some(previous) = previous
                    && self
                        .verified_lease(slot)
                        .is_ok_and(|current| current == previous)
                    && app.native.move_to(previous.0).is_ok()
                {
                    app.slot = slot;
                } else {
                    remaining.push(id.pid);
                }
            }
            if !remaining.is_empty() {
                failure.details.insert("moved".into(), json!(remaining));
                failure.details.insert("movedTo".into(), json!(primary));
            }
            return Err(failure);
        }
        self.state()?.slots.remove(&slot);
        Ok(json!({
            "ok": true, "display": slot, "closed": true, "movedTo": primary,
            "moved": moved.iter().map(|(id, _)| id.pid).collect::<Vec<_>>()
        }))
    }

    fn verified_lease(&self, slot: u32) -> BackendResult<(Monitor, (u64, u64))> {
        let before = self.host.display_version(slot)?;
        if !self.host.health()?.allows_pixels() {
            return Err(suspended());
        }
        let monitor = self.host.monitor(slot)?;
        if self.host.display_version(slot)? != before {
            return Err(suspended());
        }
        Ok((monitor, before))
    }

    fn policy_inputs(&self, context: &OperationContext) -> BackendResult<PolicyInputs> {
        let console_version = self.host.console_version();
        if !self.host.health()?.allows_pixels() {
            return Err(suspended());
        }
        let primary = self.host.primary_slot();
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
            .collect();
        let candidates = self
            .state()?
            .apps
            .iter()
            .map(|(&id, app)| (id, app.registered, app.native.ownership()))
            .collect::<Vec<_>>();
        let live = candidates
            .into_iter()
            .map(|(id, registered, ownership)| {
                let live = ownership
                    .members()
                    .map_or(true, |members| !members.is_empty());
                (id, (registered, live))
            })
            .collect();
        if self.host.console_version() != console_version {
            return Err(suspended());
        }
        Ok(PolicyInputs {
            primary,
            console_version,
            creatable,
            live,
        })
    }

    fn apply_grant(
        &self,
        grant: DisplayGrant<'_>,
        existing: Option<OwnedDisplay>,
        context: &OperationContext,
        console_version: u64,
    ) -> BackendResult<Monitor> {
        let slot = grant.slot;
        if existing
            .as_ref()
            .is_some_and(|record| record.pending_unplug.is_some())
        {
            return Err(BackendError::new("display unplug cleanup is pending"));
        }
        let existing = existing.filter(|record| record.plugged && !grant.create);
        let plugging = existing.is_none();
        if plugging {
            let mut state = self.state()?;
            state.topology_busy = true;
            advance_epoch(&mut state);
        }
        let prepared = if plugging {
            self.host.plug(slot, context)
        } else {
            self.host.monitor(slot)
        }
        .map(|monitor| (monitor, self.host.display_version(slot)));
        let unchanged_console = self.host.console_version() == console_version;
        let mut state = self.state()?;
        if plugging {
            state.topology_busy = false;
        }
        let (monitor, version) = prepared?;
        if let Some(existing) = existing
            && (monitor != existing.bounds || version.as_ref().ok().copied() != existing.version)
        {
            return Err(BackendError::new("hidden display changed before placement"));
        }
        let record = state.slots.entry(slot).or_insert_with(|| OwnedDisplay {
            context: context.clone(),
            reservation: None,
            last_used: Instant::now(),
            plugged: true,
            bounds: monitor,
            version: None,
            pending_unplug: None,
        });
        record.plugged = true;
        record.bounds = monitor;
        record.version = version.as_ref().ok().copied();
        version?;
        if !unchanged_console {
            return Err(suspended());
        }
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
        state.console_version.get_or_insert(console_version);
        Ok(monitor)
    }

    pub(super) fn reap_slots(&self) -> BackendResult<()> {
        let _transition = self.slot_transitions.lock().map_err(lock_error)?;
        {
            let state = self.state()?;
            if !state.pixels_available() || state.slots.is_empty() {
                return Ok(());
            }
        }
        let primary = self.host.primary_slot();
        let wall = wall_epoch();
        let slots = {
            let mut state = self.state()?;
            if !state.pixels_available() {
                return Ok(());
            }
            let used = state.apps.values().map(|app| app.slot).collect::<Vec<_>>();
            let pending = state.pending_launches.clone();
            state
                .slots
                .iter_mut()
                .filter_map(|(&slot, record)| {
                    if used.contains(&slot) {
                        record.last_used = Instant::now();
                        return None;
                    }
                    if record.pending_unplug == Some(PendingUnplug::Close) {
                        return (!pending.contains(&slot)).then_some(slot);
                    }
                    if slot == primary {
                        return None;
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
                    (!reserved && !pending.contains(&slot) && record.last_used.elapsed() >= grace)
                        .then_some(slot)
                })
                .collect::<Vec<_>>()
        };
        for slot in slots {
            let _pending = {
                let mut state = self.state()?;
                if !state.busy_apps.is_empty()
                    || state.pending_launches.contains(&slot)
                    || state.apps.values().any(|app| app.slot == slot)
                {
                    continue;
                }
                self.hold_placement(&mut state, slot)?
            };
            if self.unplug_slot(slot, 0, Some(slot))? {
                self.state()?.slots.remove(&slot);
            }
        }
        Ok(())
    }

    pub(super) fn update_topology(&self) -> BackendResult<()> {
        self.update_topology_at(self.started.elapsed())
    }

    fn update_topology_at(&self, now: Duration) -> BackendResult<()> {
        let _transition = self.slot_transitions.lock().map_err(lock_error)?;
        let before = self.host.console_version();
        let mut health = self.host.health().unwrap_or(DisplayHealth {
            on_console: false,
            real_display_on: false,
            adapter_ready: false,
            conflicting_layout: false,
        });
        let console_version = self.host.console_version();
        let (transition, available) = {
            let mut state = self.state()?;
            let previous = state.console_version.replace(console_version);
            if before != console_version || previous.is_some_and(|seen| seen != console_version) {
                // A brief power transition may have happened between health polls.
                health.real_display_on = false;
            }
            let transition = state.suspension.observe(now, health);
            if transition != DisplayTransition::None {
                advance_epoch(&mut state);
            }
            if transition == DisplayTransition::Resume {
                if state.busy_apps.is_empty() && state.pending_launches.is_empty() {
                    state.topology_busy = true;
                } else {
                    state.suspension.resume_failed();
                }
            }
            (transition, state.suspension.pixels_available())
        };
        if !available {
            return self.hide_and_unplug();
        }

        let result = if transition == DisplayTransition::Resume {
            self.resume()
        } else {
            self.reconcile_slots()
        }
        .and_then(|()| {
            if self.host.console_version() != console_version {
                return Err(suspended());
            }
            Ok(())
        });
        {
            let mut state = self.state()?;
            state.topology_busy = false;
            if result.is_err() {
                state.suspension.resume_failed();
                state.hidden_for_suspend = false;
                advance_epoch(&mut state);
            } else if transition == DisplayTransition::Resume {
                state.hidden_for_suspend = false;
            }
        }
        if let Err(failure) = result {
            self.hide_and_unplug()?;
            return Err(failure);
        }
        Ok(())
    }

    fn hide_and_unplug(&self) -> BackendResult<()> {
        let (hidden, all_present, apps) = {
            let state = self.state()?;
            let apps = state.apps.keys().copied().collect::<Vec<_>>();
            let all_present = state.busy_apps.is_empty() && state.pending_launches.is_empty();
            (state.hidden_for_suspend, all_present, apps)
        };
        if hidden && all_present {
            return self.unplug_after_hiding(std::iter::empty());
        }
        let hides = apps.into_iter().map(|id| {
            let Ok(mut transfer) = self.transfer_app(id) else {
                // A transfer may finish before the next busy check. Retry hiding.
                return Ok(false);
            };
            let app = transfer.app();
            if app.native.live() {
                app.native.hide()?;
            }
            Ok(true)
        });
        self.unplug_after_hiding(std::iter::once(Ok(all_present)).chain(hides))
    }

    fn unplug_after_hiding(
        &self,
        hides: impl Iterator<Item = BackendResult<bool>>,
    ) -> BackendResult<()> {
        // Keep trying other apps even when one cannot confirm its hide.
        let mut complete = Ok(true);
        for hidden in hides {
            complete = complete.and_then(|all| hidden.map(|hidden| all && hidden));
        }
        let complete = complete?;
        let slots = {
            let mut state = self.state()?;
            if !complete || !state.pending_launches.is_empty() || !state.busy_apps.is_empty() {
                state.hidden_for_suspend = false;
                return Ok(());
            }
            state.hidden_for_suspend = true;
            state
                .slots
                .iter()
                .filter_map(|(&slot, record)| {
                    (record.plugged || record.pending_unplug.is_some()).then_some(slot)
                })
                .collect::<Vec<_>>()
        };
        for slot in slots {
            if !self.unplug_slot(slot, 0, None)? {
                self.state()?.hidden_for_suspend = false;
                break;
            }
        }
        Ok(())
    }

    fn resume(&self) -> BackendResult<()> {
        let leases = self.state()?.slots.clone();
        let mut monitors = BTreeMap::new();
        for (slot, record) in leases {
            if record.pending_unplug.is_some() && !self.unplug_slot(slot, 0, None)? {
                return Err(placement_in_progress());
            }
            if record.pending_unplug == Some(PendingUnplug::Close) {
                continue;
            }
            let monitor = if record.plugged {
                self.host.monitor(slot)?
            } else {
                self.host.plug(slot, &record.context)?
            };
            let version = self.host.display_version(slot);
            {
                let mut state = self.state()?;
                if let Some(record) = state.slots.get_mut(&slot) {
                    record.plugged = true;
                    record.bounds = monitor;
                    record.version = version.as_ref().ok().copied();
                }
            }
            version?;
            monitors.insert(slot, monitor);
        }
        self.place_apps(&monitors)?;
        if !self.host.health()?.allows_pixels() {
            return Err(suspended());
        }
        Ok(())
    }

    fn reconcile_slots(&self) -> BackendResult<()> {
        let leases = self.state()?.slots.clone();
        let mut changed = BTreeMap::new();
        let mut monitors = BTreeMap::new();
        for (slot, record) in leases {
            if record.pending_unplug == Some(PendingUnplug::Close) {
                continue;
            }
            let monitor = self.host.monitor(slot)?;
            let version = self.host.display_version(slot)?;
            if !record.plugged || monitor != record.bounds {
                monitors.insert(slot, monitor);
            }
            if monitors.contains_key(&slot) || Some(version) != record.version {
                changed.insert(slot, (monitor, version));
            }
        }
        if changed.is_empty() {
            return Ok(());
        }
        if !monitors.is_empty() {
            {
                let mut state = self.state()?;
                if !state.pending_launches.is_empty() || !state.busy_apps.is_empty() {
                    return Err(placement_in_progress());
                }
                state.topology_busy = true;
                advance_epoch(&mut state);
            }
            self.place_apps(&monitors)?;
        }
        let mut state = self.state()?;
        advance_epoch(&mut state);
        for (slot, (monitor, version)) in changed {
            if let Some(record) = state.slots.get_mut(&slot) {
                record.plugged = true;
                record.bounds = monitor;
                record.version = Some(version);
            }
        }
        Ok(())
    }

    fn place_apps(&self, monitors: &BTreeMap<u32, Monitor>) -> BackendResult<()> {
        let work = {
            let mut state = self.state()?;
            if !state.busy_apps.is_empty() || !state.pending_launches.is_empty() {
                return Err(placement_in_progress());
            }
            let apps = state
                .apps
                .iter()
                .filter_map(|(&id, app)| monitors.get(&app.slot).map(|&monitor| (id, monitor)))
                .collect::<Vec<_>>();
            apps.into_iter()
                .map(|(id, monitor)| {
                    let app = state
                        .apps
                        .remove(&id)
                        .expect("selected app in locked registry");
                    state.busy_apps.insert(id);
                    (
                        AppTransfer {
                            backend: self,
                            id,
                            app: Some(app),
                        },
                        monitor,
                    )
                })
                .collect::<Vec<_>>()
        };
        if !work.is_empty() {
            self.host.window_placement_ready()?;
        }
        for (mut transfer, monitor) in work {
            let app = transfer.app();
            if app.native.live() {
                app.native.resume(monitor)?;
            }
        }
        Ok(())
    }

    fn unplug_slot(
        &self,
        slot: u32,
        own_transfers: usize,
        own_placement: Option<u32>,
    ) -> BackendResult<bool> {
        {
            let mut state = self.state()?;
            if state.busy_apps.len() != own_transfers
                || state
                    .pending_launches
                    .iter()
                    .any(|&slot| Some(slot) != own_placement)
            {
                return Ok(false);
            }
            state.unplugging = true;
            advance_epoch(&mut state);
            if let Some(record) = state.slots.get_mut(&slot) {
                record.plugged = false;
            }
        }
        let result = self.host.unplug(slot);
        let mut state = self.state()?;
        state.unplugging = false;
        if let Some(record) = state.slots.get_mut(&slot) {
            record.version = None;
            if result.is_err() {
                // The driver may have removed the lease before later cleanup
                // failed. Retain the cleanup obligation without publishing it.
                if record.pending_unplug.is_none() {
                    record.pending_unplug = Some(if own_placement.is_some() {
                        PendingUnplug::Close
                    } else {
                        PendingUnplug::Suspend
                    });
                }
            } else if record.pending_unplug == Some(PendingUnplug::Close) {
                state.slots.remove(&slot);
            } else {
                record.pending_unplug = None;
            }
        }
        result.map(|()| true)
    }
}

fn advance_epoch(state: &mut State) {
    state.topology_epoch = state.topology_epoch.wrapping_add(1);
}

fn placement_in_progress() -> BackendError {
    BackendError::new("another app placement is in progress")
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
    use backstage_backend::{
        Audio, Backend, Cancellation, Containment, LaunchCommit, LaunchProfile, LaunchRequest,
        LaunchTier,
    };
    use backstage_launch::Window;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    };

    #[derive(Default)]
    struct Host {
        console: AtomicBool,
        version: AtomicU64,
        lease_version: AtomicU64,
        primary_calls: AtomicU64,
        fail_secondary: AtomicBool,
        block_window_placement: AtomicBool,
        fail_unplug_after_remove: AtomicBool,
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

        fn window_placement_ready(&self) -> BackendResult<()> {
            if self.block_window_placement.load(Ordering::Acquire) {
                return Err(BackendError::new("window placement is unqualified").needs("guard"));
            }
            Ok(())
        }

        fn console_version(&self) -> u64 {
            self.version.load(Ordering::Acquire)
        }

        fn display_version(&self, _: u32) -> BackendResult<(u64, u64)> {
            Ok((
                self.lease_version.load(Ordering::Acquire),
                self.console_version(),
            ))
        }

        fn available_slots(&self) -> BackendResult<Vec<u32>> {
            Ok(vec![1, 8])
        }
        fn primary_slot(&self) -> u32 {
            self.primary_calls.fetch_add(1, Ordering::AcqRel);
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
            if self.fail_unplug_after_remove.swap(false, Ordering::AcqRel) {
                return Err(BackendError::new("simulated cleanup failure after unplug"));
            }
            Ok(())
        }

        fn diagnostics(&self, _include_frames: bool) -> BackendResult<Value> {
            Ok(json!({}))
        }

        fn execute(
            &self,
            _: &CommandRequest,
            _: &crate::windows::display::DisplayScene,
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
        fn mute(
            &self,
            _: crate::windows::display::AudioScope,
        ) -> BackendResult<Box<dyn ManagedAudio>> {
            panic!("this test does not change audio")
        }
    }

    #[test]
    fn empty_output_readiness_cannot_authorize_launch_or_reservation() {
        let home = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::default());
        host.console.store(true, Ordering::Release);
        host.block_window_placement.store(true, Ordering::Release);
        let backend = DisplayBackend::new(home.path().into(), host.clone(), None).unwrap();
        let request = LaunchRequest {
            target: "fixture.exe".into(),
            ..Default::default()
        };
        let profile = LaunchProfile {
            tier: LaunchTier::BestEffort,
            containment: Containment::BestEffort,
            audio: Audio::Unsupported,
            audio_measurement: false,
            requires_real_input: false,
        };
        let (commit, _publish) = LaunchCommit::pending();

        assert!(host.health().unwrap().allows_pixels());
        let failure = backend
            .launch(&request, &profile, &|| false, commit)
            .unwrap_err();
        assert_eq!(failure.error, "window placement is unqualified");
        assert!(backend.state().unwrap().slots.is_empty());
        assert!(host.slots.lock().unwrap().is_empty());
        assert_eq!(host.primary_calls.load(Ordering::Acquire), 0);
    }

    #[test]
    fn close_cleanup_failure_does_not_republish_or_replug_the_removed_lease() {
        let home = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::default());
        host.console.store(true, Ordering::Release);
        let backend = DisplayBackend::new(home.path().into(), host.clone(), None).unwrap();
        let mut context = OperationContext {
            session: "agent".into(),
            ..Default::default()
        };
        context
            .settings
            .insert("BACKSTAGE_EXTRA_DISPLAYS".into(), "8".into());
        let owner = AppOwner::Agent(context.session.clone());
        backend
            .reserve(Some(DisplayRequest::New), &context, &owner)
            .unwrap();
        let argv = vec!["close-display".into(), "8".into()];
        let args = Args::parse(&argv).unwrap();
        let request = CommandRequest {
            context,
            command: "close-display".into(),
            argv,
            targets: Vec::new(),
            display: Some(8),
        };

        host.fail_unplug_after_remove.store(true, Ordering::Release);
        let failure = backend.close_display(&request, &args).unwrap_err();
        assert_eq!(failure.error, "simulated cleanup failure after unplug");
        assert!(host.monitor(8).is_err());
        {
            let state = backend.state().unwrap();
            let slot = &state.slots[&8];
            assert!(!slot.plugged);
            assert!(slot.version.is_none());
            assert!(slot.pending_unplug == Some(PendingUnplug::Close));
        }
        assert!(
            backend
                .reserve(Some(DisplayRequest::Existing(8)), &request.context, &owner)
                .is_err()
        );
        assert!(host.monitor(8).is_err());
        backend.reconcile_slots().unwrap();
        backend.reap_slots().unwrap();
        assert!(!backend.state().unwrap().slots.contains_key(&8));
        assert!(host.monitor(8).is_err());
    }

    #[test]
    fn idle_reaping_skips_driver_discovery_for_empty_and_suspended_state() {
        let home = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::default());
        host.console.store(true, Ordering::Release);
        let backend = DisplayBackend::new(home.path().into(), host.clone(), None).unwrap();
        for _ in 0..5 {
            backend.reap_slots().unwrap();
        }
        assert_eq!(host.primary_calls.load(Ordering::Acquire), 0);

        let context = OperationContext {
            session: "agent".into(),
            ..Default::default()
        };
        let owner = AppOwner::Agent(context.session.clone());
        backend.reserve(None, &context, &owner).unwrap();
        backend.state().unwrap().suspension.resume_failed();
        let after_reserve = host.primary_calls.load(Ordering::Acquire);
        for _ in 0..5 {
            backend.reap_slots().unwrap();
        }
        assert_eq!(host.primary_calls.load(Ordering::Acquire), after_reserve);
    }

    #[test]
    fn failed_hide_attempts_both_apps_and_keeps_slots_until_retry_succeeds() {
        let home = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::default());
        host.console.store(true, Ordering::Release);
        let backend = DisplayBackend::new(home.path().into(), host.clone(), None).unwrap();
        let mut context = OperationContext {
            session: "agent".into(),
            ..Default::default()
        };
        context
            .settings
            .insert("BACKSTAGE_EXTRA_DISPLAYS".into(), "8".into());
        let owner = AppOwner::Agent(context.session.clone());
        backend.reserve(None, &context, &owner).unwrap();
        backend
            .reserve(Some(DisplayRequest::New), &context, &owner)
            .unwrap();

        let mut visible = [true; 2];
        let first_attempt = visible.iter_mut().enumerate().map(|(app, visible)| {
            if app == 0 {
                return Err(BackendError::new("simulated hide failure"));
            }
            *visible = false;
            Ok(true)
        });
        assert!(backend.unplug_after_hiding(first_attempt).is_err());
        assert_eq!(visible, [true, false]);
        {
            let state = backend.state().unwrap();
            assert!(!state.hidden_for_suspend);
            assert_eq!(host.slots.lock().unwrap().len(), 2);
            assert!(state.slots.values().all(|slot| slot.plugged));
        }

        let retry = visible.iter_mut().map(|visible| {
            *visible = false;
            Ok(true)
        });
        backend.unplug_after_hiding(retry).unwrap();
        assert_eq!(visible, [false, false]);
        let state = backend.state().unwrap();
        assert!(state.hidden_for_suspend);
        assert!(host.slots.lock().unwrap().is_empty());
        assert_eq!(state.slots.len(), 2);
        assert!(state.slots.values().all(|slot| !slot.plugged));
    }

    #[test]
    fn suspension_waits_for_pending_placement_before_unplugging() {
        let home = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::default());
        host.console.store(true, Ordering::Release);
        let backend = DisplayBackend::new(home.path().into(), host.clone(), None).unwrap();
        let context = OperationContext {
            session: "agent".into(),
            ..Default::default()
        };
        let owner = AppOwner::Agent(context.session.clone());
        let (pending, _) = backend.reserve(None, &context, &owner).unwrap();

        host.console.store(false, Ordering::Release);
        backend.update_topology_at(Duration::from_secs(1)).unwrap();
        assert!(!backend.state().unwrap().pixels_available());
        assert_eq!(host.slots.lock().unwrap().len(), 1);

        drop(pending);
        backend.update_topology_at(Duration::from_secs(2)).unwrap();
        assert!(host.slots.lock().unwrap().is_empty());
    }

    #[test]
    fn a_lease_generation_change_invalidates_the_same_bounds() {
        let home = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::default());
        host.console.store(true, Ordering::Release);
        let backend = DisplayBackend::new(home.path().into(), host.clone(), None).unwrap();
        let context = OperationContext {
            session: "agent".into(),
            ..Default::default()
        };
        let owner = AppOwner::Agent(context.session.clone());
        let (pending, monitor) = backend.reserve(None, &context, &owner).unwrap();
        drop(pending);
        let epoch = backend.state().unwrap().topology_epoch;

        host.lease_version.store(1, Ordering::Release);
        assert!(backend.reserve(None, &context, &owner).is_err());
        backend.update_topology_at(Duration::from_secs(1)).unwrap();

        let state = backend.state().unwrap();
        assert!(state.pixels_available());
        assert!(state.topology_epoch > epoch);
        assert_eq!(state.slots.get(&1).unwrap().bounds, monitor);
        assert_eq!(state.slots.get(&1).unwrap().version, Some((1, 0)));
    }

    #[test]
    fn a_short_console_power_change_still_forces_suspension() {
        let home = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::default());
        host.console.store(true, Ordering::Release);
        let backend = DisplayBackend::new(home.path().into(), host.clone(), None).unwrap();
        let context = OperationContext {
            session: "agent".into(),
            ..Default::default()
        };
        let owner = AppOwner::Agent(context.session.clone());
        backend.reserve(None, &context, &owner).unwrap();

        host.version.store(2, Ordering::Release);
        backend.update_topology_at(Duration::from_secs(1)).unwrap();
        assert!(!backend.state().unwrap().pixels_available());
        assert!(host.slots.lock().unwrap().is_empty());

        backend.update_topology_at(Duration::from_secs(2)).unwrap();
        backend.update_topology_at(Duration::from_secs(5)).unwrap();
        assert!(backend.state().unwrap().pixels_available());
        assert_eq!(host.slots.lock().unwrap().len(), 1);
    }

    #[test]
    fn failed_resume_unplugs_partial_leases_and_retries_after_console_recovery() {
        let home = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::default());
        host.console.store(true, Ordering::Release);
        let backend = DisplayBackend::new(home.path().into(), host.clone(), None).unwrap();
        let mut context = OperationContext {
            session: "agent".into(),
            ..Default::default()
        };
        context
            .settings
            .insert("BACKSTAGE_EXTRA_DISPLAYS".into(), "8".into());
        let owner = AppOwner::Agent(context.session.clone());
        assert_eq!(backend.reserve(None, &context, &owner).unwrap().0.slot, 1);
        assert_eq!(
            backend
                .reserve(Some(DisplayRequest::New), &context, &owner)
                .unwrap()
                .0
                .slot,
            8
        );
        assert_eq!(host.slots.lock().unwrap().len(), 2);
        host.console.store(false, Ordering::Release);
        backend.update_topology_at(Duration::from_secs(1)).unwrap();
        assert!(!backend.state().unwrap().pixels_available());
        assert!(host.slots.lock().unwrap().is_empty());
        host.console.store(true, Ordering::Release);
        host.fail_secondary.store(true, Ordering::Release);
        backend.update_topology_at(Duration::from_secs(2)).unwrap();
        assert!(backend.update_topology_at(Duration::from_secs(5)).is_err());
        assert!(!backend.state().unwrap().pixels_available());
        assert!(host.slots.lock().unwrap().is_empty());
        host.fail_secondary.store(false, Ordering::Release);
        backend.update_topology_at(Duration::from_secs(6)).unwrap();
        backend.update_topology_at(Duration::from_secs(9)).unwrap();
        assert!(backend.state().unwrap().pixels_available());
        assert_eq!(host.slots.lock().unwrap().len(), 2);
    }
}
