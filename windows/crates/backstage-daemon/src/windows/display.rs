//! Display backend ownership, job lifetime, placement and handover.

mod effects;
mod slots;

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

use backstage_backend::{
    Adoption, AppTarget, Audio, Availability, Backend, BackendError, BackendMode, BackendResult,
    Cancellation, CommandRequest, Containment, LaunchOutcome, LaunchProfile, LaunchRequest,
    LaunchTier, OperationContext, tray::TrayWindow,
};
use backstage_core::{
    args::Args,
    placement::{DisplayHealth, Suspension},
    registry::AppOwner,
    session::ProcessIdentity,
};
use backstage_launch::{
    Eligibility, Hook, LaunchError, LaunchOptions, ManagedProcess, Monitor, ReleaseEffects, Target,
    Window, classify, launch_display, resolve,
};
use serde_json::{Value, json};

use crate::{error, lock_error};

/// Services implemented by the display driver client and the desktop workers.
/// Monitor bounds must come from a currently owned driver lease. Availability
/// must include the console, topology and cursor/focus guard checks.
pub trait DisplayHost: Send + Sync {
    fn health(&self) -> BackendResult<DisplayHealth>;
    fn available_slots(&self) -> BackendResult<Vec<u32>>;
    fn primary_slot(&self) -> u32;
    fn monitor(&self, slot: u32) -> BackendResult<Monitor>;
    fn user_monitor(&self) -> BackendResult<Monitor>;
    /// Resolves only a verified physical output. Return None for windows on
    /// a Backstage monitor (including one leased by a different daemon).
    fn physical_monitor_of(&self, window: &Window) -> BackendResult<Option<Monitor>>;
    fn plug(&self, slot: u32, context: &OperationContext) -> BackendResult<Monitor>;
    fn unplug(&self, slot: u32) -> BackendResult<()>;
    fn diagnostics(&self) -> BackendResult<Value>;
    fn execute(
        &self,
        request: &CommandRequest,
        windows: &[Window],
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value>;
    fn audio_available(&self) -> bool;
    fn audio_measurement_available(&self) -> bool;
    fn mute(&self, app: ProcessIdentity, pids: &[u32]) -> BackendResult<Box<dyn ManagedAudio>>;
}

pub trait ManagedAudio: ReleaseEffects + Send {
    fn update(&mut self, pids: &[u32]) -> BackendResult<()>;
}

pub struct DisplayBackend {
    host: Arc<dyn DisplayHost>,
    hook: Option<Arc<dyn Hook>>,
    home: PathBuf,
    started: Instant,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    apps: BTreeMap<ProcessIdentity, DisplayApp>,
    slots: BTreeMap<u32, slots::OwnedDisplay>,
    suspension: Suspension,
    hidden_for_suspend: bool,
    topology_epoch: u64,
    auto_send: effects::AutoSendState,
}

struct DisplayApp {
    owner: AppOwner,
    slot: u32,
    registered: Instant,
    native: NativeApp,
    audio: Option<Box<dyn ManagedAudio>>,
}

enum NativeApp {
    Job(ManagedProcess),
    User(effects::UserWindow),
}

impl DisplayBackend {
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
            state: Mutex::new(State::default()),
        })
    }

    fn state(&self) -> BackendResult<MutexGuard<'_, State>> {
        self.state.lock().map_err(lock_error)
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
        let mut state = self.state()?;
        let available = state.suspension.pixels_available();
        let app = live_app(&mut state, id)?;
        match request.command.as_str() {
            "windows" => {
                let origin = self.host.monitor(app.slot).ok();
                Ok(
                    json!({"pid": id.pid, "windows": window_summaries(&app.native.windows()?, origin)}),
                )
            }
            "window" => {
                if !available {
                    return Err(suspended());
                }
                let monitor = self.host.monitor(app.slot)?;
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

    fn quit(
        &self,
        id: ProcessIdentity,
        force: bool,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        {
            let mut state = self.state()?;
            let app = live_app(&mut state, id)?;
            if force && app.owner == AppOwner::User {
                return Err(BackendError::new(
                    "cannot force-quit an app the user sent backstage",
                ));
            }
            app.native.quit(force)?;
        }
        let timeout = if force {
            Duration::from_secs(7)
        } else {
            Duration::from_secs(5)
        };
        let started = Instant::now();
        loop {
            cancellation.check()?;
            let mut state = self.state()?;
            if !state.apps.get(&id).is_some_and(|app| app.native.live()) {
                if let Some(app) = state.apps.get_mut(&id) {
                    app.finished()?;
                }
                state.apps.remove(&id);
                return Ok(json!({"ok": true, "pid": id.pid}));
            }
            drop(state);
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
        let mut state = self.state()?;
        let app = live_app(&mut state, id)?;
        let user_monitor = self.host.user_monitor()?;
        app.show(user_monitor)?;
        state.apps.remove(&id);
        state.auto_send.exempt_process(id);
        Ok(json!({"ok": true, "pid": id.pid, "mode": "display", "taskbar": "restored"}))
    }

    fn execute_senses(
        &self,
        request: &CommandRequest,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        let state = self.state()?;
        let epoch = state.topology_epoch;
        let pixels = needs_pixels(request);
        // UI Automation remains available while display coordinates and pixels are suspended.
        if !state.suspension.pixels_available() && pixels {
            return Err(suspended());
        }
        if pixels && !self.host.health()?.allows_pixels() {
            return Err(suspended());
        }
        let mut windows = Vec::new();
        for target in &request.targets {
            let id = ProcessIdentity {
                pid: target.pid,
                birth: target.birth,
            };
            let app = state
                .apps
                .get(&id)
                .filter(|app| app.native.live())
                .ok_or_else(|| BackendError::new("the managed app is no longer live"))?;
            windows.extend(app.native.windows()?);
        }
        drop(state);
        let unchanged = || {
            self.state().is_ok_and(|state| {
                state.topology_epoch == epoch && state.suspension.pixels_available()
            })
        };
        let cancel = || cancellation.is_cancelled() || (pixels && !unchanged());
        let result = self.host.execute(request, &windows, &cancel);
        if pixels && (!unchanged() || !self.host.health()?.allows_pixels()) {
            return Err(suspended());
        }
        result
    }
}

impl Backend for DisplayBackend {
    fn mode(&self) -> BackendMode {
        BackendMode::Display
    }

    fn health(&self) -> Availability {
        let Ok(state) = self.state() else {
            return Availability::unavailable("display state is unavailable");
        };
        match self.host.health() {
            Err(error) => Availability::unavailable(error.error),
            Ok(health) if !state.suspension.pixels_available() || !health.allows_pixels() => {
                Availability::suspended("hidden display is suspended")
            }
            Ok(_) => Availability::ready(),
        }
    }

    fn assess_launch(&self, request: &LaunchRequest) -> BackendResult<LaunchProfile> {
        let (target, eligibility) = self.resolve(request)?;
        let hooked = eligibility == Eligibility::Hooked;
        let audio = if hooked {
            Audio::Silent
        } else if self.host.audio_available() {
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
    ) -> BackendResult<LaunchOutcome> {
        let (target, eligibility) = self.resolve(request)?;
        if (eligibility == Eligibility::Hooked) != (profile.tier == LaunchTier::Hooked) {
            return Err(BackendError::new(
                "launch eligibility changed before starting the executable",
            ));
        }
        let Target::Executable(executable) = &target else {
            unreachable!()
        };
        let mut state = self.state()?;
        let owner = AppOwner::Agent(request.context.session.clone());
        let (slot, monitor) =
            self.reserve(&mut state, request.display, &request.context, &owner)?;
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
        let process = launch_display(&target, &options, monitor, self.hook.as_deref())
            .map_err(launch_error)?;
        cancellation.check()?;
        let pid = process.pid();
        let birth = process.birth();
        let id = ProcessIdentity { pid, birth };
        let audio = if self.host.audio_available() {
            Some(self.host.mute(id, &process.pids().map_err(launch_error)?)?)
        } else {
            None
        };
        let windows = window_summaries(&process.windows().map_err(launch_error)?, Some(monitor));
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
        state.apps.insert(
            id,
            DisplayApp {
                owner,
                slot,
                registered: Instant::now(),
                native: NativeApp::Job(process),
                audio,
            },
        );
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
            "status" => self.host.diagnostics(),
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
        self.state().is_ok_and(|state| {
            state
                .apps
                .get(&ProcessIdentity {
                    pid: target.pid,
                    birth: target.birth,
                })
                .is_some_and(|app| app.native.live())
        })
    }

    fn maintain(&self) -> BackendResult<()> {
        let mut state = self.state()?;
        self.update_topology(&mut state)?;
        let dead = state
            .apps
            .iter()
            .filter(|(_, app)| !app.native.live())
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in dead {
            if let Some(app) = state.apps.get_mut(&id) {
                app.finished()?;
            }
            state.apps.remove(&id);
        }
        for app in state.apps.values_mut() {
            if let Some(audio) = app.audio.as_mut() {
                audio.update(&app.native.pids()?)?;
            }
        }
        self.reap_slots(&mut state)?;
        drop(state);
        self.auto_send()
    }

    fn drain_adoptions(&self) -> BackendResult<Vec<Adoption>> {
        Ok(self.state()?.auto_send.drain())
    }

    fn exempt_visible_launch(&self, target: &str, cwd: &Path) -> BackendResult<()> {
        self.exempt_target(target, cwd)
    }

    fn preview_windows(&self, target: &AppTarget) -> BackendResult<Vec<TrayWindow>> {
        let mut state = self.state()?;
        if !state.suspension.pixels_available() || !self.host.health()?.allows_pixels() {
            return Ok(Vec::new());
        }
        let app = live_app(
            &mut state,
            ProcessIdentity {
                pid: target.pid,
                birth: target.birth,
            },
        )?;
        Ok(app
            .native
            .windows()?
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
        let mut state = self.state()?;
        let ids = state.apps.keys().copied().collect::<Vec<_>>();
        for id in ids {
            let app = state.apps.get_mut(&id).expect("app exists");
            if app.owner == AppOwner::User && app.native.live() {
                app.show(self.host.user_monitor()?)?;
            } else {
                app.finished()?;
            }
            state.apps.remove(&id);
        }
        for slot in state.slots.keys().copied().collect::<Vec<_>>() {
            self.host.unplug(slot)?;
            state.slots.remove(&slot);
        }
        Ok(())
    }
}

impl DisplayApp {
    fn show(&mut self, monitor: Monitor) -> BackendResult<()> {
        match &mut self.native {
            NativeApp::Job(job) => {
                job.show(
                    monitor,
                    self.audio
                        .as_deref_mut()
                        .map(|audio| audio as &mut dyn ReleaseEffects),
                )
                .map_err(launch_error)?;
            }
            NativeApp::User(window) => {
                if let Some(audio) = self.audio.as_deref_mut() {
                    audio.release().map_err(launch_error)?;
                }
                if let Err(failure) = window.show() {
                    if let Some(audio) = self.audio.as_deref_mut() {
                        audio.restore().map_err(launch_error)?;
                    }
                    return Err(failure);
                }
            }
        }
        Ok(())
    }

    fn finished(&mut self) -> BackendResult<()> {
        if let Some(audio) = self.audio.as_deref_mut() {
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

    fn pids(&self) -> BackendResult<Vec<u32>> {
        match self {
            Self::Job(job) => job.pids().map_err(launch_error),
            Self::User(window) => Ok(vec![window.window()?.pid]),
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
            Self::User(window) => window.set_visible(false),
        }
    }

    fn resume(&mut self, monitor: Monitor) -> BackendResult<()> {
        match self {
            Self::Job(job) => job.resume(monitor).map_err(launch_error),
            Self::User(window) => {
                window.move_to(monitor)?;
                window.set_visible(true)
            }
        }
    }
}

fn live_app(state: &mut State, id: ProcessIdentity) -> BackendResult<&mut DisplayApp> {
    state
        .apps
        .get_mut(&id)
        .filter(|app| app.native.live())
        .ok_or_else(|| BackendError::new(format!("pid {} is not a live managed app", id.pid)))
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

fn needs_pixels(request: &CommandRequest) -> bool {
    matches!(
        request.command.as_str(),
        "screenshot" | "drag" | "hover" | "scroll"
    ) || (request.command == "click" && !request.argv.iter().any(|arg| arg == "--ref"))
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
