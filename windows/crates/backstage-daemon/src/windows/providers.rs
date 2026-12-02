//! Production Win32 providers and their capability gates.

mod audio;
mod driver;

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use backstage_backend::{
    BackendError, BackendResult, Cancellation, CommandRequest, OperationContext, ProcessIdentity,
    WindowIdentity,
};
use backstage_core::placement::DisplayHealth;
use backstage_launch::{CooperativeHook, Monitor, Window};
use backstage_senses::{Scene, Senses};
use serde_json::{Value, json};

use super::{
    ConfiguredBackends,
    console::ConsoleObserver,
    display::{AudioScope, DisplayBackend, DisplayHost, DisplayScene, ManagedAudio},
};
use crate::{error, lock_error};

use audio::AudioAdapter;
use driver::DriverAdapter;

const GUARD_REASON: &str = "the native cursor and focus guard has not been qualified";

pub(super) fn open(home: &Path, default_home: bool) -> io::Result<ConfiguredBackends> {
    let host = NativeDisplayHost {
        home: home.to_path_buf(),
        default_home,
        driver: Mutex::new(None),
        console: ConsoleObserver::start().map_err(error),
        audio: AudioAdapter::open(&home.join("journal").join("audio.json")),
        senses: Senses::new(home.to_path_buf()),
    };
    let hook = Arc::new(CooperativeHook::pending(home));
    let display = DisplayBackend::new(home.to_path_buf(), Arc::new(host), Some(hook))
        .map_err(io::Error::other)?;
    Ok((Some(Arc::new(display)), None))
}

struct NativeDisplayHost {
    home: PathBuf,
    default_home: bool,
    driver: Mutex<Option<Arc<DriverAdapter>>>,
    console: BackendResult<ConsoleObserver>,
    audio: BackendResult<AudioAdapter>,
    senses: Senses,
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
}

fn require_qualified_guard() -> BackendResult<()> {
    Err(BackendError::new(GUARD_REASON).needs("guard"))
}

impl DisplayHost for NativeDisplayHost {
    fn health(&self) -> BackendResult<DisplayHealth> {
        require_qualified_guard()?;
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
        health.real_display_on &= last.real_display_on && first.generation == last.generation;
        Ok(health)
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
        self.driver()?.monitor(slot)
    }

    fn display_version(&self, slot: u32) -> BackendResult<(u64, u64)> {
        let console = self.console.as_ref().map_err(Clone::clone)?;
        Ok((
            self.driver()?.lease_epoch(slot)?,
            console.snapshot().topology_generation,
        ))
    }

    fn user_monitor(&self) -> BackendResult<Monitor> {
        self.driver()?.user_monitor()
    }

    fn physical_monitor_of(&self, window: &Window) -> BackendResult<Option<Monitor>> {
        self.driver()?.physical_monitor_of(window)
    }

    fn plug(&self, slot: u32, context: &OperationContext) -> BackendResult<Monitor> {
        if !self.health()?.allows_pixels() {
            return Err(BackendError::new("console display is unavailable").needs("display"));
        }
        self.driver()?.plug(slot, context)
    }

    fn unplug(&self, slot: u32) -> BackendResult<()> {
        self.driver()?.unplug(slot)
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
            json!({"qualified": false, "reason": GUARD_REASON}),
        );
        Ok(Value::Object(result))
    }

    fn execute(
        &self,
        request: &CommandRequest,
        scene: &DisplayScene,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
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
