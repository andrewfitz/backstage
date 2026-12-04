use std::{
    path::Path,
    sync::{
        TryLockError,
        atomic::{AtomicBool, Ordering},
    },
};

use backstage_backend::{
    Adoption, AppTarget, Audio, BackendError, BackendMode, BackendResult, Cancellation,
    CommandRequest, DisplayRequest, LaunchRequest, OperationContext, Strictness, select_backend,
    tray::{TrayAction, TrayWindow},
};
use backstage_core::{
    args::Args,
    registry::{AppOwner, ManagedApp},
    session::ProcessIdentity,
};
use backstage_ipc::Request;
use serde_json::{Value, json};

use crate::{Daemon, Output, error, lock_error, ok, result_ok, target};

impl Daemon {
    pub(crate) fn dispatch_running(
        &self,
        args: &Args,
        request: &Request,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Output> {
        let context = OperationContext {
            session: request.session.clone(),
            cwd: request.cwd.clone(),
            settings: request.settings.clone(),
        };
        let session = &request.session;
        self.prune()?;
        let result = match args.command.as_str() {
            "start" => json!({"ok": true, "pid": std::process::id()}),
            "status" | "doctor" => self.status(request, args.command == "doctor")?,
            "settings" => self.settings_command(args, &request.cwd)?,
            "list" => self.list(args, context, cancellation)?,
            "launch" => self.launch(args, request, context, cancellation)?,
            "show" if args.pos(0).is_some() => {
                let _lease = self.platform.launch_lease()?;
                let shown = args.pos(0).expect("show target was checked");
                if let Some(backend) = self.backend(BackendMode::Display) {
                    backend.exempt_visible_launch(shown, &request.cwd)?;
                }
                self.platform.open_visible(shown, &request.cwd)?;
                json!({"ok": true, "shown": shown})
            }
            "close-display" | "recover" => {
                let _mutation = self.mutation.lock().map_err(lock_error)?;
                let mode = BackendMode::Display;
                let display = (args.command == "close-display")
                    .then(|| args.pos(0).and_then(|slot| slot.parse().ok()))
                    .flatten();
                let targets: Vec<_> = self
                    .registry()?
                    .list(session, true)
                    .filter(|app| {
                        app.mode == mode && display.is_none_or(|slot| app.display == Some(slot))
                    })
                    .map(target)
                    .collect();
                let mut result = self.execute(
                    mode,
                    CommandRequest {
                        context,
                        command: args.command.clone(),
                        argv: request.argv.clone(),
                        targets: targets.clone(),
                        display,
                    },
                    cancellation,
                );
                if args.command == "close-display" {
                    match &mut result {
                        Ok(result) if result_ok(result) => self.record_rehomes(&targets, result)?,
                        Err(failure) => {
                            if let Err(registry) = self.record_rehomes(&targets, &failure.as_json())
                            {
                                failure
                                    .details
                                    .insert("registryError".into(), json!(registry.error));
                            }
                        }
                        Ok(_) => {}
                    }
                }
                result?
            }
            "screenshot" if args.has("full") => {
                self.full_screenshot(args, request, context, cancellation)?
            }
            "logs" => {
                let app = self.select(session, args)?;
                return app
                    .log
                    .map(|path| Output::Log {
                        path,
                        lines: args.int("lines").unwrap_or(100).max(0) as u64,
                    })
                    .ok_or_else(|| {
                        BackendError::new(format!("no log for pid {}", app.identity.pid))
                    });
            }
            "quit" | "show" | "windows" | "window" | "move" | "screenshot" | "tree" | "find"
            | "wait" | "press" | "set" | "focus" | "action" | "menu" | "click" | "type" | "key"
            | "scroll" | "drag" | "hover" | "audio" => {
                let app = self.select(session, args)?;
                self.app_command(&app, args, request.argv.clone(), context, cancellation)?
            }
            _ => return Err(BackendError::new("command cannot run in the daemon")),
        };
        match result {
            Value::String(text) if args.command == "tree" && !args.has("json") => {
                Ok(Output::Text(text))
            }
            result => Ok(Output::Json(result)),
        }
    }

    fn status(&self, request: &Request, doctor: bool) -> BackendResult<Value> {
        let settings = self.load_settings()?;
        let managed = self
            .registry()?
            .list("", true)
            .map(summary)
            .collect::<Vec<_>>();
        let display = self.support(BackendMode::Display);
        let isolated = self.support(BackendMode::Isolated);
        let mut daemon = json!({"pid": std::process::id()});
        if let Some(backend) = self.backend(BackendMode::Display) {
            let context = OperationContext {
                session: request.session.clone(),
                ..Default::default()
            };
            let command = if doctor { "doctor" } else { "status" };
            if let Ok(Value::Object(fields)) = backend.execute(
                &backstage_backend::CommandRequest {
                    context,
                    command: command.into(),
                    argv: vec![command.into()],
                    targets: vec![],
                    display: None,
                },
                &|| false,
            ) {
                daemon
                    .as_object_mut()
                    .expect("daemon status is an object")
                    .extend(fields);
            }
        }
        let build = self.platform.build();
        let mut result = json!({
            "ok": true,
            "home": self.home,
            "version": env!("CARGO_PKG_VERSION"),
            "daemon": daemon,
            "session": {"id": request.session, "from": request.session_source},
            "managedApps": managed,
            "settings": self.settings_values(&settings),
            "mode": settings.mode,
            "driver": display,
            "isolated": isolated,
            "elevated": false,
            "windowsBuild": build,
        });
        if doctor {
            let mut problems = Vec::new();
            if !build.is_some_and(|build| build >= backstage_win::MINIMUM_WINDOWS_BUILD) {
                problems.push("Windows 11 24H2 or later is required".into());
            }
            if !display.available && !isolated.available {
                problems.extend(display.reason);
                problems.extend(isolated.reason);
            }
            if !problems.is_empty() {
                result["ok"] = json!(false);
                result["problems"] = json!(problems);
            }
        }
        Ok(result)
    }

    fn list(
        &self,
        args: &Args,
        context: OperationContext,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        let registry = self.registry()?.clone();
        let all = args.has("all");
        let mut apps = Vec::new();
        for app in registry.list(&context.session, all) {
            cancellation.check()?;
            let windows = self
                .execute(
                    app.mode,
                    CommandRequest {
                        context: context.clone(),
                        command: "windows".into(),
                        argv: vec!["windows".into()],
                        targets: vec![target(app)],
                        display: app.display,
                    },
                    cancellation,
                )
                .ok()
                .and_then(|mut result| result.get_mut("windows").map(Value::take))
                .unwrap_or_else(|| json!([]));
            let mut item = summary(app);
            item["path"] = json!(app.exe);
            item["windows"] = windows;
            item["audio"] = json!(app.audio.as_deref().unwrap_or("unsupported"));
            item["mode"] = json!(app.mode);
            if let Some(display) = app.display {
                item["display"] = json!(display);
            }
            if let Some(log) = &app.log {
                item["log"] = json!(log);
            }
            if let Some(app_id) = &app.app_id {
                item["appId"] = json!(app_id);
            }
            apps.push(item);
        }
        let mut result = json!({"session": context.session, "apps": apps});
        if !all {
            let user = registry
                .list("", true)
                .filter(|app| app.owner == AppOwner::User)
                .map(|app| json!({"pid": app.identity.pid, "name": app.name}))
                .collect::<Vec<_>>();
            if !user.is_empty() {
                result["sentByUser"] = json!(user);
                result["note"] = json!(
                    "use an app the user sent backstage only if they asked you to, with an explicit --pid"
                );
            }
        }
        Ok(result)
    }

    fn launch(
        &self,
        args: &Args,
        wire: &Request,
        context: OperationContext,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        let _mutation = self.mutation.lock().map_err(lock_error)?;
        let settings = self.load_settings()?;
        let mode = settings
            .mode
            .resolve(
                args.opt("mode"),
                wire.settings.get("BACKSTAGE_MODE").map(String::as_str),
            )
            .map_err(error)?;
        let strictness = if args.opt("strict") == Some("windows") {
            Strictness::Windows
        } else if args.has("strict") || args.opt("strict").is_some() {
            Strictness::Full
        } else {
            Strictness::BestEffort
        };
        let display = args
            .opt("display")
            .map(|display| {
                if display == "new" {
                    Ok(DisplayRequest::New)
                } else {
                    display.parse().map(DisplayRequest::Existing).map_err(error)
                }
            })
            .transpose()?;
        let request = LaunchRequest {
            target: args
                .pos(0)
                .ok_or_else(|| BackendError::new("launch needs a target"))?
                .into(),
            args: args.passthrough.clone(),
            open: args.multi("open").to_vec(),
            environment: wire.launch_env.clone(),
            explicit_environment: args
                .multi("env")
                .iter()
                .filter_map(|entry| entry.split_once('='))
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
            project_root: project_root(&wire.cwd),
            context,
            mode,
            display,
            strictness,
            measure_audio: args.has("audio"),
            inaudible: args.has("inaudible"),
            hook_dll: settings.hook_dll && !args.has("no-hook"),
            taskbar: args.has("taskbar"),
            deadline_millis: args
                .double("timeout")
                .map(|seconds| (seconds * 1000.0) as u64),
        };
        let _lease = self.platform.launch_lease()?;
        let selected = select_backend(
            &request,
            self.backend(BackendMode::Display),
            self.backend(BackendMode::Isolated),
        )?;
        cancellation.check()?;
        let backend = self.backend_required(selected.mode)?;
        let (commit, publish) = backstage_backend::LaunchCommit::pending();
        let outcome = backend.launch(&request, &selected.profile, cancellation, commit)?;
        let mut fields = outcome.result.as_object().cloned().unwrap_or_default();
        let app = outcome.app;
        let audio = str_enum(&selected.profile.audio);
        let tier = str_enum(&selected.profile.tier);
        let containment = str_enum(&selected.profile.containment);
        let record = ManagedApp {
            identity: ProcessIdentity {
                pid: app.pid,
                birth: app.birth,
            },
            owner: AppOwner::Agent(wire.session.clone()),
            name: app.name.clone(),
            app_id: app.app_id.clone(),
            exe: app.executable.clone(),
            display: app.display,
            mode: selected.mode,
            tier: Some(tier.clone()),
            containment: Some(containment.clone()),
            audio: Some(audio.clone()),
            log: fields
                .get("log")
                .and_then(Value::as_str)
                .filter(|path| !path.is_empty())
                .map(Into::into),
        };
        let id = record.identity;
        let mut persisted = false;
        let registration = cancellation.check().and_then(|()| {
            self.insert(record)?;
            persisted = true;
            cancellation.check()?;
            publish();
            Ok(())
        });
        if let Err(failure) = registration {
            let cleanup = self.execute(
                selected.mode,
                CommandRequest {
                    context: request.context,
                    command: "quit".into(),
                    argv: vec!["quit".into(), "--force".into()],
                    targets: vec![app],
                    display: None,
                },
                &|| false,
            );
            return match cleanup {
                Ok(result) if result_ok(&result) => {
                    if persisted {
                        self.remove(id)?;
                    }
                    Err(failure)
                }
                _ => Err(BackendError::new(format!(
                    "{failure}. The backend could not clean up its launch"
                ))),
            };
        }
        fields.extend([
            ("pid".into(), json!(app.pid)),
            ("name".into(), json!(app.name)),
            ("path".into(), json!(app.executable)),
            ("audio".into(), json!(audio)),
            ("mode".into(), json!(selected.mode)),
            ("modeReason".into(), json!(selected.reason)),
            ("launchTier".into(), json!(tier)),
            ("containment".into(), json!(containment)),
        ]);
        fields.entry("windows").or_insert_with(|| json!([]));
        fields.entry("log").or_insert_with(|| json!(""));
        fields
            .entry("dpiAwareness")
            .or_insert_with(|| json!("unknown"));
        fields
            .entry("capabilities")
            .or_insert_with(|| json!({"audioMeasurement": selected.profile.audio_measurement}));
        if let Some(display) = app.display {
            fields.insert("display".into(), json!(display));
        }
        if let Some(app_id) = app.app_id {
            fields.insert("appId".into(), json!(app_id));
        }
        Ok(Value::Object(fields))
    }

    fn insert(&self, record: ManagedApp) -> BackendResult<()> {
        let mut registry = self.registry()?;
        let mut next = registry.clone();
        next.insert(record).map_err(error)?;
        self.store_registry(&next)?;
        *registry = next;
        Ok(())
    }

    fn record_rehomes(&self, targets: &[AppTarget], result: &Value) -> BackendResult<()> {
        let Some(moved) = result["moved"].as_array().filter(|pids| !pids.is_empty()) else {
            return Ok(());
        };
        let slot = result["movedTo"]
            .as_u64()
            .and_then(|slot| u32::try_from(slot).ok())
            .ok_or_else(|| BackendError::new("backend did not report the destination display"))?;
        let mut registry = self.registry()?;
        for app in targets.iter().filter(|target| {
            moved
                .iter()
                .any(|pid| pid.as_u64() == Some(u64::from(target.pid)))
        }) {
            registry
                .set_display(
                    ProcessIdentity {
                        pid: app.pid,
                        birth: app.birth,
                    },
                    Some(slot),
                )
                .map_err(error)?;
        }
        self.store_registry(&registry)
    }

    pub(crate) fn record_adoption(
        &self,
        mode: BackendMode,
        adoption: Adoption,
    ) -> BackendResult<()> {
        let app = adoption.app;
        let record = ManagedApp {
            identity: ProcessIdentity {
                pid: app.pid,
                birth: app.birth,
            },
            owner: AppOwner::User,
            name: app.name.clone(),
            app_id: app.app_id.clone(),
            exe: app.executable.clone(),
            display: app.display,
            mode,
            tier: None,
            containment: None,
            audio: Some(str_enum(&adoption.audio)),
            log: None,
        };
        if let Err(failure) = self.insert(record) {
            let context = OperationContext {
                session: "user".into(),
                ..Default::default()
            };
            let cleanup = self.execute(
                mode,
                CommandRequest {
                    context,
                    command: "show".into(),
                    argv: vec!["show".into()],
                    targets: vec![app],
                    display: None,
                },
                &|| false,
            );
            if cleanup.is_err() {
                return Err(BackendError::new(format!(
                    "{failure}. The backend could not restore the adopted window"
                )));
            }
            return Err(failure);
        }
        Ok(())
    }

    fn app_command(
        &self,
        app: &ManagedApp,
        args: &Args,
        argv: Vec<String>,
        context: OperationContext,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        let name = &args.command;
        let _mutation = if matches!(name.as_str(), "quit" | "show" | "move") {
            Some(self.mutation.lock().map_err(lock_error)?)
        } else {
            None
        };
        if app.owner == AppOwner::User && args.has("force") {
            return Err(BackendError::new(
                "cannot force-quit an app the user sent backstage",
            ));
        }
        let result = self.execute(
            app.mode,
            CommandRequest {
                context,
                command: name.clone(),
                argv,
                targets: vec![target(app)],
                display: app.display,
            },
            cancellation,
        )?;
        if result_ok(&result) {
            match name.as_str() {
                "quit" => self.remove(app.identity)?,
                "show" if app.mode == BackendMode::Display || args.has("relaunch") => {
                    self.remove(app.identity)?
                }
                "move" => {
                    let display = result["display"]
                        .as_u64()
                        .and_then(|slot| u32::try_from(slot).ok())
                        .ok_or_else(|| {
                            BackendError::new("backend did not report the destination display")
                        })?;
                    let mut registry = self.registry()?;
                    registry
                        .set_display(app.identity, Some(display))
                        .map_err(error)?;
                    self.store_registry(&registry)?;
                }
                _ => {}
            }
        }
        Ok(result)
    }

    fn full_screenshot(
        &self,
        args: &Args,
        request: &Request,
        context: OperationContext,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        let registry = self.registry()?.clone();
        let mut apps = registry.list(&request.session, false).collect::<Vec<_>>();
        let display = args
            .opt("display")
            .and_then(|value| value.parse::<u32>().ok());
        let mode = match (args.opt("mode"), display) {
            (Some("isolated"), _) => BackendMode::Isolated,
            (Some("display"), _) | (None, Some(_)) => BackendMode::Display,
            _ => {
                let first = apps
                    .first()
                    .ok_or_else(|| BackendError::new("no managed apps in this session"))?;
                if apps.iter().any(|app| app.mode != first.mode) {
                    return Err(BackendError::new(
                        "this session uses both modes. Specify --display N or --mode isolated",
                    ));
                }
                first.mode
            }
        };
        apps.retain(|app| app.mode == mode && display.is_none_or(|slot| app.display == Some(slot)));
        let display = if mode == BackendMode::Display && display.is_none() {
            let slots = apps
                .iter()
                .filter_map(|app| app.display)
                .collect::<std::collections::BTreeSet<_>>();
            if slots.len() > 1 {
                let slots = slots
                    .into_iter()
                    .map(|slot| slot.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(BackendError::new(format!(
                    "your session's apps are on displays {slots}. Pick one with --display N"
                )));
            }
            slots.last().copied()
        } else {
            display
        };
        let targets: Vec<AppTarget> = apps
            .into_iter()
            .filter(|app| display.is_none_or(|slot| app.display == Some(slot)))
            .map(target)
            .collect();
        if targets.is_empty() {
            return Err(BackendError::new(
                "no managed apps in this session on the requested display",
            ));
        }
        self.execute(
            mode,
            CommandRequest {
                context,
                command: args.command.clone(),
                argv: request.argv.clone(),
                targets,
                display,
            },
            cancellation,
        )
    }

    pub(crate) fn stop(
        &self,
        session: &str,
        all: bool,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Output> {
        let _draining = if all {
            if self.draining.swap(true, Ordering::AcqRel) {
                return Err(BackendError::new("Backstage is already stopping"));
            }
            Some(Drain(&self.draining))
        } else {
            None
        };
        let _lease = if all {
            self.lifecycle.write().map_err(lock_error)?
        } else {
            self.lifecycle
                .try_write()
                .map_err(|failure| match failure {
                    TryLockError::WouldBlock => {
                        BackendError::new("another Backstage command is still running")
                    }
                    TryLockError::Poisoned(failure) => lock_error(failure),
                })?
        };
        if self.stopping() {
            return Ok(Output::Json(ok()));
        }
        self.prune()?;
        let apps = self
            .registry()?
            .list(session, all)
            .cloned()
            .collect::<Vec<_>>();
        let mut quit = Vec::new();
        let mut failures = Vec::new();
        for app in apps {
            cancellation.check()?;
            let context = OperationContext {
                session: app.owner.as_str().into(),
                ..Default::default()
            };
            let attempt = |force: bool| {
                let mut argv = vec!["quit".into()];
                if force {
                    argv.push("--force".into());
                }
                self.execute(
                    app.mode,
                    CommandRequest {
                        context: context.clone(),
                        command: "quit".into(),
                        argv,
                        targets: vec![target(&app)],
                        display: app.display,
                    },
                    cancellation,
                )
                .is_ok_and(|result| result_ok(&result))
            };
            if attempt(false) || (app.owner != AppOwner::User && attempt(true)) {
                self.remove(app.identity)?;
                quit.push(app.identity.pid);
            } else if !all || app.owner != AppOwner::User {
                failures.push(app.identity.pid);
            }
        }
        let keep = self.tray_enabled.load(Ordering::Acquire)
            && self.load_settings()?.keep_in_tray(self.default_home);
        let idle = self.registry()?.list("", true).next().is_none();
        let mut stopped = false;
        if failures.is_empty() && (all || (idle && !keep)) {
            for backend in self.backends.iter().flatten() {
                backend.shutdown()?;
            }
            self.prune()?;
            self.stopping.store(true, Ordering::Release);
            (self.shutdown)();
            stopped = true;
        }
        let mut result = json!({
            "ok": failures.is_empty(), "quit": quit,
            "daemon": if stopped { "stopped" } else { "running" },
        });
        if !all {
            result["session"] = json!(session);
        }
        if !failures.is_empty() {
            result["failed"] = json!(failures);
            result["error"] = json!("some managed apps did not quit");
        }
        Ok(Output::Json(result))
    }

    pub(crate) fn tray_action(&self, action: TrayAction) -> BackendResult<Value> {
        if matches!(action, TrayAction::QuitBackstage) {
            return match self.stop("user", true, &|| false)? {
                Output::Json(result) => Ok(result),
                Output::Text(_) | Output::Log { .. } => unreachable!(),
            };
        }
        let _lease = self.lifecycle.read().map_err(lock_error)?;
        self.check_running()?;
        let context = OperationContext {
            session: "user".into(),
            ..Default::default()
        };
        self.prune()?;
        match action {
            TrayAction::Show { pid, birth } | TrayAction::Quit { pid, birth, .. } => {
                let app = self
                    .registry()?
                    .list("", true)
                    .find(|app| app.identity == (ProcessIdentity { pid, birth }))
                    .cloned()
                    .ok_or_else(|| BackendError::new("the selected app is no longer managed"))?;
                let argv = match action {
                    TrayAction::Quit { force: true, .. } => vec!["quit".into(), "--force".into()],
                    TrayAction::Quit { .. } => vec!["quit".into()],
                    _ => vec!["show".into()],
                };
                let args = Args::parse(&argv).map_err(error)?;
                self.app_command(&app, &args, argv, context, &|| false)
            }
            TrayAction::SendFront {
                window: TrayWindow { hwnd, pid, birth },
                confirmed,
            } => {
                let _mutation = self.mutation.lock().map_err(lock_error)?;
                let argv = vec![
                    hwnd.to_string(),
                    pid.to_string(),
                    birth.to_string(),
                    confirmed.to_string(),
                ];
                let result = self.execute(
                    BackendMode::Display,
                    CommandRequest {
                        context,
                        command: "__tray-send".into(),
                        argv,
                        targets: vec![],
                        display: None,
                    },
                    &|| false,
                )?;
                if !result_ok(&result) {
                    return Ok(result);
                }
                let app =
                    serde_json::from_value::<AppTarget>(result["app"].clone()).map_err(error)?;
                self.record_adoption(
                    BackendMode::Display,
                    Adoption {
                        app,
                        audio: Audio::MutedAfterStart,
                    },
                )?;
                Ok(result)
            }
            TrayAction::OpenIsolatedDesktop => self.execute(
                BackendMode::Isolated,
                CommandRequest {
                    context,
                    command: "__tray-viewer".into(),
                    argv: vec![],
                    targets: vec![],
                    display: None,
                },
                &|| false,
            ),
            TrayAction::SelectMode(mode) => self.update_settings(|settings| settings.mode = mode),
            TrayAction::KeepInTray(keep) => {
                self.update_settings(|settings| settings.keep_in_menu_bar = Some(keep))
            }
            TrayAction::StartAtLogin(enabled) => self.start_at_login(enabled),
            TrayAction::InstallDisplayDriver => self.platform.install_driver().map(|()| ok()),
            TrayAction::QuitBackstage => unreachable!(),
        }
    }
}

struct Drain<'a>(&'a AtomicBool);

impl Drop for Drain<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn summary(app: &ManagedApp) -> Value {
    json!({"pid": app.identity.pid, "name": app.name, "session": app.owner.as_str()})
}

fn project_root(cwd: &Path) -> Option<std::path::PathBuf> {
    cwd.ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
        .map(Path::to_path_buf)
}

fn str_enum(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .expect("enum serializes")
        .as_str()
        .expect("enum serializes as a string")
        .into()
}
