use super::*;
use backstage_backend::{
    Cancellation, CommandRequest, OperationContext, RequestedMode, Strictness,
};
use backstage_capture::CaptureSource;
use backstage_core::args::Args;
use backstage_launch::{
    Eligibility, IsolatedProcess, LaunchError, LaunchOptions, Monitor, Target, Window,
    launch_isolated_guarded, process_is_elevated, resolve, user_environment,
};
use backstage_senses::{QualifiedRoutes, Scene, Senses};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io,
    path::PathBuf,
    ptr,
    sync::{Arc, Mutex},
    time::Instant,
};
use windows_sys::Win32::System::{
    RemoteDesktop::*,
    StationsAndDesktops::{
        GetProcessWindowStation, GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
    },
    Threading::{GetCurrentProcessId, GetCurrentThreadId},
};
use windows_sys::Win32::UI::{
    HiDpi::{
        DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        SetThreadDpiAwarenessContext,
    },
    WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS, SM_CXSCREEN, SM_CYSCREEN},
};

struct App {
    owner: String,
    target: AppTarget,
    process: IsolatedProcess,
}

struct Child {
    session: u32,
    logon: i64,
    peer_is_current: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Child {
    fn verify(&self) -> BackendResult<()> {
        let mut session = 0;
        let pid = unsafe { GetCurrentProcessId() };
        let console = unsafe { WTSGetActiveConsoleSessionId() };
        // Keep each gate explicit so a startup refusal identifies the exact
        // rendezvous phase that failed. The checks remain fail-closed and in
        // the same order as the original compound predicate.
        let reason = if self.session == 0 {
            Some("child session is zero")
        } else if console == u32::MAX {
            Some("active console session is unavailable")
        } else if console == self.session {
            Some("child session is the active console session")
        } else if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0 {
            Some("could not resolve child process session")
        } else if session != self.session {
            Some("child process session changed")
        } else if process_is_elevated(pid).unwrap_or(true) {
            Some("child process is elevated or token state is unavailable")
        } else if !desktop_object_name(unsafe { GetProcessWindowStation() }, "WinSta0") {
            Some("child window station is not WinSta0")
        } else if !desktop_object_name(unsafe { GetThreadDesktop(GetCurrentThreadId()) }, "Default")
        {
            Some("child thread desktop is not Default")
        } else if !child_logon_matches(session, self.logon) {
            Some("child session logon does not match the activation grant")
        } else if !(self.peer_is_current)() {
            Some("authenticated parent peer is no longer current")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(BackendError::new(format!(
                "verified isolated child is unavailable: {reason}"
            )));
        }
        Ok(())
    }
}

struct CaptureRoutes {
    owned_window_capture: bool,
}

impl QualifiedRoutes for CaptureRoutes {
    fn capture_source(&self, scene: &Scene) -> CaptureSource {
        if self.owned_window_capture && (scene.snapshot_valid)() {
            CaptureSource::WindowsGraphicsCapture
        } else {
            CaptureSource::Unavailable
        }
    }
}

pub struct Stage {
    child: Arc<Child>,
    apps: BTreeMap<u32, App>,
    senses: Senses,
    shutdown_complete: bool,
}

impl Stage {
    /// The caller must authenticate the same-user protected parent peer and
    /// verify that it owns this WTS child. The callback must check live peer
    /// custody and return false when the transport or parent proof is revoked.
    pub fn new(
        home: PathBuf,
        child_session: u32,
        child_logon: i64,
        peer_is_current: impl Fn() -> bool + Send + Sync + 'static,
    ) -> BackendResult<Self> {
        Self::with_capture(home, child_session, child_logon, peer_is_current, false)
    }

    fn with_capture(
        home: PathBuf,
        child_session: u32,
        child_logon: i64,
        peer_is_current: impl Fn() -> bool + Send + Sync + 'static,
        owned_window_capture: bool,
    ) -> BackendResult<Self> {
        let child = Arc::new(Child {
            session: child_session,
            logon: child_logon,
            peer_is_current: Arc::new(peer_is_current),
        });
        child.verify()?;
        Ok(Self {
            child,
            apps: BTreeMap::new(),
            shutdown_complete: false,
            senses: Senses::with_routes(
                home,
                Arc::new(CaptureRoutes {
                    owned_window_capture,
                }),
            ),
        })
    }

    /// Build the local stage and acknowledge its verified activation only
    /// after the interactive desktop check passes. Dropping the connection on
    /// either side revokes custody and terminates this stage's managed jobs.
    pub fn run(
        activation: backstage_ipc::StageActivation,
        cancellation: &dyn Cancellation,
    ) -> std::io::Result<()> {
        let _dpi = PhysicalDpi::enter()?;
        let (child_session, child_logon) = activation.child_identity();
        let stage = Self::with_capture(
            activation.home().to_owned(),
            child_session,
            child_logon,
            activation.peer_check(),
            activation.owned_window_capture_qualified(),
        )
        .map_err(std::io::Error::other)?;
        let channel = activation.acknowledge()?;
        stage.serve(channel, cancellation)
    }

    fn serve(
        mut self,
        channel: backstage_ipc::StagePipe,
        cancellation: &dyn Cancellation,
    ) -> std::io::Result<()> {
        let custody_cancelled = || cancellation.is_cancelled() || !channel.is_current();
        let exchange = |stage: &mut Self| -> std::io::Result<()> {
            stage.verify(cancellation).map_err(std::io::Error::other)?;
            let request = channel.receive_request(custody_cancelled)?;
            // The reply may have won the race with cancellation. The parent
            // sends the next command only after draining that reply.
            if matches!(&request, Request::CancelQuery {}) {
                return Ok(());
            }
            if matches!(&request, Request::Query { .. }) {
                let control = Mutex::new(None);
                let query_cancelled = || {
                    if cancellation.is_cancelled() {
                        return true;
                    }
                    let mut control = control.lock().expect("stage query control");
                    if control.is_none() {
                        *control = match channel.try_receive() {
                            Ok(None) => None,
                            Ok(Some(Request::CancelQuery {})) => Some(Ok(())),
                            Ok(Some(_)) => Some(Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "only cancellation may follow an in-flight isolated query",
                            ))),
                            Err(error) => Some(Err(error)),
                        };
                    }
                    control.is_some()
                };
                let result = stage.execute(request, &query_cancelled);
                if let Some(control) = control.into_inner().expect("stage query control") {
                    control?;
                }
                stage.verify(cancellation).map_err(io::Error::other)?;
                channel.send_or_fallback(&result, || oversized_read_reply("query"))
            } else {
                let operation = match &request {
                    Request::List { .. } => Some("list"),
                    Request::Windows { .. } => Some("windows"),
                    _ => None,
                };
                let result = stage.execute(request, &custody_cancelled);
                stage.verify(cancellation).map_err(io::Error::other)?;
                match operation {
                    Some(operation) => {
                        channel.send_or_fallback(&result, || oversized_read_reply(operation))
                    }
                    None => channel.send(&result),
                }
            }
        };
        loop {
            if let Err(error) = exchange(&mut self) {
                // The parent closes the pipe once it reads the shutdown
                // receipt. Until then it still needs a live authenticated peer.
                if self.shutdown_complete && custody_cancelled() {
                    return Ok(());
                }
                return Err(error);
            }
        }
    }

    pub fn execute(
        &mut self,
        request: Request,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        self.verify(cancellation)?;
        if self.shutdown_complete && !matches!(&request, Request::Shutdown {}) {
            return Err(BackendError::new("isolated stage has shut down"));
        }
        self.apps
            .retain(|_, app| app.process.is_running().unwrap_or(true));
        let reply = match request {
            Request::Shutdown {} => {
                self.shutdown(cancellation)?;
                json!({"ok": true})
            }
            Request::Launch { request } => return self.launch(*request, cancellation),
            Request::List { owner } => {
                let apps: Vec<_> = self
                    .apps
                    .values()
                    .filter(|app| app.owner == owner)
                    .map(|app| &app.target)
                    .collect();
                json!({"ok": true, "apps": apps})
            }
            Request::Windows { owner, app } => {
                let app = self.app(&owner, app)?;
                json!({"ok": true, "windows": window_rows(&app.process.windows().map_err(launch_error)?)})
            }
            Request::Quit { owner, app, force } => {
                let app = self.app(&owner, app)?;
                app.process
                    .quit(force, &|| self.verify_launch(cancellation))
                    .map_err(launch_error)?;
                json!({"ok": true, "pid": app.target.pid})
            }
            Request::Screenshot {
                owner,
                app,
                cwd,
                argv,
            } => {
                let app = self.app(&owner, app)?;
                self.senses.capture_isolated_window(
                    &CommandRequest {
                        context: OperationContext {
                            session: owner,
                            cwd,
                            ..Default::default()
                        },
                        command: "screenshot".into(),
                        argv,
                        targets: vec![app.target.clone()],
                        display: None,
                    },
                    &self.scene(app)?,
                    cancellation,
                )?
            }
            Request::Query { owner, app, argv } => self.query(&owner, app, argv, cancellation)?,
            Request::CancelQuery {} => {
                return Err(BackendError::new("unexpected stage query control"));
            }
        };
        self.verify(cancellation)?;
        Ok(reply)
    }

    fn shutdown(&mut self, cancellation: &dyn Cancellation) -> BackendResult<()> {
        let deadline = Instant::now() + IsolatedProcess::TERMINATION_TIMEOUT;
        let mut failure = None;
        for app in self.apps.values() {
            let result = app
                .process
                .terminate_until(deadline, &|| self.verify_launch(cancellation));
            if let Err(error) = result {
                failure.get_or_insert_with(|| {
                    BackendError::new(format!(
                        "could not verify shutdown for isolated app {}: {error}",
                        app.target.pid
                    ))
                });
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        self.apps.clear();
        self.shutdown_complete = true;
        Ok(())
    }

    fn verify(&self, cancellation: &dyn Cancellation) -> BackendResult<()> {
        cancellation.check()?;
        self.child.verify()
    }

    fn verify_launch(&self, cancellation: &dyn Cancellation) -> Result<(), LaunchError> {
        self.verify(cancellation)
            .map_err(|err| LaunchError::Invalid(err.error))
    }

    fn app(&self, owner: &str, identity: ProcessIdentity) -> BackendResult<&App> {
        let app = self.apps.get(&identity.pid).ok_or_else(|| {
            BackendError::new(
                "no managed app in this isolated stage session matches the requested identity",
            )
        })?;
        owned(&app.owner, app.process.identity(), owner, identity, app)
    }

    fn launch(
        &mut self,
        request: LaunchRequest,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        let owner = request.context.session;
        if owner.is_empty() || owner == "user" {
            return Err(BackendError::new(
                "isolated launch requires an agent session",
            ));
        }
        if request.mode == RequestedMode::Display {
            return Err(BackendError::new(
                "a display-only launch cannot run in the isolated stage",
            ));
        }
        if request.display.is_some()
            || request.inaudible
            || request.measure_audio
            || request.strictness != Strictness::BestEffort
        {
            return Err(BackendError::new(
                "isolated stage has no qualified display, strictness or audio route for this launch",
            ));
        }
        let env = user_environment(
            request
                .environment
                .into_iter()
                .chain(request.explicit_environment)
                .map(|(key, value)| (key.into(), value.into())),
        )
        .map_err(launch_error)?;
        let cwd = request.context.cwd;
        if !cwd.is_absolute() {
            return Err(BackendError::new(
                "isolated launch requires an absolute working directory",
            ));
        }
        let path = env
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
            .map(|(_, value)| value.as_os_str());
        let resolved = resolve(OsStr::new(&request.target), &cwd, path).map_err(launch_error)?;
        let Target::Executable(executable) = &resolved else {
            return Err(BackendError::new(
                "isolated stage currently requires a native executable",
            ));
        };
        let options = LaunchOptions {
            args: request.args.into_iter().map(Into::into).collect(),
            open: request.open.into_iter().map(Into::into).collect(),
            cwd,
            eligibility: Eligibility::BestEffort,
            env,
            log: None,
            taskbar: request.taskbar,
            project_root: None,
        };
        let process =
            launch_isolated_guarded(&resolved, &options, &|| self.verify_launch(cancellation))
                .map_err(launch_error)?;
        let identity = process.identity();
        let target = AppTarget {
            pid: identity.pid,
            birth: identity.created_at,
            name: executable
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            executable: executable.clone(),
            app_id: None,
            display: None,
            user_owned: false,
        };
        let windows = window_rows(&process.windows().map_err(launch_error)?);
        // A launch must be reportable before the stage retains the job.
        let reply = launch_reply(&target, windows)?;
        self.verify(cancellation)?;
        self.apps.insert(
            identity.pid,
            App {
                owner,
                target,
                process,
            },
        );
        Ok(reply)
    }

    fn query(
        &self,
        owner: &str,
        identity: ProcessIdentity,
        argv: Vec<String>,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        let args = Args::parse(&argv).map_err(|err| BackendError::new(err.to_string()))?;
        validate_query(&args.command, args.has("sound"))?;
        let app = self.app(owner, identity)?;
        self.senses.execute(
            &CommandRequest {
                context: OperationContext {
                    session: owner.to_owned(),
                    ..Default::default()
                },
                command: args.command,
                argv,
                targets: vec![app.target.clone()],
                display: None,
            },
            &self.scene(app)?,
            cancellation,
        )
    }

    fn scene(&self, app: &App) -> BackendResult<Scene> {
        let child = self.child.clone();
        let ownership = app.process.ownership();
        let monitor = desktop_bounds()?;
        let windows = app.process.windows().map_err(launch_error)?;
        Ok(Scene {
            monitor,
            windows,
            in_scope: Arc::new({
                let ownership = ownership.clone();
                move |window| {
                    ownership
                        .owns_window(
                            window.hwnd,
                            ProcessIdentity {
                                pid: window.pid,
                                created_at: window.birth,
                            },
                        )
                        .unwrap_or(false)
                }
            }),
            snapshot_valid: Arc::new(move || {
                child.verify().is_ok() && desktop_bounds().ok() == Some(monitor)
            }),
            refresh: Arc::new(move || ownership.windows().map_err(launch_error)),
        })
    }
}

struct PhysicalDpi(DPI_AWARENESS_CONTEXT);

impl PhysicalDpi {
    fn enter() -> std::io::Result<Self> {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(previous))
    }
}

impl Drop for PhysicalDpi {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

fn desktop_object_name(handle: *mut std::ffi::c_void, expected: &str) -> bool {
    let mut name = [0u16; 32];
    let mut needed = 0;
    let success = unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            &mut needed,
        )
    };
    success != 0
        && name
            .split(|&unit| unit == 0)
            .next()
            .is_some_and(|actual| actual.iter().copied().eq(expected.encode_utf16()))
}

fn child_logon_matches(session: u32, logon: i64) -> bool {
    let mut buffer = ptr::null_mut();
    let mut bytes = 0;
    let success = unsafe {
        WTSQuerySessionInformationW(
            ptr::null_mut(),
            session,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        )
    };
    let mut matches = false;
    if success != 0 && !buffer.is_null() && bytes as usize >= size_of::<WTSINFOEXW>() {
        let info = unsafe { buffer.cast::<WTSINFOEXW>().read_unaligned() };
        if info.Level == 1 {
            let info = unsafe { info.Data.WTSInfoExLevel1 };
            matches = logon > 0
                && info.LogonTime == logon
                && info.SessionId == session
                && info.SessionState == WTSActive
                && info.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32;
        }
    }
    if !buffer.is_null() {
        unsafe { WTSFreeMemory(buffer.cast()) };
    }
    matches
}

fn desktop_bounds() -> BackendResult<Monitor> {
    let count = unsafe { GetSystemMetrics(SM_CMONITORS) };
    let right = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let bottom = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    if count != 1 || right <= 0 || bottom <= 0 {
        return Err(BackendError::new(
            "isolated child requires one desktop display",
        ));
    }
    Ok(Monitor {
        left: 0,
        top: 0,
        right,
        bottom,
    })
}

fn launch_error(err: LaunchError) -> BackendError {
    let message = BackendError::new(err.to_string());
    if matches!(err, LaunchError::Forwarded) {
        message.forwarded()
    } else {
        message
    }
}

fn window_rows(windows: &[Window]) -> Vec<Value> {
    windows.iter().enumerate().map(|(index, w)| json!({
        "ref": format!("w{}", w.hwnd), "index": index, "windowID": w.hwnd,
        "title": w.title, "role": "Window", "minimized": w.minimized,
        "frame": {"x": w.bounds.left, "y": w.bounds.top, "w": w.bounds.right.saturating_sub(w.bounds.left), "h": w.bounds.bottom.saturating_sub(w.bounds.top)},
    })).collect()
}
