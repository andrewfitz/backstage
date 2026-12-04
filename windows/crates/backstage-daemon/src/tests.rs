use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use backstage_backend::{
    AppTarget, Audio, Availability, Backend, BackendError, BackendMode, BackendResult,
    Cancellation, CommandRequest, Containment, LaunchCommit, LaunchOutcome, LaunchProfile,
    LaunchRequest, LaunchTier,
};
use backstage_core::settings::AutoSendTarget;
use backstage_ipc::{PROTOCOL_VERSION, Request};
use serde_json::{Value, json};

use crate::{Daemon, Output, Platform};

#[derive(Default)]
struct TestPlatform {
    lease: Option<Arc<AtomicUsize>>,
    blocked: bool,
    set_login: Option<Box<dyn Fn(bool) -> BackendResult<bool> + Send + Sync>>,
}

struct TestLease(Arc<AtomicUsize>);

impl Drop for TestLease {
    fn drop(&mut self) {
        assert_eq!(self.0.fetch_sub(1, Ordering::SeqCst), 1);
    }
}

impl Platform for TestPlatform {
    fn build(&self) -> Option<u32> {
        Some(26_100)
    }
    fn launch_lease(&self) -> BackendResult<Option<Box<dyn Send>>> {
        if self.blocked {
            return Err(BackendError::new("setup has the launch gate"));
        }
        Ok(self.lease.as_ref().map(|count| {
            assert_eq!(count.fetch_add(1, Ordering::SeqCst), 0);
            Box::new(TestLease(count.clone())) as Box<dyn Send>
        }))
    }
    fn open_visible(&self, _: &str, _: &Path) -> BackendResult<()> {
        if let Some(count) = &self.lease {
            assert_eq!(count.load(Ordering::SeqCst), 1);
        }
        Ok(())
    }
    fn set_start_at_login(&self, enabled: bool) -> BackendResult<bool> {
        match &self.set_login {
            Some(update) => update(enabled),
            None => Ok(true),
        }
    }
    fn install_driver(&self) -> BackendResult<()> {
        Ok(())
    }
    fn can_install_driver(&self) -> bool {
        false
    }
    fn auto_send_target(&self, input: &str, _: &Path, _: bool) -> BackendResult<AutoSendTarget> {
        Ok(AutoSendTarget::Exe(input.into()))
    }
}

struct Fixture {
    mode: BackendMode,
    launches: AtomicUsize,
    commit: Mutex<Option<LaunchCommit>>,
    waiting: Option<mpsc::Sender<()>>,
}

impl Fixture {
    fn new(mode: BackendMode, waiting: Option<mpsc::Sender<()>>) -> Arc<Self> {
        Arc::new(Self {
            mode,
            launches: AtomicUsize::new(0),
            commit: Mutex::new(None),
            waiting,
        })
    }
}

impl Backend for Fixture {
    fn mode(&self) -> BackendMode {
        self.mode
    }
    fn health(&self) -> Availability {
        Availability::ready()
    }

    fn assess_launch(&self, request: &LaunchRequest) -> BackendResult<LaunchProfile> {
        if self.mode == BackendMode::Display && request.target == "forwarder.exe" {
            return Err(BackendError::new("this application is known to forward").needs("isolated"));
        }
        Ok(match self.mode {
            BackendMode::Display => LaunchProfile {
                tier: LaunchTier::BestEffort,
                containment: Containment::BestEffort,
                audio: Audio::MutedAfterStart,
                audio_measurement: false,
                requires_real_input: false,
            },
            BackendMode::Isolated => LaunchProfile {
                tier: LaunchTier::Isolated,
                containment: Containment::Full,
                audio: Audio::Silent,
                audio_measurement: true,
                requires_real_input: false,
            },
        })
    }

    fn launch(
        &self,
        request: &LaunchRequest,
        _: &LaunchProfile,
        _: &dyn Cancellation,
        commit: LaunchCommit,
    ) -> BackendResult<LaunchOutcome> {
        assert!(!commit.is_published());
        *self.commit.lock().unwrap() = Some(commit);
        let ordinal = self.launches.fetch_add(1, Ordering::AcqRel);
        Ok(LaunchOutcome {
            app: AppTarget {
                pid: 100 + ordinal as u32,
                birth: 200 + ordinal as u64,
                name: request.target.clone(),
                app_id: None,
                executable: request.context.cwd.join(&request.target),
                display: (self.mode == BackendMode::Display).then_some(1),
                user_owned: false,
            },
            result: json!({"windows": [], "log": "", "dpiAwareness": "system"}),
        })
    }

    fn execute(
        &self,
        request: &CommandRequest,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        if matches!(request.command.as_str(), "status" | "doctor") {
            assert_eq!(request.argv, [request.command.as_str()]);
            let mut result = json!({"driver": {"slots": []}, "guard": {"qualified": false}});
            if request.command == "doctor" {
                result["driver"]["frameState"] = json!({
                    "state": "unavailable",
                    "reason": "The Backstage driver does not support frame diagnostics",
                });
            }
            return Ok(result);
        }
        if request.command == "wait" {
            self.waiting.as_ref().unwrap().send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                cancellation.check()?;
                thread::sleep(Duration::from_millis(5));
            }
            panic!("wait did not receive shutdown cancellation");
        }
        if request.command == "tree" && !request.argv.iter().any(|arg| arg == "--json") {
            return Ok(Value::String("[0] Window".into()));
        }
        if request.command == "close-display" {
            let mut failure = BackendError::new("display unplugged but cleanup failed");
            failure.details.insert("movedTo".into(), json!(1));
            failure.details.insert(
                "moved".into(),
                json!(
                    request
                        .targets
                        .iter()
                        .map(|target| target.pid)
                        .collect::<Vec<_>>()
                ),
            );
            return Err(failure);
        }
        Ok(json!({"ok": true, "windows": []}))
    }

    fn is_live(&self, _: &AppTarget) -> bool {
        true
    }
}

#[test]
fn doctor_dispatches_optional_frame_diagnostics_alongside_driver_status() {
    let home = tempfile::tempdir().unwrap();
    let daemon = Daemon::new(
        home.path().into(),
        false,
        Some(Fixture::new(BackendMode::Display, None)),
        None,
        Arc::new(TestPlatform::default()),
        || {},
    )
    .unwrap();

    let status = dispatch(&daemon, home.path(), &["status"]).unwrap();
    let mut doctor = dispatch(&daemon, home.path(), &["doctor"]).unwrap();
    let driver = doctor["daemon"]["driver"].as_object_mut().unwrap();
    let frames = driver.remove("frameState").unwrap();
    assert_eq!(frames["state"], "unavailable");
    assert_eq!(doctor, status);
    assert_eq!(status["daemon"]["driver"]["slots"], json!([]));
    assert_eq!(status["daemon"]["guard"]["qualified"], false);
    assert_eq!(status["ok"], true);
}

#[test]
fn launch_publishes_only_a_persisted_uncancelled_registration() {
    use backstage_core::registry::Registry;

    for cancel_after_save in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let registry_path = home.path().join("apps.json");
        let backend = Fixture::new(BackendMode::Display, None);
        let lease = Arc::new(AtomicUsize::new(0));
        let daemon = Daemon::new(
            home.path().into(),
            false,
            Some(backend.clone()),
            None,
            Arc::new(TestPlatform {
                lease: Some(lease.clone()),
                blocked: false,
                ..TestPlatform::default()
            }),
            || {},
        )
        .unwrap();
        let result = daemon.dispatch(&request(home.path(), &["launch", "editor.exe"]), &|| {
            if registry_path.is_file() {
                assert_eq!(lease.load(Ordering::SeqCst), 1);
                cancel_after_save
            } else {
                false
            }
        });
        assert_eq!(lease.load(Ordering::SeqCst), 0);
        let published = backend
            .commit
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .is_published();
        let registry = Registry::load(&registry_path).unwrap();
        assert_eq!(published, !cancel_after_save);
        assert_eq!(
            registry.list("agent-a", false).count(),
            usize::from(published)
        );
        if cancel_after_save {
            assert_eq!(result.err().unwrap().error, "command cancelled");
        } else {
            assert!(result.is_ok());
        }
    }
}

#[test]
fn setup_gate_blocks_managed_and_visible_launches_without_blocking_status() {
    let home = tempfile::tempdir().unwrap();
    let backend = Fixture::new(BackendMode::Display, None);
    let daemon = Daemon::new(
        home.path().into(),
        false,
        Some(backend.clone()),
        None,
        Arc::new(TestPlatform {
            lease: None,
            blocked: true,
            ..TestPlatform::default()
        }),
        || {},
    )
    .unwrap();
    for command in ["launch", "show"] {
        let error = dispatch(&daemon, home.path(), &[command, "editor.exe"]).unwrap_err();
        assert_eq!(error.error, "setup has the launch gate");
    }
    assert_eq!(backend.launches.load(Ordering::SeqCst), 0);
    assert_eq!(
        dispatch(&daemon, home.path(), &["status"]).unwrap()["ok"],
        true
    );
}

#[test]
fn visible_launch_holds_the_shared_lease() {
    let home = tempfile::tempdir().unwrap();
    let lease = Arc::new(AtomicUsize::new(0));
    let daemon = Daemon::new(
        home.path().into(),
        false,
        None,
        None,
        Arc::new(TestPlatform {
            lease: Some(lease.clone()),
            blocked: false,
            ..TestPlatform::default()
        }),
        || {},
    )
    .unwrap();
    assert_eq!(
        dispatch(&daemon, home.path(), &["show", "editor.exe"]).unwrap()["shown"],
        "editor.exe"
    );
    assert_eq!(lease.load(Ordering::SeqCst), 0);
}

#[test]
fn close_display_error_persists_completed_rehomes() {
    let home = tempfile::tempdir().unwrap();
    let daemon = Daemon::new(
        home.path().into(),
        false,
        Some(Fixture::new(BackendMode::Display, None)),
        None,
        Arc::new(TestPlatform::default()),
        || {},
    )
    .unwrap();
    dispatch(&daemon, home.path(), &["launch", "editor.exe"]).unwrap();
    let id = {
        let mut registry = daemon.registry().unwrap();
        let id = registry.list("agent-a", false).next().unwrap().identity;
        registry.set_display(id, Some(8)).unwrap();
        daemon.store_registry(&registry).unwrap();
        id
    };

    let failure = dispatch(&daemon, home.path(), &["close-display", "8"]).unwrap_err();
    assert_eq!(failure.error, "display unplugged but cleanup failed");
    assert_eq!(failure.details["moved"], json!([id.pid]));
    assert_eq!(
        daemon
            .registry()
            .unwrap()
            .list("agent-a", false)
            .next()
            .unwrap()
            .display,
        Some(1)
    );
    let saved = backstage_core::registry::Registry::load(&home.path().join("apps.json")).unwrap();
    assert_eq!(
        saved.list("agent-a", false).next().unwrap().display,
        Some(1)
    );
}

fn request(home: &Path, args: &[&str]) -> Request {
    Request {
        protocol: PROTOCOL_VERSION,
        argv: args.iter().map(|arg| (*arg).into()).collect(),
        cwd: home.into(),
        settings: Default::default(),
        session: "agent-a".into(),
        session_source: "BACKSTAGE_SESSION".into(),
        client_pid: std::process::id(),
        launch_env: Default::default(),
    }
}

fn dispatch(daemon: &Daemon, home: &Path, args: &[&str]) -> BackendResult<Value> {
    match daemon.dispatch(&request(home, args), &|| false)? {
        Output::Json(value) => Ok(value),
        Output::Text(_) | Output::Log { .. } => panic!("unexpected text result"),
    }
}

#[test]
fn start_at_login_rolls_back_only_an_actual_registration_change() {
    for platform_result in [
        Err(BackendError::new("Run entry conflict")),
        Ok(false),
        Ok(true),
    ] {
        let home = tempfile::tempdir().unwrap();
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let settings_path = home.path().join("settings.json");
        let require_rollback = matches!(platform_result, Ok(true));
        let daemon = Daemon::new(
            home.path().into(),
            true,
            None,
            None,
            Arc::new(TestPlatform {
                set_login: Some(Box::new({
                    let attempts = attempts.clone();
                    move |enabled| {
                        attempts.lock().unwrap().push(enabled);
                        if !enabled && platform_result.is_ok() {
                            // Block the settings file replacement after the platform call.
                            std::fs::create_dir(&settings_path).unwrap();
                        }
                        platform_result.clone()
                    }
                })),
                ..TestPlatform::default()
            }),
            || {},
        )
        .unwrap();

        assert!(dispatch(&daemon, home.path(), &["settings", "start-at-login", "off"]).is_err());
        let expected: &[bool] = if require_rollback {
            &[false, true]
        } else {
            &[false]
        };
        assert_eq!(*attempts.lock().unwrap(), expected);
    }
}

#[test]
fn auto_send_settings_describe_the_in_place_windows_behavior() {
    let home = tempfile::tempdir().unwrap();
    let daemon = Daemon::new(
        home.path().into(),
        false,
        None,
        None,
        Arc::new(TestPlatform::default()),
        || {},
    )
    .unwrap();
    let response = dispatch(
        &daemon,
        home.path(),
        &["settings", "auto-send", "add", "editor.exe"],
    )
    .unwrap();
    assert_eq!(response["autoSend"][0]["relaunch"], true);
    assert_eq!(
        response["note"],
        "Windows auto-send moves the existing window and keeps its process running."
    );
    let response = dispatch(
        &daemon,
        home.path(),
        &["settings", "auto-send", "add", "editor.exe", "--as-is"],
    )
    .unwrap();
    assert_eq!(response["autoSend"][0]["relaunch"], false);
    assert!(response.get("note").is_none());
}

#[test]
fn accessibility_tree_preserves_plain_text_and_json_output() {
    let home = tempfile::tempdir().unwrap();
    let daemon = Daemon::new(
        home.path().into(),
        false,
        Some(Fixture::new(BackendMode::Display, None)),
        None,
        Arc::new(TestPlatform::default()),
        || {},
    )
    .unwrap();
    dispatch(&daemon, home.path(), &["launch", "editor.exe"]).unwrap();
    let plain = daemon
        .dispatch(&request(home.path(), &["tree"]), &|| false)
        .unwrap();
    assert!(matches!(plain, Output::Text(text) if text == "[0] Window"));
    let json = dispatch(&daemon, home.path(), &["tree", "--json"]).unwrap();
    assert!(json.is_object());
}

#[test]
fn a_known_forwarder_starts_once_in_isolated_and_display_mode_never_starts_it() {
    let home = tempfile::tempdir().unwrap();
    let display = Fixture::new(BackendMode::Display, None);
    let isolated = Fixture::new(BackendMode::Isolated, None);
    let daemon = Daemon::new(
        home.path().into(),
        false,
        Some(display.clone()),
        Some(isolated.clone()),
        Arc::new(TestPlatform::default()),
        || {},
    )
    .unwrap();
    let result = dispatch(&daemon, home.path(), &["launch", "forwarder.exe"]).unwrap();
    assert_eq!(result["mode"], "isolated");
    assert_eq!(result["containment"], "full");
    let refused = dispatch(
        &daemon,
        home.path(),
        &["launch", "forwarder.exe", "--mode", "display"],
    )
    .unwrap_err();
    assert_eq!(refused.as_json()["needs"], "isolated");
    assert_eq!(display.launches.load(Ordering::Acquire), 0);
    assert_eq!(isolated.launches.load(Ordering::Acquire), 1);
    let mut outsider = request(home.path(), &["windows", "--pid", "100"]);
    outsider.session = "agent-b".into();
    assert!(daemon.dispatch(&outsider, &|| false).is_err());
    outsider.session = "user".into();
    assert!(daemon.dispatch(&outsider, &|| false).is_err());
}

#[test]
fn stop_all_cancels_an_active_wait_and_drains_before_releasing_apps() {
    let home = tempfile::tempdir().unwrap();
    let (waiting, ready) = mpsc::channel();
    let display = Fixture::new(BackendMode::Display, Some(waiting));
    let daemon = Arc::new(
        Daemon::new(
            home.path().into(),
            false,
            Some(display),
            None,
            Arc::new(TestPlatform::default()),
            || {},
        )
        .unwrap(),
    );
    dispatch(&daemon, home.path(), &["launch", "fixture.exe"]).unwrap();
    let command = request(home.path(), &["wait", "--role", "button"]);
    let worker_daemon = daemon.clone();
    let worker = thread::spawn(move || worker_daemon.dispatch(&command, &|| false));
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    let stopped = dispatch(&daemon, home.path(), &["stop", "--all"]).unwrap();
    assert_eq!(stopped["daemon"], "stopped");
    assert!(matches!(worker.join().unwrap(), Err(error) if error.error == "command cancelled"));
}

#[test]
fn an_idle_private_daemon_can_shut_down() {
    let home = tempfile::tempdir().unwrap();
    let daemon = Daemon::new(
        home.path().into(),
        false,
        None,
        None,
        Arc::new(TestPlatform::default()),
        || {},
    )
    .unwrap();
    let mut start = request(home.path(), &["start"]);
    start
        .settings
        .insert("BACKSTAGE_IDLE_TIMEOUT".into(), "0".into());
    assert!(daemon.dispatch(&start, &|| false).is_ok());
    daemon.maintain().unwrap();
    assert!(daemon.stopping());
}
