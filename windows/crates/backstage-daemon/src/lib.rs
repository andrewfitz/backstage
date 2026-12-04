//! The per-user Backstage daemon and its command dispatcher.

mod commands;
#[cfg(any(windows, test))]
mod guard_check;
pub mod parity;
mod settings;
#[cfg(test)]
mod tests;

#[cfg(windows)]
pub mod windows;

use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use backstage_backend::{
    AppTarget, Availability, Backend, BackendError, BackendMode, BackendResult, Cancellation,
    CommandRequest,
    tray::{TrayAction, TrayApp, TrayController, TraySnapshot, TrayWindow},
};
use backstage_core::{
    args::Args,
    registry::{AppOwner, AppTarget as RegistryTarget, ManagedApp, Registry},
    session::ProcessIdentity,
    settings::{AutoSendTarget, Settings},
};
use backstage_ipc::Request;
use serde_json::{Value, json};

pub trait Platform: Send + Sync {
    fn build(&self) -> Option<u32>;
    fn missing_isolated_reason(&self, _default_home: bool) -> Option<&'static str> {
        None
    }
    fn launch_lease(&self) -> BackendResult<Option<Box<dyn Send>>>;
    fn open_visible(&self, target: &str, cwd: &Path) -> BackendResult<()>;
    fn set_start_at_login(&self, enabled: bool) -> BackendResult<bool>;
    fn install_driver(&self) -> BackendResult<()>;
    fn can_install_driver(&self) -> bool;
    fn auto_send_target(
        &self,
        input: &str,
        cwd: &Path,
        confirmed: bool,
    ) -> BackendResult<AutoSendTarget>;
}

pub struct Daemon {
    home: PathBuf,
    default_home: bool,
    registry: Mutex<RegistryState>,
    backends: [Option<Arc<dyn Backend>>; 2],
    platform: Arc<dyn Platform>,
    lifecycle: RwLock<()>,
    mutation: Mutex<()>,
    draining: AtomicBool,
    stopping: AtomicBool,
    tray_enabled: AtomicBool,
    idle: Mutex<IdleClock>,
    shutdown: Box<dyn Fn() + Send + Sync>,
}

pub enum Output {
    Json(Value),
    Text(String),
    Log { path: PathBuf, lines: u64 },
}

struct RegistryState {
    apps: Registry,
    dirty: bool,
}

struct IdleClock {
    since: Instant,
    timeout: Duration,
}

impl Daemon {
    pub fn new(
        home: PathBuf,
        default_home: bool,
        display: Option<Arc<dyn Backend>>,
        isolated: Option<Arc<dyn Backend>>,
        platform: Arc<dyn Platform>,
        shutdown: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let registry = Registry::load(&home.join("apps.json"))?;
        Ok(Self {
            home,
            default_home,
            registry: Mutex::new(RegistryState {
                apps: registry,
                dirty: false,
            }),
            backends: [display, isolated],
            platform,
            lifecycle: RwLock::new(()),
            mutation: Mutex::new(()),
            draining: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            tray_enabled: AtomicBool::new(
                std::env::var("BACKSTAGE_TRAY").ok().as_deref() != Some("off"),
            ),
            idle: Mutex::new(IdleClock {
                since: Instant::now(),
                timeout: Duration::from_secs(1800),
            }),
            shutdown: Box::new(shutdown),
        })
    }

    pub fn dispatch(
        &self,
        request: &Request,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Output> {
        request.validate().map_err(error)?;
        if matches!(request.session.as_str(), "user" | "legacy") {
            return Err(BackendError::new("the Backstage session name is reserved"));
        }
        let args = Args::parse(&request.argv).map_err(error)?;
        cancellation.check()?;
        if matches!(args.command.as_str(), "start" | "launch")
            && request.settings.get("BACKSTAGE_TRAY").map(String::as_str) == Some("off")
        {
            self.tray_enabled.store(false, Ordering::Release);
        }
        if args.command == "stop" {
            return self.stop(&request.session, args.has("all"), cancellation);
        }
        let cancellation = || cancellation.is_cancelled() || self.draining.load(Ordering::Acquire);
        cancellation.check()?;
        let _lease = self.lifecycle.read().map_err(lock_error)?;
        self.check_running()?;
        {
            let mut idle = self.idle.lock().map_err(lock_error)?;
            if matches!(args.command.as_str(), "start" | "launch")
                && let Some(raw) = request.settings.get("BACKSTAGE_IDLE_TIMEOUT")
            {
                idle.timeout = raw
                    .parse::<f64>()
                    .ok()
                    .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
                    .ok_or_else(|| {
                        BackendError::new(
                            "BACKSTAGE_IDLE_TIMEOUT must be a finite nonnegative number of seconds",
                        )
                    })?;
            }
            idle.since = Instant::now();
        }
        self.dispatch_running(&args, request, &cancellation)
    }

    pub fn maintain(&self) -> BackendResult<()> {
        let _lease = self.lifecycle.read().map_err(lock_error)?;
        self.check_running()?;
        let mut first_error = None;
        for backend in self.backends.iter().flatten() {
            if let Err(failure) = backend.maintain() {
                first_error.get_or_insert(failure);
            }
        }
        let _mutation = self.mutation.lock().map_err(lock_error)?;
        for backend in self.backends.iter().flatten() {
            for adoption in backend.drain_adoptions()? {
                if let Err(failure) = self.record_adoption(backend.mode(), adoption) {
                    first_error.get_or_insert(failure);
                }
            }
        }
        self.prune()?;
        drop(_mutation);
        drop(_lease);
        self.stop_if_idle()?;
        first_error.map_or(Ok(()), Err)
    }

    pub fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    fn check_running(&self) -> BackendResult<()> {
        if self.stopping() || self.draining.load(Ordering::Acquire) {
            Err(BackendError::new("Backstage is shutting down"))
        } else {
            Ok(())
        }
    }

    fn stop_if_idle(&self) -> BackendResult<()> {
        let has_apps = self.registry()?.apps.list("", true).next().is_some();
        let keep_tray = self.tray_enabled.load(Ordering::Acquire)
            && self.load_settings()?.keep_in_tray(self.default_home);
        {
            let mut idle = self.idle.lock().map_err(lock_error)?;
            if has_apps || keep_tray {
                idle.since = Instant::now();
                return Ok(());
            }
            if idle.since.elapsed() < idle.timeout {
                return Ok(());
            }
        }
        let Ok(_exclusive) = self.lifecycle.try_write() else {
            return Ok(());
        };
        self.check_running()?;
        let idle = self.idle.lock().map_err(lock_error)?;
        // A command could have run between the preliminary check and the write lease.
        if idle.since.elapsed() < idle.timeout
            || self.registry()?.apps.list("", true).next().is_some()
            || (self.tray_enabled.load(Ordering::Acquire)
                && self.load_settings()?.keep_in_tray(self.default_home))
        {
            return Ok(());
        }
        for backend in self.backends.iter().flatten() {
            backend.shutdown()?;
        }
        self.stopping.store(true, Ordering::Release);
        (self.shutdown)();
        Ok(())
    }

    fn backend(&self, mode: BackendMode) -> Option<&dyn Backend> {
        self.backends[match mode {
            BackendMode::Display => 0,
            BackendMode::Isolated => 1,
        }]
        .as_deref()
        .filter(|backend| backend.mode() == mode)
    }

    fn backend_required(&self, mode: BackendMode) -> BackendResult<&dyn Backend> {
        self.backend(mode).ok_or_else(|| {
            let reason = if mode == BackendMode::Isolated {
                self.platform.missing_isolated_reason(self.default_home)
            } else {
                None
            };
            BackendError::new(
                reason.map_or_else(|| format!("{mode} mode is unavailable"), str::to_owned),
            )
            .needs(mode.as_str())
        })
    }

    fn support(&self, mode: BackendMode) -> Availability {
        self.backend(mode).map_or_else(
            || {
                if mode == BackendMode::Isolated {
                    if let Some(reason) = self.platform.missing_isolated_reason(self.default_home) {
                        return Availability::unavailable(reason);
                    }
                }
                Availability::unavailable(format!("{mode} backend is unavailable"))
            },
            Backend::health,
        )
    }

    fn registry(&self) -> BackendResult<MutexGuard<'_, RegistryState>> {
        self.registry.lock().map_err(lock_error)
    }

    fn store_registry(&self, registry: &Registry) -> BackendResult<()> {
        registry.save(&self.home.join("apps.json")).map_err(error)
    }

    fn prune(&self) -> BackendResult<()> {
        let mut registry = self.registry()?;
        let mut current = registry.apps.clone();
        current.retain(|app| {
            self.backend(app.mode)
                .is_some_and(|backend| backend.is_live(&target(app)))
        });
        if current != registry.apps {
            self.store_registry(&current)?;
            registry.apps = current;
            registry.dirty = false;
        }
        self.flush_registry(&mut registry)
    }

    fn select(&self, session: &str, args: &Args) -> BackendResult<ManagedApp> {
        let selector = if let Some(pid) = args.int("pid") {
            RegistryTarget::Pid(u32::try_from(pid).map_err(error)?)
        } else if let Some(app) = args.opt("app") {
            RegistryTarget::App(app)
        } else {
            RegistryTarget::Default
        };
        self.registry()?
            .apps
            .select(session, selector)
            .cloned()
            .map_err(error)
    }

    fn flush_registry(&self, registry: &mut RegistryState) -> BackendResult<()> {
        if registry.dirty {
            self.store_registry(&registry.apps)?;
            registry.dirty = false;
        }
        Ok(())
    }

    fn reconcile_registry(
        &self,
        update: impl FnOnce(&mut Registry) -> BackendResult<()>,
    ) -> BackendResult<Option<BackendError>> {
        let mut registry = self.registry()?;
        let mut current = registry.apps.clone();
        update(&mut current)?;
        if current != registry.apps {
            // The backend already changed the app. Keep the live state even if the
            // disk is unavailable, and retry the save before the next command.
            registry.apps = current;
            registry.dirty = true;
        }
        Ok(self.flush_registry(&mut registry).err())
    }

    fn remove(&self, identity: ProcessIdentity) -> BackendResult<Option<BackendError>> {
        self.reconcile_registry(|registry| {
            registry.remove(identity);
            Ok(())
        })
    }

    fn settings_path(&self) -> PathBuf {
        self.home.join("settings.json")
    }

    fn load_settings(&self) -> BackendResult<Settings> {
        Settings::load(&self.settings_path()).map_err(error)
    }

    fn execute(
        &self,
        mode: BackendMode,
        request: CommandRequest,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        self.backend_required(mode)?.execute(&request, cancellation)
    }
}

impl TrayController for Daemon {
    fn snapshot(&self) -> BackendResult<TraySnapshot> {
        self.prune()?;
        let apps = self
            .registry()?
            .apps
            .list("", true)
            .map(|app| TrayApp {
                target: target(app),
                mode: app.mode,
                session: app.owner.as_str().into(),
            })
            .collect();
        let settings = self.load_settings()?;
        let tray_enabled = self.tray_enabled.load(Ordering::Acquire);
        let keep_in_tray = tray_enabled && settings.keep_in_tray(self.default_home);
        Ok(TraySnapshot {
            apps,
            settings,
            display: self.support(BackendMode::Display),
            isolated: self.support(BackendMode::Isolated),
            keep_in_tray,
            can_install_display_driver: self.platform.can_install_driver(),
            default_home: self.default_home,
            tray_enabled,
        })
    }

    fn perform(&self, action: TrayAction) -> BackendResult<Value> {
        self.tray_action(action)
    }

    fn preview_windows(&self, pid: u32, birth: u64) -> BackendResult<Vec<TrayWindow>> {
        let app = self
            .registry()?
            .apps
            .list("", true)
            .find(|app| app.identity == (ProcessIdentity { pid, birth }))
            .cloned()
            .ok_or_else(|| BackendError::new("the selected app is no longer managed"))?;
        self.backend_required(app.mode)?
            .preview_windows(&target(&app))
    }

    fn should_exit(&self) -> bool {
        self.stopping()
    }
}

fn target(app: &ManagedApp) -> AppTarget {
    AppTarget {
        pid: app.identity.pid,
        birth: app.identity.birth,
        name: app.name.clone(),
        app_id: app.app_id.clone(),
        executable: app.exe.clone(),
        display: app.display,
        user_owned: app.owner == AppOwner::User,
    }
}

fn error(error: impl std::fmt::Display) -> BackendError {
    BackendError::new(error.to_string())
}

fn lock_error<T>(_: std::sync::PoisonError<T>) -> BackendError {
    BackendError::new("Backstage state lock was poisoned")
}

fn result_ok(result: &Value) -> bool {
    result.get("ok").and_then(Value::as_bool) != Some(false)
}

fn ok() -> Value {
    json!({"ok": true})
}
