//! Display backend ownership, job lifetime, placement and handover.

mod audio;
mod authority;
mod effects;
mod slots;

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

use backstage_backend::{
    Adoption, AppTarget, Audio, Availability, Backend, BackendError, BackendMode, BackendResult,
    Cancellation, CommandRequest, Containment, DisplayBounds, LaunchCommit, LaunchOutcome,
    LaunchProfile, LaunchRequest, LaunchTier, OperationAuthority, OperationContext,
    tray::TrayWindow,
};
use backstage_core::{
    args::Args,
    placement::{DisplayHealth, Suspension},
    registry::AppOwner,
    session::ProcessIdentity,
};
use backstage_launch::{
    AppOwnership, Eligibility, Hook, LaunchError, LaunchOptions, ManagedProcess, Monitor,
    ReleaseEffects, Target, Window, classify, launch_display_with_startup, resolve,
};
use serde_json::{Value, json};

pub use self::audio::AudioScope;
use self::audio::{AudioAttachment, AudioUpdater, StartingAudio};
use self::authority::{DeferredReveal, DisplayOperation, RevealPlacement};
use crate::{error, lock_error};

pub struct DisplayScene {
    pub bounds: DisplayBounds,
    pub windows: Vec<Window>,
    pub authority: Arc<dyn OperationAuthority>,
    pub refresh: Arc<dyn Fn() -> BackendResult<Vec<Window>> + Send + Sync>,
}

/// Services implemented by the display driver client and the desktop workers.
/// Monitor bounds must come from a currently owned driver lease. Availability
/// must include the console, topology and cursor/focus guard checks.
pub trait DisplayHost: Send + Sync {
    fn health(&self) -> BackendResult<DisplayHealth>;
    /// Guard qualification for any effect that puts managed windows on the output.
    fn window_placement_ready(&self) -> BackendResult<()>;
    fn available_slots(&self) -> BackendResult<Vec<u32>>;
    fn primary_slot(&self) -> u32;
    fn monitor(&self, slot: u32) -> BackendResult<Monitor>;
    /// Exact lease and desktop-observation generations, independently revocable.
    fn display_version(&self, _slot: u32) -> BackendResult<(u64, u64)> {
        Ok((0, self.console_version()))
    }
    fn console_version(&self) -> u64 {
        0
    }
    fn user_monitor(&self) -> BackendResult<Monitor>;
    /// Resolves only a verified physical output. Return None for windows on
    /// a Backstage monitor (including one leased by a different daemon).
    fn physical_monitor_of(&self, window: &Window) -> BackendResult<Option<Monitor>>;
    fn plug(&self, slot: u32, context: &OperationContext) -> BackendResult<Monitor>;
    fn unplug(&self, slot: u32) -> BackendResult<()>;
    fn diagnostics(&self, include_frames: bool) -> BackendResult<Value>;
    fn execute(
        &self,
        request: &CommandRequest,
        scene: &DisplayScene,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value>;
    fn recover_strays(
        &self,
        _request: &CommandRequest,
        _cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        Err(BackendError::new("stray window recovery is unavailable").needs("guard"))
    }
    fn audio_available(&self) -> bool;
    fn audio_measurement_available(&self) -> bool;
    fn mute(&self, scope: AudioScope) -> BackendResult<Box<dyn ManagedAudio>>;
}

pub trait ManagedAudio: ReleaseEffects + Send {
    fn arm(&mut self, owner: ProcessIdentity) -> BackendResult<()>;
    fn update(&mut self, members: &[ProcessIdentity]) -> BackendResult<()>;
}

pub struct DisplayBackend {
    host: Arc<dyn DisplayHost>,
    hook: Option<Arc<dyn Hook>>,
    home: PathBuf,
    started: Instant,
    state: Arc<Mutex<State>>,
    slot_transitions: Mutex<()>,
}

#[derive(Default)]
struct State {
    apps: BTreeMap<ProcessIdentity, DisplayApp>,
    slots: BTreeMap<u32, slots::OwnedDisplay>,
    pending_launches: BTreeSet<u32>,
    starting_audio: BTreeMap<ProcessIdentity, AudioUpdater>,
    busy_apps: BTreeSet<ProcessIdentity>,
    suspension: Suspension,
    topology_busy: bool,
    unplugging: bool,
    console_version: Option<u64>,
    hidden_for_suspend: bool,
    topology_epoch: u64,
    auto_send: effects::AutoSendState,
}

impl State {
    fn audio_updaters(&self) -> Vec<AudioUpdater> {
        self.starting_audio
            .values()
            .cloned()
            .chain(
                self.apps
                    .values()
                    .filter_map(|app| app.audio.as_ref().map(AudioAttachment::updater)),
            )
            .collect()
    }

    fn pixels_available(&self) -> bool {
        !self.topology_busy && !self.unplugging && self.suspension.pixels_available()
    }
}

struct DisplayApp {
    owner: AppOwner,
    slot: u32,
    registered: Instant,
    native: NativeApp,
    audio: Option<AudioAttachment>,
}

enum NativeApp {
    Job(ManagedProcess),
    User(effects::UserWindow),
}

struct AppTransfer<'a> {
    backend: &'a DisplayBackend,
    id: ProcessIdentity,
    app: Option<DisplayApp>,
}

impl AppTransfer<'_> {
    fn app(&mut self) -> &mut DisplayApp {
        self.app.as_mut().expect("transfer owns its app")
    }

    fn discard(mut self) {
        self.app = None;
    }
}

impl Drop for AppTransfer<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.backend.state() {
            state.busy_apps.remove(&self.id);
            if let Some(app) = self.app.take() {
                state.apps.insert(self.id, app);
            }
        }
    }
}

struct PendingPlacement<'a> {
    backend: &'a DisplayBackend,
    slot: u32,
}

impl Drop for PendingPlacement<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.backend.state() {
            state.pending_launches.remove(&self.slot);
        }
    }
}

impl DisplayBackend {
    fn placement_available(&self, pixels_available: bool) -> BackendResult<bool> {
        self.host.window_placement_ready()?;
        let health = self.host.health()?;
        Ok(pixels_available && health.allows_pixels())
    }
    pub fn new(
        home: PathBuf,
        host: Arc<dyn DisplayHost>,
        hook: Option<Arc<dyn Hook>>,
    ) -> BackendResult<Self> {
        effects::restore_journals(&home)?;
        Ok(Self {
            host,
            hook,
            home,
            started: Instant::now(),
            state: Arc::new(Mutex::new(State::default())),
            slot_transitions: Mutex::new(()),
        })
    }

    fn state(&self) -> BackendResult<MutexGuard<'_, State>> {
        self.state.lock().map_err(lock_error)
    }

    fn transfer_app(&self, id: ProcessIdentity) -> BackendResult<AppTransfer<'_>> {
        let mut state = self.state()?;
        if state.unplugging {
            return Err(suspended());
        }
        let app = state.apps.remove(&id).ok_or_else(|| {
            BackendError::new(format!("pid {} is unavailable for handover", id.pid))
        })?;
        state.busy_apps.insert(id);
        state.topology_epoch = state.topology_epoch.wrapping_add(1);
        Ok(AppTransfer {
            backend: self,
            id,
            app: Some(app),
        })
    }

    fn hold_placement(&self, state: &mut State, slot: u32) -> BackendResult<PendingPlacement<'_>> {
        if state.unplugging {
            return Err(suspended());
        }
        if !state.pending_launches.insert(slot) {
            return Err(BackendError::new(
                "another placement is in progress on this display",
            ));
        }
        Ok(PendingPlacement {
            backend: self,
            slot,
        })
    }

    fn verify_placement(
        &self,
        slot: u32,
        bounds: Monitor,
        version: (u64, u64),
    ) -> BackendResult<()> {
        self.host.window_placement_ready()?;
        let console = self.host.console_version();
        if !(self.host.health()?.allows_pixels()
            && self.host.monitor(slot)? == bounds
            && self.host.display_version(slot)? == version
            && self.host.console_version() == console)
        {
            return Err(suspended());
        }
        let state = self.state()?;
        if !state.pixels_available()
            || state
                .console_version
                .is_some_and(|observed| observed != console)
            || !state.slots.get(&slot).is_some_and(|display| {
                display.plugged && display.bounds == bounds && display.version == Some(version)
            })
        {
            return Err(suspended());
        }
        Ok(())
    }

    fn placement_version(&self, slot: u32) -> BackendResult<(u64, u64)> {
        self.state()?
            .slots
            .get(&slot)
            .and_then(|display| display.version)
            .ok_or_else(suspended)
    }

    fn attach_audio(
        &self,
        id: ProcessIdentity,
        ownership: AppOwnership,
    ) -> BackendResult<AudioAttachment> {
        let mut attachment = AudioAttachment::attach(self.host.as_ref(), id, ownership)?;
        if let Err(failure) = attachment.updater().refresh() {
            attachment.release().map_err(launch_error)?;
            return Err(failure);
        }
        Ok(attachment)
    }

    fn resolve(&self, request: &LaunchRequest) -> BackendResult<(Target, Eligibility)> {
        let target = resolve(
            OsStr::new(&request.target),
            &request.context.cwd,
            request.environment.get("PATH").map(OsStr::new),
        )
        .map_err(launch_error)?;
        let eligibility = classify(
            &target,
            request.project_root.as_deref(),
            request.hook_dll,
            self.hook.as_deref(),
        )
        .map_err(launch_error)?;
        if let Eligibility::IsolatedOnly(reason) = eligibility {
            return Err(BackendError::new(reason).needs("isolated"));
        }
        Ok((target, eligibility))
    }

    fn launch_log(&self) -> BackendResult<PathBuf> {
        let directory = self.home.join("logs");
        fs::create_dir_all(&directory).map_err(error)?;
        let log = tempfile::Builder::new()
            .prefix("launch-")
            .suffix(".log")
            .tempfile_in(directory)
            .map_err(error)?;
        let (_, path) = log.keep().map_err(error)?;
        Ok(path)
    }

    fn execute_app(
        &self,
        request: &CommandRequest,
        args: &Args,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        let target = request
            .targets
            .first()
            .ok_or_else(|| BackendError::new("command needs a managed app"))?;
        let id = ProcessIdentity {
            pid: target.pid,
            birth: target.birth,
        };
        match request.command.as_str() {
            "move" => return self.move_app(id, request, args),
            "quit" => return self.quit(id, args.has("force"), cancellation),
            "show" => return self.show(id),
            _ => {}
        }
        match request.command.as_str() {
            "windows" => {
                let (windows, origin) = self.window_snapshot(id, false)?;
                Ok(json!({"pid": id.pid, "windows": window_summaries(&windows, origin)}))
            }
            "window" => {
                self.host.window_placement_ready()?;
                if !self.state()?.pixels_available() {
                    return Err(suspended());
                }
                let mut transfer = self.transfer_app(id)?;
                let app = transfer.app();
                if !app.native.live() {
                    return Err(BackendError::new(format!(
                        "pid {} is no longer managed",
                        id.pid
                    )));
                }
                let monitor = self.host.monitor(app.slot)?;
                if !self.host.health()?.allows_pixels() || !self.state()?.pixels_available() {
                    return Err(suspended());
                }
                let windows = app.native.windows()?;
                let window = match_window(&windows, args.opt("window"))?;
                let width = monitor.right.saturating_sub(monitor.left);
                let height = monitor.bottom.saturating_sub(monitor.top);
                let (requested_width, requested_height) = if args.pos(0) == Some("fill") {
                    (width, height)
                } else {
                    let dimension = |index| {
                        args.pos(index)
                            .and_then(|n| n.parse::<f64>().ok())
                            .filter(|n| *n < f64::from(i32::MAX))
                            .map(|n| n.round() as i32)
                    };
                    (
                        dimension(1).ok_or_else(|| BackendError::new("invalid window width"))?,
                        dimension(2).ok_or_else(|| BackendError::new("invalid window height"))?,
                    )
                };
                if requested_width > width || requested_height > height {
                    return Err(BackendError::new(
                        "window does not fit the hidden display's usable area",
                    ));
                }
                app.native
                    .resize(window.hwnd, requested_width, requested_height, monitor)?;
                let current = app
                    .native
                    .windows()?
                    .into_iter()
                    .find(|item| item.hwnd == window.hwnd)
                    .ok_or_else(|| BackendError::new("window disappeared during resize"))?;
                Ok(
                    json!({"ok": true, "pid": id.pid, "window": window_ref(current.hwnd),
                    "frame": frame(current.bounds, Some(monitor))}),
                )
            }
            _ => Err(BackendError::new("unknown display operation")),
        }
    }

    fn window_snapshot(
        &self,
        id: ProcessIdentity,
        pixels: bool,
    ) -> BackendResult<(Vec<Window>, Option<Monitor>)> {
        let (slot, epoch, ownership, bounds, version) = {
            let state = self.state()?;
            if pixels && !state.pixels_available() {
                return Err(suspended());
            }
            let app = state
                .apps
                .get(&id)
                .ok_or_else(|| BackendError::new(format!("pid {} is no longer managed", id.pid)))?;
            let display = state.slots.get(&app.slot).ok_or_else(suspended)?;
            (
                app.slot,
                state.topology_epoch,
                app.native.ownership(),
                display.bounds,
                display.version,
            )
        };
        let mut windows = ownership.windows().map_err(launch_error)?;
        if pixels {
            let version = version.ok_or_else(suspended)?;
            self.verify_placement(slot, bounds, version)?;
            let mut positioned = Vec::new();
            for window in windows {
                let process = backstage_launch::ProcessIdentity {
                    pid: window.pid,
                    created_at: window.birth,
                };
                let current = ownership
                    .positioned_window(window.hwnd, process)
                    .map_err(launch_error)?;
                positioned
                    .extend(current.filter(|current| authority::contained(current.bounds, bounds)));
            }
            self.verify_placement(slot, bounds, version)?;
            windows = positioned;
        }
        let state = self.state()?;
        if state.topology_epoch != epoch || !state.apps.contains_key(&id) {
            return Err(BackendError::new("window ownership or display changed"));
        }
        if pixels && !state.pixels_available() {
            return Err(suspended());
        }
        Ok((windows, Some(bounds)))
    }

    fn quit(
        &self,
        id: ProcessIdentity,
        force: bool,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        {
            let mut transfer = self.transfer_app(id)?;
            let app = transfer.app();
            if force && app.owner == AppOwner::User {
                return Err(BackendError::new(
                    "cannot force-quit an app the user sent backstage",
                ));
            }
            if app.native.live() {
                app.native.quit(force)?;
            }
        }
        let timeout = if force {
            Duration::from_secs(7)
        } else {
            Duration::from_secs(5)
        };
        let started = Instant::now();
        loop {
            cancellation.check()?;
            let live = self.app_live(id)?;
            if !live {
                self.finish_app(id)?;
                return Ok(json!({"ok": true, "pid": id.pid}));
            }
            if started.elapsed() >= timeout {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        Err(BackendError::new(if force {
            "app did not exit after forced termination"
        } else {
            "app did not quit. Check for an unsaved-changes dialog"
        }))
    }

    fn show(&self, id: ProcessIdentity) -> BackendResult<Value> {
        let mut transfer = self.transfer_app(id)?;
        let app = transfer.app();
        if !app.native.live() {
            return Err(BackendError::new(format!(
                "pid {} is not a live managed app",
                id.pid
            )));
        }
        app.show(self.host.as_ref())?;
        self.state()?.auto_send.exempt_process(id);
        transfer.discard();
        Ok(json!({"ok": true, "pid": id.pid, "mode": "display", "taskbar": "restored"}))
    }

    fn execute_senses(
        &self,
        request: &CommandRequest,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        struct Revoke(Arc<DisplayOperation>);
        impl Drop for Revoke {
            fn drop(&mut self) {
                self.0.revoke();
            }
        }

        let needs_display = !matches!(request.command.as_str(), "tree" | "find" | "wait");
        let operation = Arc::new(DisplayOperation::new(
            &self.state,
            self.host.clone(),
            request,
            needs_display,
        )?);
        let _revoke = Revoke(operation.clone());
        let refresh = operation.clone();
        let scene = DisplayScene {
            bounds: operation.bounds(),
            windows: operation.refresh_windows()?,
            authority: operation.clone(),
            refresh: Arc::new(move || refresh.refresh_windows()),
        };
        cancellation.check()?;
        let result = self.host.execute(request, &scene, cancellation)?;
        // Senses checks capture authority immediately before committing the
        // file. The following check covers read results still in memory.
        if matches!(request.command.as_str(), "tree" | "find" | "wait") {
            operation.check_snapshot()?;
        }
        Ok(result)
    }
}

impl Backend for DisplayBackend {
    fn mode(&self) -> BackendMode {
        BackendMode::Display
    }

    fn health(&self) -> Availability {
        let Ok(pixels_available) = self.state().map(|state| state.pixels_available()) else {
            return Availability::unavailable("display state is unavailable");
        };
        match self.placement_available(pixels_available) {
            Err(error) => Availability::unavailable(error.error),
            Ok(false) => Availability::suspended("hidden display is suspended"),
            Ok(true) => Availability::ready(),
        }
    }

    fn launch_ready(&self) -> BackendResult<()> {
        let pixels_available = self.state()?.pixels_available();
        if !self.placement_available(pixels_available)? {
            return Err(suspended());
        }
        Ok(())
    }

    fn assess_launch(&self, request: &LaunchRequest) -> BackendResult<LaunchProfile> {
        let (target, eligibility) = self.resolve(request)?;
        let hooked = eligibility == Eligibility::Hooked;
        let audio = if self.host.audio_available() {
            Audio::MutedAfterStart
        } else {
            Audio::Unsupported
        };
        let Target::Executable(executable) = target else {
            unreachable!("only executable targets are display eligible")
        };
        let requires_real_input =
            executable
                .file_stem()
                .and_then(OsStr::to_str)
                .is_some_and(|name| {
                    matches!(
                        name.to_ascii_lowercase().as_str(),
                        "chrome" | "chromium" | "msedge" | "electron" | "code" | "firefox"
                    )
                });
        Ok(LaunchProfile {
            tier: if hooked {
                LaunchTier::Hooked
            } else {
                LaunchTier::BestEffort
            },
            containment: if hooked {
                Containment::Windows
            } else {
                Containment::BestEffort
            },
            audio,
            audio_measurement: self.host.audio_measurement_available(),
            requires_real_input,
        })
    }

    fn launch(
        &self,
        request: &LaunchRequest,
        profile: &LaunchProfile,
        cancellation: &dyn Cancellation,
        commit: LaunchCommit,
    ) -> BackendResult<LaunchOutcome> {
        self.host.window_placement_ready()?;
        let (target, eligibility) = self.resolve(request)?;
        if (eligibility == Eligibility::Hooked) != (profile.tier == LaunchTier::Hooked) {
            return Err(BackendError::new(
                "launch eligibility changed before starting the executable",
            ));
        }
        let Target::Executable(executable) = &target else {
            unreachable!()
        };
        let owner = AppOwner::Agent(request.context.session.clone());
        let (pending, monitor) = self.reserve(request.display, &request.context, &owner)?;
        let slot = pending.slot;
        let version = self.placement_version(slot)?;
        let console = self.host.console_version();
        cancellation.check()?;
        let log = self.launch_log()?;
        let options = LaunchOptions {
            args: runtime_args(executable, &request.args),
            open: request.open.iter().map(Into::into).collect(),
            cwd: request.context.cwd.clone(),
            eligibility,
            env: effects::launch_environment(request)?,
            log: Some(log.clone()),
            taskbar: request.taskbar,
            project_root: request.project_root.clone(),
        };
        let verify = || {
            let guard_error = |failure: BackendError| LaunchError::Invalid(failure.error);
            cancellation.check().map_err(guard_error)?;
            if self.host.console_version() != console {
                return Err(LaunchError::Refused("the console changed during launch"));
            }
            self.verify_placement(slot, monitor, version)
                .map_err(guard_error)?;
            if self.host.console_version() != console {
                return Err(LaunchError::Refused("the console changed during launch"));
            }
            cancellation.check().map_err(guard_error)
        };
        let (process, mut audio) = launch_display_with_startup(
            &target,
            &options,
            monitor,
            self.hook.as_deref(),
            &verify,
            |identity, ownership| {
                if profile.audio == Audio::Unsupported {
                    return Ok(None);
                }
                let id = ProcessIdentity {
                    pid: identity.pid,
                    birth: identity.created_at,
                };
                let mut attachment = AudioAttachment::attach(self.host.as_ref(), id, ownership)
                    .map_err(|error| LaunchError::Invalid(error.error))?;
                attachment
                    .arm_startup(id)
                    .map_err(|error| LaunchError::Invalid(error.error))?;
                StartingAudio::register(&self.state, id, attachment)
                    .map(Some)
                    .map_err(|error| LaunchError::Invalid(error.error))
            },
        )
        .map_err(launch_error)?;
        cancellation.check()?;
        let pid = process.pid();
        let birth = process.birth();
        let id = ProcessIdentity { pid, birth };
        let windows = window_summaries(&process.windows().map_err(launch_error)?, Some(monitor));
        if let Some(attachment) = audio.as_mut()
            && let Err(failure) = attachment.refresh()
        {
            attachment.release().map_err(launch_error)?;
            return Err(failure);
        }
        let name = executable
            .file_stem()
            .unwrap_or(executable.as_os_str())
            .to_string_lossy()
            .into_owned();
        let app = AppTarget {
            pid,
            birth,
            name,
            app_id: None,
            executable: executable.clone(),
            display: Some(slot),
            user_owned: false,
        };
        let verified = self
            .verify_placement(slot, monitor, version)
            .and_then(|()| {
                if self.host.console_version() != console {
                    return Err(suspended());
                }
                cancellation.check()
            });
        let mut state = self.state()?;
        if verified.is_err() || !state.pixels_available() {
            drop(state);
            if let Some(audio) = audio.as_mut() {
                audio.release().map_err(launch_error)?;
            }
            cancellation.check()?;
            verified?;
            return Err(suspended());
        }
        let registered = Instant::now();
        let permission = DeferredReveal::new(
            &self.state,
            self.host.clone(),
            id,
            owner.clone(),
            registered,
            RevealPlacement {
                slot,
                bounds: monitor,
                version,
                console,
            },
            commit,
        );
        process.authorize_deferred_reveal(move |monitor| permission.allows(monitor));
        let audio = audio.map(|starting| starting.publish(&mut state));
        state.apps.insert(
            id,
            DisplayApp {
                owner,
                slot,
                registered,
                native: NativeApp::Job(process),
                audio,
            },
        );
        drop(state);
        Ok(LaunchOutcome {
            app,
            result: json!({"windows": windows, "log": log, "dpiAwareness": effects::dpi_awareness(pid),
                "taskbar": if request.taskbar { "requested" } else { "hidden" },
                "capabilities": {"audioMeasurement": profile.audio_measurement, "realInput": false}}),
        })
    }

    fn execute(
        &self,
        request: &CommandRequest,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        cancellation.check()?;
        match request.command.as_str() {
            "status" | "doctor" => self.host.diagnostics(request.command == "doctor"),
            "recover" => self.host.recover_strays(request, cancellation),
            "__tray-send" if request.context.session == "user" => self.send_user(request),
            "close-display" => {
                self.close_display(request, &Args::parse(&request.argv).map_err(error)?)
            }
            "move" | "show" | "quit" | "window" | "windows" => self.execute_app(
                request,
                &Args::parse(&request.argv).map_err(error)?,
                cancellation,
            ),
            _ => self.execute_senses(request, cancellation),
        }
    }

    fn is_live(&self, target: &AppTarget) -> bool {
        self.app_live(ProcessIdentity {
            pid: target.pid,
            birth: target.birth,
        })
        .unwrap_or(true)
    }

    fn maintain(&self) -> BackendResult<()> {
        self.update_topology()?;
        let state = self.state()?;
        let apps = state
            .apps
            .iter()
            .map(|(id, app)| (*id, app.native.ownership()))
            .collect::<Vec<_>>();
        let audio = state.audio_updaters();
        drop(state);
        self.reap_slots()?;
        for (id, app) in apps {
            if app.members().is_ok_and(|members| members.is_empty()) {
                self.finish_app(id)?;
            }
        }
        let mut first_error = None;
        for update in audio {
            if let Err(error) = update.refresh() {
                first_error.get_or_insert(error);
            }
        }
        let auto_send = self.auto_send();
        first_error.map_or(auto_send, Err)
    }

    fn drain_adoptions(&self) -> BackendResult<Vec<Adoption>> {
        Ok(self.state()?.auto_send.drain())
    }

    fn exempt_visible_launch(&self, target: &str, cwd: &Path) -> BackendResult<()> {
        self.exempt_target(target, cwd)
    }

    fn preview_windows(&self, target: &AppTarget) -> BackendResult<Vec<TrayWindow>> {
        let id = ProcessIdentity {
            pid: target.pid,
            birth: target.birth,
        };
        let (windows, _) = self.window_snapshot(id, true)?;
        Ok(windows
            .into_iter()
            .filter(|window| window.visible)
            .map(|window| TrayWindow {
                hwnd: window.hwnd as u64,
                pid: window.pid,
                birth: window.birth,
            })
            .collect())
    }

    fn shutdown(&self) -> BackendResult<()> {
        let _transition = self.slot_transitions.lock().map_err(lock_error)?;
        let ids = self.state()?.apps.keys().copied().collect::<Vec<_>>();
        for id in ids {
            let mut transfer = self.transfer_app(id)?;
            let app = transfer.app();
            app.restore_for_shutdown()?;
            transfer.discard();
        }
        let slots = self.state()?.slots.keys().copied().collect::<Vec<_>>();
        for slot in slots {
            self.host.unplug(slot)?;
            self.state()?.slots.remove(&slot);
        }
        Ok(())
    }
}

impl DisplayBackend {
    fn app_live(&self, id: ProcessIdentity) -> BackendResult<bool> {
        let state = self.state()?;
        if state.busy_apps.contains(&id) {
            return Ok(true);
        }
        let ownership = state.apps.get(&id).map(|app| app.native.ownership());
        drop(state);
        Ok(ownership.is_some_and(|app| app.members().map_or(true, |members| !members.is_empty())))
    }

    fn finish_app(&self, id: ProcessIdentity) -> BackendResult<()> {
        let Ok(mut transfer) = self.transfer_app(id) else {
            return Ok(());
        };
        if transfer.app().native.live() {
            return Ok(());
        }
        transfer.app().finished()?;
        transfer.discard();
        Ok(())
    }
}

impl DisplayApp {
    fn show(&mut self, host: &dyn DisplayHost) -> BackendResult<()> {
        match &mut self.native {
            NativeApp::Job(job) => {
                job.show(
                    host.user_monitor()?,
                    self.audio
                        .as_mut()
                        .map(|audio| audio as &mut dyn ReleaseEffects),
                )
                .map_err(launch_error)?;
            }
            NativeApp::User(window) => {
                if let Some(audio) = self.audio.as_mut()
                    && let Err(failure) = audio.release()
                {
                    audio.restore().map_err(launch_error)?;
                    return Err(launch_error(failure));
                }
                if let Err(failure) = window.show() {
                    if let Some(audio) = self.audio.as_mut() {
                        audio.restore().map_err(launch_error)?;
                    }
                    return Err(failure);
                }
            }
        }
        Ok(())
    }

    fn restore_for_shutdown(&mut self) -> BackendResult<()> {
        let audio = self
            .audio
            .as_mut()
            .map_or(Ok(()), |audio| audio.release().map_err(launch_error));
        let window = match &mut self.native {
            NativeApp::User(window) => window.restore_owned(),
            NativeApp::Job(_) => Ok(()),
        };
        match (audio, window) {
            (Err(audio), Err(window)) => Err(BackendError::new(format!(
                "Could not restore the adopted window ({}). Could not release audio ({}).",
                window.error, audio.error
            ))),
            (audio, window) => audio.and(window),
        }
    }

    fn finished(&mut self) -> BackendResult<()> {
        if let Some(audio) = self.audio.as_mut() {
            audio.release().map_err(launch_error)?;
        }
        if let NativeApp::User(window) = &mut self.native {
            window.clear_journal()?;
        }
        Ok(())
    }
}

impl NativeApp {
    fn live(&self) -> bool {
        match self {
            Self::Job(job) => job.is_running().unwrap_or(true),
            Self::User(window) => window.is_live().unwrap_or(true),
        }
    }

    fn windows(&self) -> BackendResult<Vec<Window>> {
        match self {
            Self::Job(job) => job.windows().map_err(launch_error),
            Self::User(window) => window.window().map(|window| vec![window]),
        }
    }

    fn ownership(&self) -> AppOwnership {
        match self {
            Self::Job(job) => job.ownership(),
            Self::User(window) => window.ownership(),
        }
    }

    fn quit(&self, force: bool) -> BackendResult<()> {
        match self {
            Self::Job(job) if force => job.force().map_err(launch_error),
            Self::Job(job) => job.quit().map_err(launch_error),
            Self::User(window) => window.quit(),
        }
    }

    fn resize(
        &mut self,
        hwnd: usize,
        width: i32,
        height: i32,
        monitor: Monitor,
    ) -> BackendResult<()> {
        match self {
            Self::Job(job) => job.resize_window(hwnd, width, height).map_err(launch_error),
            Self::User(window) => window.resize(width, height, monitor),
        }
    }

    fn move_to(&mut self, monitor: Monitor) -> BackendResult<()> {
        match self {
            Self::Job(job) => job.move_to(monitor).map_err(launch_error),
            Self::User(window) => window.move_to(monitor),
        }
    }

    fn hide(&mut self) -> BackendResult<()> {
        match self {
            Self::Job(job) => job.hide().map_err(launch_error),
            Self::User(window) => window.hide_for_suspend(),
        }
    }

    fn resume(&mut self, monitor: Monitor) -> BackendResult<()> {
        match self {
            Self::Job(job) => job.resume(monitor).map_err(launch_error),
            Self::User(window) => {
                window.move_to(monitor)?;
                window.restore_suspended_visibility()
            }
        }
    }
}

fn window_summaries(windows: &[Window], origin: Option<Monitor>) -> Vec<Value> {
    windows.iter().enumerate().map(|(index, window)| json!({
        "ref": window_ref(window.hwnd), "index": index, "title": window.title, "role": "Window",
        "frame": frame(window.bounds, origin), "windowID": window.hwnd, "minimized": window.minimized,
    })).collect()
}

fn frame(bounds: Monitor, origin: Option<Monitor>) -> Value {
    let (x, y) = origin.map_or((0, 0), |origin| (origin.left, origin.top));
    json!({"x": bounds.left.saturating_sub(x), "y": bounds.top.saturating_sub(y),
        "w": bounds.right.saturating_sub(bounds.left), "h": bounds.bottom.saturating_sub(bounds.top)})
}

fn window_ref(hwnd: usize) -> String {
    format!("w{hwnd}")
}

fn match_window<'a>(windows: &'a [Window], selector: Option<&str>) -> BackendResult<&'a Window> {
    let selector = selector.unwrap_or("0");
    selector
        .parse::<usize>()
        .ok()
        .and_then(|index| windows.get(index))
        .or_else(|| {
            windows
                .iter()
                .find(|window| window_ref(window.hwnd) == selector)
        })
        .or_else(|| windows.iter().find(|window| window.title == selector))
        .ok_or_else(|| BackendError::new(format!("no window matches '{selector}'")))
}

fn runtime_args(executable: &Path, args: &[String]) -> Vec<OsString> {
    let mut args = args.iter().map(OsString::from).collect::<Vec<_>>();
    let chromium = executable
        .file_stem()
        .and_then(OsStr::to_str)
        .is_some_and(|name| {
            matches!(
                name.to_ascii_lowercase().as_str(),
                "chrome" | "chromium" | "msedge" | "electron" | "code"
            )
        });
    if chromium {
        args.push("--force-renderer-accessibility".into());
        args.push("--disable-features=CalculateNativeWinOcclusion".into());
    }
    args
}

fn suspended() -> BackendError {
    BackendError::new("hidden display is suspended").needs("display")
}

fn launch_error(error: LaunchError) -> BackendError {
    let message = error.to_string();
    if matches!(error, LaunchError::Forwarded) {
        BackendError::new(message).forwarded()
    } else {
        BackendError::new(message)
    }
}
