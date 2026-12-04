//! Production Win32 providers and their capability gates.

mod audio;
mod driver;
mod guard;

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc::SyncSender},
};

use backstage_backend::{
    Backend, BackendError, BackendResult, Cancellation, CommandRequest, OperationContext,
    ProcessIdentity, WindowIdentity,
};
use backstage_core::placement::DisplayHealth;
use backstage_ipc::StageParent;
use backstage_launch::{CooperativeHook, Monitor, Window};
use backstage_senses::{Scene, Senses};
use serde_json::{Value, json};

use super::{
    ConfiguredBackends,
    console::ConsoleObserver,
    display::{AudioScope, DisplayBackend, DisplayHost, DisplayScene, ManagedAudio},
    isolated::IsolatedBackend,
};
use crate::{error, lock_error};

use audio::AudioAdapter;
use driver::DriverAdapter;

use guard::{ActiveGuard, Qualification, UNQUALIFIED, guard_error};

pub(super) fn open(
    home: &Path,
    default_home: bool,
    stage: Option<StageParent>,
    maintenance_wake: SyncSender<()>,
) -> io::Result<ConfiguredBackends> {
    let display = open_with_qualification(home, default_home, None, maintenance_wake)?;
    let isolated = stage
        .map(IsolatedBackend::new)
        .map(|backend| Arc::new(backend) as Arc<dyn Backend>);
    Ok((Some(Arc::new(display)), isolated))
}

fn open_with_qualification(
    home: &Path,
    default_home: bool,
    qualification: Option<Qualification>,
    maintenance_wake: SyncSender<()>,
) -> io::Result<DisplayBackend> {
    let host = NativeDisplayHost {
        home: home.to_path_buf(),
        default_home,
        qualification,
        guard: Mutex::new(GuardState::default()),
        driver: Mutex::new(None),
        console: ConsoleObserver::start().map_err(error),
        audio: AudioAdapter::open(&home.join("journal").join("audio.json"), maintenance_wake),
        senses: Senses::new(home.to_path_buf()),
    };
    let hook = Arc::new(CooperativeHook::pending(home));
    DisplayBackend::new(home.to_path_buf(), Arc::new(host), Some(hook)).map_err(io::Error::other)
}

struct NativeDisplayHost {
    home: PathBuf,
    default_home: bool,
    qualification: Option<Qualification>,
    guard: Mutex<GuardState>,
    driver: Mutex<Option<Arc<DriverAdapter>>>,
    console: BackendResult<ConsoleObserver>,
    audio: BackendResult<AudioAdapter>,
    senses: Senses,
}

#[derive(Default)]
struct GuardState {
    active: Option<ActiveGuard>,
    pending_cleanup: Option<u32>,
}

impl GuardState {
    fn cleanup(&mut self, driver: &DriverAdapter) -> BackendResult<()> {
        if let Some(slot) = self.pending_cleanup {
            driver.unplug(slot)?;
            self.pending_cleanup = None;
        }
        Ok(())
    }
}

impl NativeDisplayHost {
    fn driver(&self) -> BackendResult<Arc<DriverAdapter>> {
        let mut driver = self.driver.lock().map_err(lock_error)?;
        if let Some(open) = driver.as_ref() {
            return Ok(open.clone());
        }
        // Open discovers the signed driver interface. It does not acquire a lease.
        // A failed discovery can be retried after a driver installation.
        let opened = Arc::new(DriverAdapter::open(&self.home, self.default_home, None)?);
        *driver = Some(opened.clone());
        Ok(opened)
    }

    fn qualification(&self) -> BackendResult<&Qualification> {
        self.qualification
            .as_ref()
            .filter(|proof| proof.private_session.is_live())
            .ok_or_else(|| guard_error(UNQUALIFIED))
    }

    fn check_output<T>(
        &self,
        slot: u32,
        use_output: impl FnOnce(&guard::Output) -> T,
    ) -> BackendResult<T> {
        let guard = self.guard.lock().map_err(lock_error)?;
        let active = guard
            .active
            .as_ref()
            .filter(|active| active.slot() == slot)
            .ok_or_else(|| guard_error("no guard is active for the leased output"))?;
        active
            .check(|| self.driver()?.guarded_output(slot))
            .map(use_output)
    }

    fn console_health(&self) -> BackendResult<DisplayHealth> {
        let first = self.console.as_ref().map_err(Clone::clone)?.snapshot();
        if !first.on_console || !first.real_display_on {
            return Ok(DisplayHealth {
                on_console: first.on_console,
                real_display_on: first.real_display_on,
                adapter_ready: false,
                conflicting_layout: false,
            });
        }
        let mut health = self.driver()?.health()?;
        let last = self.console.as_ref().map_err(Clone::clone)?.snapshot();
        health.on_console &= last.on_console;
        health.real_display_on &=
            last.real_display_on && last.session_display_on && first.generation == last.generation;
        Ok(health)
    }
}

impl DisplayHost for NativeDisplayHost {
    fn health(&self) -> BackendResult<DisplayHealth> {
        let mut guard = self.guard.lock().map_err(lock_error)?;
        if guard.pending_cleanup.is_some() {
            guard.cleanup(self.driver()?.as_ref())?;
        }
        self.qualification()?;
        let checked = self.console_health().and_then(|health| {
            if health.allows_pixels()
                && let Some(active) = guard.active.as_ref()
            {
                active.check(|| self.driver()?.guarded_output(active.slot()))?;
            }
            Ok(health)
        });
        if !checked.as_ref().is_ok_and(|health| health.allows_pixels())
            && let Some(active) = guard.active.as_ref()
        {
            active.revoke();
        }
        checked
    }

    fn window_placement_ready(&self) -> BackendResult<()> {
        self.qualification()?;
        Err(guard_error(
            "native guard window placement and re-arming have not been qualified",
        ))
    }

    fn console_version(&self) -> u64 {
        self.console
            .as_ref()
            .map_or(0, |console| console.snapshot().generation)
    }

    fn primary_slot(&self) -> u32 {
        self.driver()
            .map_or(if self.default_home { 1 } else { 2 }, |driver| {
                driver.primary_slot()
            })
    }

    fn available_slots(&self) -> BackendResult<Vec<u32>> {
        self.driver()?.available_slots()
    }

    fn monitor(&self, slot: u32) -> BackendResult<Monitor> {
        self.check_output(slot, |output| output.bounds)
    }

    fn display_version(&self, slot: u32) -> BackendResult<(u64, u64)> {
        let console = self.console.as_ref().map_err(Clone::clone)?;
        self.check_output(slot, |output| {
            (output.epoch, console.snapshot().topology_generation)
        })
    }

    fn user_monitor(&self) -> BackendResult<Monitor> {
        self.driver()?.user_monitor()
    }

    fn physical_monitor_of(&self, window: &Window) -> BackendResult<Option<Monitor>> {
        self.driver()?.physical_monitor_of(window)
    }

    fn plug(&self, slot: u32, context: &OperationContext) -> BackendResult<Monitor> {
        let proof = self.qualification()?;
        if slot != proof.slot {
            return Err(guard_error(
                "only one qualified hidden output can be leased",
            ));
        }
        let mut current = self.guard.lock().map_err(lock_error)?;
        let driver = self.driver()?;
        current.cleanup(&driver)?;
        if let Some(active) = current.active.as_ref() {
            return active
                .check(|| driver.guarded_output(slot))
                .map(|output| output.bounds);
        }
        if !self.console_health()?.allows_pixels() {
            return Err(BackendError::new("console display is unavailable").needs("display"));
        }

        let console = self.console.as_ref().map_err(Clone::clone)?;
        let before = console.snapshot();
        proof.check_console(console, before)?;
        let monitor = driver.plug(slot, context)?;
        let started = (|| {
            let after = console.snapshot();
            if !after.on_console || before.generation != after.generation {
                return Err(guard_error(
                    "console changed while plugging the guarded output",
                ));
            }
            let output = driver.guarded_output(slot)?;
            if output.bounds != monitor {
                return Err(guard_error(
                    "the leased output changed before guard startup",
                ));
            }
            ActiveGuard::start(proof, console, after, output, || {
                driver.guarded_output(slot)
            })
        })();
        match started {
            Ok(active) => {
                current.active = Some(active);
                Ok(monitor)
            }
            Err(failure) => {
                current.pending_cleanup = Some(slot);
                match current.cleanup(&driver) {
                    Ok(()) => Err(failure),
                    Err(cleanup) => Err(guard_error(format!(
                        "{}. Guarded output cleanup also failed ({})",
                        failure.error, cleanup.error
                    ))),
                }
            }
        }
    }

    fn unplug(&self, slot: u32) -> BackendResult<()> {
        let mut guard = self.guard.lock().map_err(lock_error)?;
        // Dropping the scope revokes the shared lease before joining the actor.
        if guard
            .active
            .as_ref()
            .is_some_and(|active| active.slot() == slot)
        {
            drop(guard.active.take());
            guard.pending_cleanup = Some(slot);
        }
        let driver = self.driver()?;
        if guard.pending_cleanup == Some(slot) {
            return guard.cleanup(&driver);
        }
        driver.unplug(slot)
    }

    fn diagnostics(&self, include_frames: bool) -> BackendResult<Value> {
        let mut driver = self
            .driver()
            .and_then(|driver| driver.diagnostics())
            .unwrap_or_else(|error| json!({"driver": {"error": error.error}}));
        if include_frames {
            driver["driver"]["frameState"] = match self.driver() {
                Ok(driver) => driver.frame_diagnostics().map_or_else(
                    |error| json!({"state": "error", "reason": error.error}),
                    |frames| json!(frames),
                ),
                Err(error) => json!({"state": "unavailable", "reason": error.error}),
            };
        }
        let console = self.console.as_ref().map_or_else(
            |error| json!({"error": error.error}),
            |observer| {
                let observed = observer.snapshot();
                json!({
                    "activeUnlockedConsole": observed.on_console,
                    "consoleDisplayOn": observed.real_display_on,
                    "sessionDisplayOn": observed.session_display_on,
                })
            },
        );
        let audio = self.audio.as_ref().map_or_else(
            |error| json!({"workerAvailable": false, "error": error.error}),
            |_| json!({"workerAvailable": true, "measurement": false}),
        );
        let mut result = driver.as_object().cloned().unwrap_or_default();
        result.insert("console".into(), console);
        result.insert("audioProvider".into(), audio);
        result.insert("cooperativeHook".into(), json!({"qualified": false}));
        result.insert(
            "guard".into(),
            json!({"qualified": false, "reason": UNQUALIFIED}),
        );
        Ok(Value::Object(result))
    }

    fn execute(
        &self,
        request: &CommandRequest,
        scene: &DisplayScene,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        self.window_placement_ready()?;
        let authority = scene.authority.clone();
        let snapshot = scene.authority.clone();
        self.senses.execute(
            request,
            &Scene {
                monitor: Monitor {
                    left: scene.bounds.left,
                    top: scene.bounds.top,
                    right: scene.bounds.right,
                    bottom: scene.bounds.bottom,
                },
                windows: scene.windows.clone(),
                in_scope: Arc::new(move |window| {
                    authority
                        .check_window(WindowIdentity {
                            hwnd: window.hwnd as u64,
                            process: ProcessIdentity {
                                pid: window.pid,
                                birth: window.birth,
                            },
                        })
                        .is_ok()
                }),
                snapshot_valid: Arc::new(move || snapshot.check_snapshot().is_ok()),
                refresh: scene.refresh.clone(),
            },
            cancellation,
        )
    }

    fn audio_available(&self) -> bool {
        self.audio.is_ok()
    }

    fn audio_measurement_available(&self) -> bool {
        false
    }

    fn mute(&self, scope: AudioScope) -> BackendResult<Box<dyn ManagedAudio>> {
        self.audio.as_ref().map_err(Clone::clone)?.attach(scope)
    }
}
