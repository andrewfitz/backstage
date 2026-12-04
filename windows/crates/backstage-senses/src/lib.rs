//! Display-mode command handling for windows authorized by the daemon.
mod accessibility;
mod gestures;
mod screenshot;

use backstage_backend::{BackendError, BackendMode, BackendResult, Cancellation, CommandRequest};
use backstage_capture::CaptureSource;
use backstage_core::args::Args;
use backstage_input::Operation;
use backstage_launch::{Monitor, Window};
use backstage_uia::Uia;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
};

pub type WindowCheck = Arc<dyn Fn(&Window) -> bool + Send + Sync>;
pub type WindowRefresh = Arc<dyn Fn() -> BackendResult<Vec<Window>> + Send + Sync>;

/// One authorized command on one leased output. The host supplies topmost-first
/// windows and callbacks bound to the requesting session, targets and lease epoch.
/// The host revokes the callbacks on completion or cancellation.
#[derive(Clone)]
pub struct Scene {
    pub monitor: Monitor,
    pub windows: Vec<Window>,
    pub in_scope: WindowCheck,
    pub snapshot_valid: Arc<dyn Fn() -> bool + Send + Sync>,
    pub refresh: WindowRefresh,
}

impl Scene {
    fn check(&self, window: &Window) -> bool {
        (self.snapshot_valid)() && (self.in_scope)(window)
    }

    fn contains_visible(&self, window: &Window) -> bool {
        let b = window.bounds;
        window.visible
            && !window.minimized
            && b.left < b.right
            && b.top < b.bottom
            && b.left >= self.monitor.left
            && b.right <= self.monitor.right
            && b.top >= self.monitor.top
            && b.bottom <= self.monitor.bottom
    }

    fn validate(&self) -> BackendResult<()> {
        if (self.snapshot_valid)() {
            Ok(())
        } else {
            Err(BackendError::new("target or display ownership changed"))
        }
    }

    fn current_windows(&self) -> BackendResult<Vec<Window>> {
        self.validate()?;
        let windows = (self.refresh)()?;
        self.validate()?;
        Ok(windows)
    }
}

/// Native experiment results and live guard checks supplied by the display
/// host. These decisions are never read from CLI flags or request settings.
pub trait QualifiedRoutes: Send + Sync {
    /// Captures require qualification for the requested window surfaces and desktop condition.
    fn capture_source(&self, _scene: &Scene) -> CaptureSource {
        CaptureSource::Unavailable
    }

    /// Check E3/E8 containment and E7 action support for this target. Called
    /// again by the provider immediately before dispatching a native effect.
    fn permits_action(&self, _window: &Window, _args: &Args) -> bool {
        false
    }

    fn permits_classic_menu(&self, _window: &Window) -> bool {
        false
    }

    fn permits_post(&self, _window: &Window, _operation: Operation) -> bool {
        false
    }
}

struct PreviewRoutes;
impl QualifiedRoutes for PreviewRoutes {}

pub struct Senses {
    home: PathBuf,
    uia: OnceLock<Uia>,
    routes: Arc<dyn QualifiedRoutes>,
}

impl Senses {
    pub fn new(home: PathBuf) -> Self {
        Self::with_routes(home, Arc::new(PreviewRoutes))
    }

    pub fn with_routes(home: PathBuf, routes: Arc<dyn QualifiedRoutes>) -> Self {
        Self {
            home,
            uia: OnceLock::new(),
            routes,
        }
    }

    pub fn execute(
        &self,
        request: &CommandRequest,
        scene: &Scene,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        cancellation.check()?;
        let args =
            Arc::new(Args::parse(&request.argv).map_err(|err| BackendError::new(err.to_string()))?);
        if request.command != args.command {
            return Err(BackendError::new("command and argument list disagree"));
        }
        scene.validate()?;
        let full = args.command == "screenshot" && args.has("full");
        let first = request
            .targets
            .first()
            .ok_or_else(|| BackendError::new("no managed target"))?;
        if !full && request.targets.len() != 1 {
            return Err(BackendError::new("command requires a single managed app"));
        }
        if args.command == "audio" || args.has("sound") {
            return Err(BackendError::new(
                "sound measurement is unavailable for this app",
            ));
        }
        if args.command == "screenshot" {
            return screenshot::execute(
                &self.home,
                &args,
                scene,
                request,
                self.routes.as_ref(),
                cancellation,
                BackendMode::Display,
            );
        }
        if matches!(args.command.as_str(), "tree" | "find" | "wait") {
            return accessibility::execute(
                self.uia.get_or_init(Uia::new),
                &args,
                scene,
                first.pid,
                cancellation,
                &|_| false,
            );
        }
        match args.command.as_str() {
            "press" | "set" | "action" | "menu" | "focus" | "click" | "drag" | "hover"
            | "scroll" | "key" | "type" => {}
            _ => return Err(BackendError::new("unsupported display command")),
        }

        if !scene.windows.iter().any(|window| {
            scene.contains_visible(window)
                && scene.check(window)
                && self.routes.permits_action(window, &args)
        }) {
            return Err(real_input());
        }
        let guarded = Scene {
            in_scope: {
                let original = scene.clone();
                let args = Arc::clone(&args);
                let routes = Arc::clone(&self.routes);
                Arc::new(move |window| {
                    original.contains_visible(window)
                        && original.check(window)
                        && routes.permits_action(window, &args)
                })
            },
            ..scene.clone()
        };
        if matches!(
            args.command.as_str(),
            "press" | "set" | "action" | "menu" | "focus"
        ) || (args.command == "click" && args.used("ref"))
        {
            accessibility::execute(
                self.uia.get_or_init(Uia::new),
                &args,
                &guarded,
                first.pid,
                cancellation,
                &|window| self.routes.permits_classic_menu(window),
            )
        } else {
            gestures::execute(&args, &guarded, cancellation, &|window, op| {
                self.routes.permits_post(window, op)
            })
        }
    }

    /// Capture the single app already authenticated and scoped by the child host.
    pub fn capture_isolated_window(
        &self,
        request: &CommandRequest,
        scene: &Scene,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        cancellation.check()?;
        scene.validate()?;
        let args = Args::parse(&request.argv).map_err(|err| BackendError::new(err.to_string()))?;
        if request.command != "screenshot" || args.command != request.command {
            return Err(BackendError::new(
                "an isolated capture requires a screenshot request",
            ));
        }
        screenshot::execute(
            &self.home,
            &args,
            scene,
            request,
            self.routes.as_ref(),
            cancellation,
            BackendMode::Isolated,
        )
    }
}

fn real_input() -> BackendError {
    let mut err =
        BackendError::new("this app requires real input for this operation").needs("real-input");
    err.details
        .insert("hint".into(), json!("relaunch with --mode isolated"));
    err
}

fn window_by_selector<'a>(windows: &'a [Window], selector: &str) -> BackendResult<&'a Window> {
    let matched = if let Some(id) = selector.strip_prefix('w') {
        id.parse::<usize>()
            .ok()
            .and_then(|id| windows.iter().find(|w| w.hwnd == id))
    } else {
        selector
            .parse::<usize>()
            .ok()
            .and_then(|index| windows.get(index))
    };
    matched.ok_or_else(|| BackendError::new(format!("no managed window matches '{selector}'")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use backstage_backend::{AppTarget, OperationContext};
    use std::sync::atomic::{AtomicBool, Ordering};

    pub(super) fn scene() -> Scene {
        let window = Window {
            hwnd: 100,
            pid: 23,
            birth: 12,
            title: "Fixture".into(),
            bounds: Monitor {
                left: -1760,
                top: 20,
                right: -1600,
                bottom: 180,
            },
            visible: true,
            minimized: false,
        };
        Scene {
            monitor: Monitor {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1080,
            },
            refresh: Arc::new({
                let window = window.clone();
                move || Ok(vec![window.clone()])
            }),
            windows: vec![window],
            in_scope: Arc::new(|w| (w.hwnd, w.pid, w.birth) == (100, 23, 12)),
            snapshot_valid: Arc::new(|| true),
        }
    }

    pub(super) fn request(args: &[&str]) -> CommandRequest {
        CommandRequest {
            command: args[0].into(),
            argv: args.iter().map(|s| (*s).into()).collect(),
            context: OperationContext::default(),
            display: Some(1),
            targets: vec![AppTarget {
                pid: 10,
                birth: 30,
                name: "App".into(),
                app_id: None,
                executable: PathBuf::from("app.exe"),
                display: Some(1),
                user_owned: false,
            }],
        }
    }

    #[test]
    fn preview_refuses_unqualified_actions_pixels_and_sound() {
        let home = tempfile::tempdir().unwrap();
        let provider = Senses::new(home.path().into());
        let scene = scene();
        let action = provider
            .execute(&request(&["click", "200", "75"]), &scene, &|| false)
            .unwrap_err();
        assert_eq!(action.details["needs"], "real-input");
        assert!(
            provider
                .execute(&request(&["screenshot"]), &scene, &|| false)
                .unwrap_err()
                .error
                .contains("capture unavailable")
        );
        assert!(
            provider
                .execute(&request(&["wait", "--sound"]), &scene, &|| false)
                .unwrap_err()
                .error
                .contains("sound measurement")
        );
        assert!(!home.path().join("shots").exists());
    }

    #[test]
    fn refresh_rechecks_snapshot_after_listing() {
        let valid = Arc::new(AtomicBool::new(true));
        let mut scene = scene();
        scene.snapshot_valid = Arc::new({
            let valid = Arc::clone(&valid);
            move || valid.load(Ordering::Acquire)
        });
        scene.refresh = Arc::new(move || {
            valid.store(false, Ordering::Release);
            Ok(vec![])
        });
        assert!(scene.current_windows().is_err());
    }

    #[test]
    fn selector_uses_decimal_window_id_or_front_to_back_index() {
        let scene = scene();
        for selector in ["0", "w100"] {
            assert_eq!(
                window_by_selector(&scene.windows, selector).unwrap().hwnd,
                100
            );
        }
        assert!(window_by_selector(&scene.windows, "w64").is_err());
    }
}
