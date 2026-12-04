//! Revalidate the daemon's display scope around native provider calls.

use std::{
    sync::{
        Arc, Mutex, MutexGuard, TryLockError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use backstage_backend::{
    AppTarget, BackendError, BackendResult, CommandRequest, DisplayBounds, LaunchCommit,
    OperationAuthority, ProcessAuthority, WindowIdentity,
};
use backstage_core::{args::Args, registry::AppOwner, session::ProcessIdentity};
use backstage_launch::{AppOwnership, Monitor, Window, order_windows};

use super::{DisplayApp, DisplayHost, State, launch_error, suspended};
use crate::{error, lock_error};

pub(super) struct DisplayOperation {
    state: Weak<Mutex<State>>,
    host: Arc<dyn DisplayHost>,
    session: String,
    targets: Vec<TargetSnapshot>,
    slot: u32,
    topology_epoch: u64,
    console_version: u64,
    display_version: Option<(u64, u64)>,
    bounds: Monitor,
    requires_display: bool,
    full_capture: bool,
    revoked: AtomicBool,
}

struct TargetSnapshot {
    target: AppTarget,
    registered: Instant,
}

pub(super) struct DeferredReveal {
    state: Weak<Mutex<State>>,
    host: Arc<dyn DisplayHost>,
    target: ProcessIdentity,
    owner: AppOwner,
    registered: Instant,
    placement: RevealPlacement,
    commit: LaunchCommit,
}

pub(super) struct RevealPlacement {
    pub(super) slot: u32,
    pub(super) bounds: Monitor,
    pub(super) version: (u64, u64),
    pub(super) console: u64,
}

impl DeferredReveal {
    pub(super) fn new(
        state: &Arc<Mutex<State>>,
        host: Arc<dyn DisplayHost>,
        target: ProcessIdentity,
        owner: AppOwner,
        registered: Instant,
        placement: RevealPlacement,
        commit: LaunchCommit,
    ) -> Self {
        Self {
            state: Arc::downgrade(state),
            host,
            target,
            owner,
            registered,
            placement,
            commit,
        }
    }

    pub(super) fn allows(&self, monitor: Monitor) -> bool {
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        self.allows_with_epoch(monitor, || self.current_epoch(&state))
    }

    fn allows_with_epoch(&self, monitor: Monitor, current_epoch: impl Fn() -> Option<u64>) -> bool {
        let placement = &self.placement;
        if !self.commit.is_published()
            || monitor != placement.bounds
            || self.host.console_version() != placement.console
        {
            return false;
        }
        let Some(epoch) = current_epoch() else {
            return false;
        };
        // Host operations run outside the display state mutex. Check the same
        // registration and lease again after consulting the console and driver.
        self.host
            .window_placement_ready()
            .and_then(|()| self.host.health())
            .is_ok_and(|health| health.allows_pixels())
            && self
                .host
                .monitor(placement.slot)
                .is_ok_and(|bounds| bounds == monitor)
            && self
                .host
                .display_version(placement.slot)
                .is_ok_and(|version| version == placement.version)
            && self.host.console_version() == placement.console
            && current_epoch() == Some(epoch)
    }

    fn current_epoch(&self, state: &Mutex<State>) -> Option<u64> {
        let current = current_state(state).ok()?;
        let placement = &self.placement;
        let app = current.apps.get(&self.target)?;
        let display = current.slots.get(&placement.slot)?;
        (current.pixels_available()
            && current
                .console_version
                .is_none_or(|version| version == placement.console)
            && app.slot == placement.slot
            && app.owner == self.owner
            && app.registered == self.registered
            && display.plugged
            && display.bounds == placement.bounds
            && display.version == Some(placement.version))
        .then_some(current.topology_epoch)
    }
}

impl DisplayOperation {
    pub(super) fn new(
        state: &Arc<Mutex<State>>,
        host: Arc<dyn DisplayHost>,
        request: &CommandRequest,
        requires_display: bool,
    ) -> BackendResult<Self> {
        let first = request.targets.first().ok_or_else(stale_scope)?;
        let session = request.context.session.clone();
        let full_capture = request.command == "screenshot"
            && Args::parse(&request.argv).map_err(error)?.has("full");
        let console_version = host.console_version();
        let scope = {
            let current = current_state(state)?;
            let slot = current
                .apps
                .get(&identity(first))
                .ok_or_else(stale_scope)?
                .slot;
            if request.display.is_some_and(|requested| requested != slot) {
                return Err(stale_scope());
            }
            let bounds = slot_bounds(&current, slot, requires_display)?;
            let targets = request
                .targets
                .iter()
                .map(|target| {
                    let app = scoped_app(&current, target, &session, slot, full_capture)?;
                    Ok(TargetSnapshot {
                        target: target.clone(),
                        registered: app.registered,
                    })
                })
                .collect::<BackendResult<Vec<_>>>()?;
            let display = current.slots.get(&slot).ok_or_else(stale_scope)?;
            let display_version = if current.pixels_available() && display.plugged {
                Some(display.version.ok_or_else(stale_scope)?)
            } else {
                None
            };
            Self {
                state: Arc::downgrade(state),
                host,
                session,
                targets,
                slot,
                topology_epoch: current.topology_epoch,
                console_version,
                display_version,
                bounds,
                requires_display,
                full_capture,
                revoked: AtomicBool::new(false),
            }
        };
        scope.check_snapshot()?;
        Ok(scope)
    }

    pub(super) fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
    }

    pub(super) fn bounds(&self) -> DisplayBounds {
        DisplayBounds {
            left: self.bounds.left,
            top: self.bounds.top,
            right: self.bounds.right,
            bottom: self.bounds.bottom,
        }
    }

    pub(super) fn refresh_windows(&self) -> BackendResult<Vec<Window>> {
        self.with_ownership(self.requires_display, |apps| {
            let mut windows = Vec::new();
            for app in apps {
                for window in app.windows().map_err(launch_error)? {
                    if self.display_version.is_some() {
                        let identity = backstage_launch::ProcessIdentity {
                            pid: window.pid,
                            created_at: window.birth,
                        };
                        let current = app
                            .positioned_window(window.hwnd, identity)
                            .map_err(launch_error)?;
                        windows.extend(
                            current.filter(|current| contained(current.bounds, self.bounds)),
                        );
                    } else {
                        windows.push(window);
                    }
                }
            }
            order_windows(&mut windows).map_err(launch_error)?;
            Ok(windows)
        })
    }

    fn check_state<T>(
        &self,
        requires_display: bool,
        app_value: impl Fn(&DisplayApp) -> T,
    ) -> BackendResult<Vec<T>> {
        if self.revoked.load(Ordering::Acquire) {
            return Err(stale_scope());
        }
        let state = self.state.upgrade().ok_or_else(stale_scope)?;
        let current = current_state(&state)?;
        if current.topology_epoch != self.topology_epoch
            || slot_bounds(&current, self.slot, requires_display)? != self.bounds
        {
            return Err(stale_scope());
        }
        let apps = self
            .targets
            .iter()
            .map(|entry| {
                let app = scoped_app(
                    &current,
                    &entry.target,
                    &self.session,
                    self.slot,
                    self.full_capture,
                )?;
                if app.registered != entry.registered {
                    return Err(stale_scope());
                }
                Ok(app_value(app))
            })
            .collect::<BackendResult<Vec<_>>>()?;
        if self.revoked.load(Ordering::Acquire) {
            return Err(stale_scope());
        }
        Ok(apps)
    }

    fn check_host(&self) -> BackendResult<()> {
        if !self.host.health()?.allows_pixels() {
            return Err(suspended());
        }
        let version = self.display_version.ok_or_else(suspended)?;
        if self.host.monitor(self.slot)? != self.bounds
            || self.host.display_version(self.slot)? != version
        {
            return Err(stale_scope());
        }
        Ok(())
    }

    fn with_ownership<T>(
        &self,
        requires_display: bool,
        inspect: impl FnOnce(&[AppOwnership]) -> BackendResult<T>,
    ) -> BackendResult<T> {
        // These handles do not keep an app managed. Do the native queries with the
        // daemon mutex released and check the registry again before returning.
        let requires_display = requires_display || self.display_version.is_some();
        if self.host.console_version() != self.console_version {
            return Err(stale_scope());
        }
        let apps = self.check_state(requires_display, |app| app.native.ownership())?;
        if requires_display {
            self.check_host()?;
        }
        for app in &apps {
            if app.members().map_err(launch_error)?.is_empty() {
                return Err(stale_scope());
            }
        }
        let result = inspect(&apps)?;
        if requires_display {
            self.check_host()?;
        }
        if self.host.console_version() != self.console_version {
            return Err(stale_scope());
        }
        self.check_state(requires_display, |_| ())?;
        Ok(result)
    }
}

impl ProcessAuthority for DisplayOperation {
    fn check_process(&self, process: ProcessIdentity) -> BackendResult<()> {
        self.with_ownership(self.requires_display, |apps| {
            let process = native_identity(process);
            for app in apps {
                if app.owns_process(process).map_err(launch_error)? {
                    return Ok(());
                }
            }
            Err(BackendError::new(
                "process is outside the managed operation scope",
            ))
        })
    }
}

impl OperationAuthority for DisplayOperation {
    fn check_window(&self, window: WindowIdentity) -> BackendResult<()> {
        let hwnd = usize::try_from(window.hwnd)
            .map_err(|_| BackendError::new("invalid window identity"))?;
        self.with_ownership(self.requires_display, |apps| {
            let process = native_identity(window.process);
            for app in apps {
                let authorized = if self.display_version.is_some() {
                    app.positioned_window(hwnd, process)
                        .map_err(launch_error)?
                        .is_some_and(|current| contained(current.bounds, self.bounds))
                } else {
                    app.owns_window(hwnd, process).map_err(launch_error)?
                };
                if authorized {
                    return Ok(());
                }
            }
            Err(BackendError::new(
                "window is outside the managed operation scope",
            ))
        })
    }

    fn check_display(&self) -> BackendResult<DisplayBounds> {
        self.with_ownership(true, |_| Ok(self.bounds()))
    }

    fn check_snapshot(&self) -> BackendResult<()> {
        self.with_ownership(self.requires_display, |_| Ok(()))
    }
}

fn scoped_app<'a>(
    state: &'a State,
    target: &AppTarget,
    session: &str,
    slot: u32,
    full_capture: bool,
) -> BackendResult<&'a DisplayApp> {
    state
        .apps
        .get(&identity(target))
        .filter(|app| {
            app.slot == slot
                && target.display == Some(slot)
                && owner_matches(&app.owner, session, target.user_owned, full_capture)
        })
        .ok_or_else(stale_scope)
}

fn owner_matches(owner: &AppOwner, session: &str, user_owned: bool, full_capture: bool) -> bool {
    match owner {
        AppOwner::Agent(owner_session) => !user_owned && owner_session == session,
        AppOwner::User => user_owned && !full_capture,
        AppOwner::Legacy => false,
    }
}

fn slot_bounds(state: &State, slot: u32, requires_display: bool) -> BackendResult<Monitor> {
    if state.topology_busy || state.unplugging || (requires_display && !state.pixels_available()) {
        return Err(suspended());
    }
    let display = state.slots.get(&slot).ok_or_else(stale_scope)?;
    if requires_display && !display.plugged {
        return Err(suspended());
    }
    if !state.pixels_available() && display.plugged && !state.hidden_for_suspend {
        return Err(suspended());
    }
    Ok(display.bounds)
}

pub(super) fn contained(window: Monitor, lease: Monitor) -> bool {
    window.left < window.right
        && window.top < window.bottom
        && window.left >= lease.left
        && window.top >= lease.top
        && window.right <= lease.right
        && window.bottom <= lease.bottom
}

fn current_state(state: &Mutex<State>) -> BackendResult<MutexGuard<'_, State>> {
    state.try_lock().map_err(|error| match error {
        TryLockError::Poisoned(error) => lock_error(error),
        TryLockError::WouldBlock => BackendError::new("display state is changing"),
    })
}

fn stale_scope() -> BackendError {
    BackendError::new("managed display scope changed")
}

fn identity(target: &AppTarget) -> ProcessIdentity {
    ProcessIdentity {
        pid: target.pid,
        birth: target.birth,
    }
}

fn native_identity(process: ProcessIdentity) -> backstage_launch::ProcessIdentity {
    backstage_launch::ProcessIdentity {
        pid: process.pid,
        created_at: process.birth,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::display::{AudioScope, DisplayBackend, DisplayScene, ManagedAudio};
    use backstage_backend::{Cancellation, OperationContext};
    use backstage_core::placement::DisplayHealth;
    use serde_json::Value;
    use std::sync::atomic::AtomicU64;

    const BOUNDS: Monitor = Monitor {
        left: -1920,
        top: 0,
        right: 0,
        bottom: 1080,
    };

    struct Host {
        bounds: Mutex<Monitor>,
        console: AtomicBool,
        generation: AtomicU64,
    }

    impl Default for Host {
        fn default() -> Self {
            Self {
                bounds: Mutex::new(BOUNDS),
                console: AtomicBool::new(true),
                generation: AtomicU64::new(0),
            }
        }
    }

    impl DisplayHost for Host {
        fn window_placement_ready(&self) -> BackendResult<()> {
            Ok(())
        }

        fn health(&self) -> BackendResult<DisplayHealth> {
            Ok(DisplayHealth {
                on_console: self.console.load(Ordering::Relaxed),
                real_display_on: true,
                adapter_ready: true,
                conflicting_layout: false,
            })
        }

        fn console_version(&self) -> u64 {
            self.generation.load(Ordering::Acquire)
        }

        fn available_slots(&self) -> BackendResult<Vec<u32>> {
            Ok(vec![1])
        }

        fn primary_slot(&self) -> u32 {
            1
        }

        fn monitor(&self, _: u32) -> BackendResult<Monitor> {
            Ok(*self.bounds.lock().unwrap())
        }

        fn user_monitor(&self) -> BackendResult<Monitor> {
            unreachable!()
        }

        fn physical_monitor_of(&self, _: &Window) -> BackendResult<Option<Monitor>> {
            unreachable!()
        }

        fn plug(&self, slot: u32, _: &OperationContext) -> BackendResult<Monitor> {
            self.monitor(slot)
        }

        fn unplug(&self, _: u32) -> BackendResult<()> {
            unreachable!()
        }

        fn diagnostics(&self, _include_frames: bool) -> BackendResult<Value> {
            unreachable!()
        }

        fn execute(
            &self,
            _: &CommandRequest,
            _: &DisplayScene,
            _: &dyn Cancellation,
        ) -> BackendResult<Value> {
            unreachable!()
        }

        fn audio_available(&self) -> bool {
            false
        }

        fn audio_measurement_available(&self) -> bool {
            false
        }

        fn mute(&self, _: AudioScope) -> BackendResult<Box<dyn ManagedAudio>> {
            unreachable!()
        }
    }

    fn test_scope(
        host: Arc<Host>,
        requires_display: bool,
    ) -> (tempfile::TempDir, DisplayBackend, DisplayOperation) {
        let home = tempfile::tempdir().unwrap();
        let backend = DisplayBackend::new(home.path().into(), host.clone(), None).unwrap();
        let context = OperationContext {
            session: "agent-a".into(),
            ..Default::default()
        };
        let owner = AppOwner::Agent(context.session.clone());
        let (pending, bounds) = backend.reserve(None, &context, &owner).unwrap();
        let slot = pending.slot;
        drop(pending);
        let state = backend.state().unwrap();
        // The fixture exercises the slot and lifecycle checks without launching an app.
        let scope = DisplayOperation {
            state: Arc::downgrade(&backend.state),
            host,
            session: context.session,
            targets: Vec::new(),
            slot,
            topology_epoch: state.topology_epoch,
            console_version: 0,
            display_version: requires_display.then_some((0, 0)),
            bounds,
            requires_display,
            full_capture: false,
            revoked: AtomicBool::new(false),
        };
        drop(state);
        (home, backend, scope)
    }

    #[test]
    fn delayed_reveal_rechecks_publication_guard_and_exact_console_generation() {
        let host = Arc::new(Host::default());
        let state = Arc::new(Mutex::new(State::default()));
        let (commit, publish) = LaunchCommit::pending();
        let permission = DeferredReveal::new(
            &state,
            host.clone(),
            ProcessIdentity { pid: 1, birth: 2 },
            AppOwner::Agent("agent-a".into()),
            Instant::now(),
            RevealPlacement {
                slot: 1,
                bounds: BOUNDS,
                version: (0, 0),
                console: 0,
            },
            commit,
        );
        let unchanged = || Some(3);
        assert!(!permission.allows_with_epoch(BOUNDS, unchanged));
        publish();
        assert!(permission.allows_with_epoch(BOUNDS, unchanged));
        assert!(!permission.allows(BOUNDS)); // No exact app registration yet.
        assert!(!permission.allows_with_epoch(BOUNDS, || {
            host.console.store(false, Ordering::Release);
            unchanged()
        }));
        host.console.store(true, Ordering::Release);
        let epoch_calls = AtomicU64::new(3);
        assert!(!permission.allows_with_epoch(BOUNDS, || {
            Some(epoch_calls.fetch_add(1, Ordering::AcqRel))
        }));
        host.generation.fetch_add(1, Ordering::Release);
        assert!(!permission.allows_with_epoch(BOUNDS, unchanged));
    }

    #[test]
    fn foreign_session_cannot_use_or_claim_an_agent_app() {
        let owner = AppOwner::Agent("agent-a".into());
        assert!(owner_matches(&owner, "agent-a", false, true));
        assert!(!owner_matches(&owner, "agent-b", false, false));
        assert!(!owner_matches(&owner, "agent-a", true, false));
    }

    #[test]
    fn explicitly_selected_user_app_is_excluded_from_session_capture() {
        assert!(owner_matches(&AppOwner::User, "agent-a", true, false));
        assert!(!owner_matches(&AppOwner::User, "agent-a", false, false));
        assert!(!owner_matches(&AppOwner::User, "agent-a", true, true));
    }

    #[test]
    fn contended_state_returns_an_error_without_waiting() {
        let state = Mutex::new(State::default());
        let _held = state.lock().unwrap();
        assert_eq!(
            current_state(&state).err().unwrap().error,
            "display state is changing"
        );
    }

    #[test]
    fn pixel_scope_rejects_monitor_change_before_daemon_reconciliation() {
        let host = Arc::new(Host::default());
        let (_home, _backend, scope) = test_scope(host.clone(), true);
        assert_eq!(scope.check_display().unwrap(), scope.bounds());
        host.bounds.lock().unwrap().left += 1;
        assert!(scope.check_snapshot().is_err());
    }

    #[test]
    fn moving_the_same_window_to_a_real_output_invalidates_containment() {
        let hwnd = 100;
        let pid = 200;
        let birth = 300;
        let before = Window {
            hwnd,
            pid,
            birth,
            title: String::new(),
            bounds: Monitor {
                left: -300,
                top: 10,
                right: -100,
                bottom: 300,
            },
            minimized: false,
            visible: true,
        };
        let after = Window {
            bounds: Monitor {
                left: -1,
                top: 10,
                right: 199,
                bottom: 300,
            },
            ..before.clone()
        };
        assert_eq!(
            (before.hwnd, before.pid, before.birth),
            (after.hwnd, after.pid, after.birth)
        );
        assert!(contained(before.bounds, BOUNDS));
        assert!(!contained(after.bounds, BOUNDS));
    }

    #[test]
    #[ignore = "requires a private signed-in Windows desktop"]
    fn live_window_move_revokes_scope_with_same_identity_and_lease() {
        use super::super::{NativeApp, effects::UserWindow};
        use std::ptr::null_mut;
        use windows_sys::{
            Win32::{
                Foundation::HWND,
                UI::WindowsAndMessaging::{
                    CreateWindowExW, DestroyWindow, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
                    SetWindowPos, WS_CAPTION, WS_EX_NOACTIVATE, WS_POPUP, WS_VISIBLE,
                },
            },
            core::w,
        };

        struct FixtureWindow(HWND);
        impl Drop for FixtureWindow {
            fn drop(&mut self) {
                unsafe { DestroyWindow(self.0) };
            }
        }

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("Backstage placement scope test"),
                WS_CAPTION | WS_POPUP | WS_VISIBLE,
                16,
                16,
                240,
                80,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        assert!(!hwnd.is_null());
        let _window = FixtureWindow(hwnd);
        let host = Arc::new(Host::default());
        let (_home, backend, mut scope) = test_scope(host, true);
        let adopted = backstage_launch::AdoptedWindow::prepare(hwnd as usize).unwrap();
        let native_identity = adopted.identity();
        let id = ProcessIdentity {
            pid: native_identity.pid,
            birth: native_identity.created_at,
        };
        let native = UserWindow::for_scope_test(adopted);
        let target = AppTarget {
            pid: id.pid,
            birth: id.birth,
            name: "placement scope test".into(),
            app_id: None,
            executable: std::env::current_exe().unwrap(),
            display: Some(scope.slot),
            user_owned: true,
        };
        let registered = Instant::now();
        backend.state().unwrap().apps.insert(
            id,
            DisplayApp {
                owner: AppOwner::User,
                slot: scope.slot,
                registered,
                native: NativeApp::User(native),
                audio: None,
            },
        );
        scope.targets.push(TargetSnapshot { target, registered });
        let window = WindowIdentity {
            hwnd: hwnd as usize as u64,
            process: id,
        };
        let move_to = |x| {
            let moved = unsafe {
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    x,
                    16,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                )
            };
            assert_ne!(moved, 0);
        };
        move_to(-400);
        scope.check_window(window).unwrap();
        move_to(16);
        assert!(scope.check_snapshot().is_ok());
        assert!(scope.check_window(window).is_err());
    }

    #[test]
    fn uia_scope_uses_prior_bounds_while_display_is_suspended() {
        let host = Arc::new(Host::default());
        let (_home, backend, scope) = test_scope(host, false);
        {
            let mut state = backend.state().unwrap();
            state.suspension.resume_failed();
            state.slots.get_mut(&scope.slot).unwrap().plugged = false;
        }
        assert_eq!(scope.bounds().left, BOUNDS.left);
        assert!(scope.check_snapshot().is_ok());
        assert!(scope.check_display().is_err());
    }

    #[test]
    fn scope_rechecks_topology_after_native_work() {
        let host = Arc::new(Host::default());
        let (_home, backend, scope) = test_scope(host, true);
        assert!(
            scope
                .with_ownership(true, |_| {
                    backend.state().unwrap().topology_epoch += 1;
                    Ok(())
                })
                .is_err()
        );
    }

    #[test]
    fn revoked_scope_rejects_already_queued_provider_calls() {
        let host = Arc::new(Host::default());
        let (_home, _backend, scope) = test_scope(host, true);
        assert!(
            scope
                .with_ownership(true, |_| {
                    scope.revoke();
                    Ok(())
                })
                .is_err()
        );
        assert!(
            scope
                .with_ownership(true, |_| -> BackendResult<()> {
                    panic!("revoked scope reached native work")
                })
                .is_err()
        );
    }
}
