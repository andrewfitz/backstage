use super::{QualifiedRoutes, Scene, window_by_selector};
use backstage_backend::{BackendError, BackendMode, BackendResult, Cancellation, CommandRequest};
use backstage_capture::{CaptureSource, ImageFormat, capture_as};
use backstage_core::{args::Args, session::Session};
use backstage_launch::{Monitor, Window};
use serde_json::{Value, json};
use std::{fs, io::Write, path::Path};
use tempfile::{Builder, NamedTempFile};

pub(super) fn execute(
    home: &Path,
    args: &Args,
    scene: &Scene,
    request: &CommandRequest,
    routes: &dyn QualifiedRoutes,
    cancellation: &dyn Cancellation,
    mode: BackendMode,
) -> BackendResult<Value> {
    let slot = capture_slot(mode, request, args)?;
    let (bounds, mut windows) = composition(args, scene)?;
    // EnumWindows enumerates front to back. The compositor paints back to front.
    windows.reverse();
    let output = args
        .opt("o")
        .or_else(|| args.opt("out"))
        .map(|name| request.context.cwd.join(name));
    let format = match output
        .as_deref()
        .and_then(Path::extension)
        .and_then(|ext| ext.to_str())
    {
        Some(ext) if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") => {
            ImageFormat::Jpeg
        }
        _ => ImageFormat::Png,
    };
    let chosen = routes.capture_source(scene);
    let qualified = || source_valid(chosen, routes, scene) && !cancellation.is_cancelled();
    let authorized = |window: &Window| qualified() && scene.check(window);
    let image = capture_as(
        bounds,
        &windows,
        args.double("scale").unwrap_or(1.0),
        chosen,
        &authorized,
        format,
    )
    .map_err(|error| BackendError::new(error.to_string()))?;
    let check = || {
        cancellation.check()?;
        scene.validate()?;
        if qualified() && windows.iter().all(&authorized) {
            Ok(())
        } else {
            Err(BackendError::new(
                "window ownership changed before screenshot publication",
            ))
        }
    };
    let io_error =
        |error: std::io::Error| BackendError::new(format!("could not save screenshot: {error}"));
    check()?;
    let mut temporary = if let Some(path) = output.as_deref() {
        if !path.is_absolute() {
            return Err(BackendError::new(
                "output requires an absolute working directory",
            ));
        }
        let parent = path
            .parent()
            .ok_or_else(|| BackendError::new("output path must name a file"))?;
        NamedTempFile::new_in(parent).map_err(io_error)?
    } else {
        let directory = home
            .join("shots")
            .join(Session::file_key(&request.context.session));
        fs::create_dir_all(&directory).map_err(io_error)?;
        Builder::new()
            .prefix("shot-")
            .suffix(".png")
            .tempfile_in(directory)
            .map_err(io_error)?
    };
    temporary.write_all(&image.bytes).map_err(io_error)?;
    temporary.flush().map_err(io_error)?;
    check()?;
    let path = match output {
        Some(path) => {
            temporary
                .persist(&path)
                .map_err(|err| io_error(err.error))?;
            path
        }
        None => temporary.keep().map_err(|err| io_error(err.error))?.1,
    };
    let mut result = json!({
        "path": path, "width": image.width, "height": image.height, "scale": image.scale,
        "origin": {"x": i64::from(image.origin.0) - i64::from(scene.monitor.left),
                   "y": i64::from(image.origin.1) - i64::from(scene.monitor.top)},
        "mode": mode,
    });
    if let Some(slot) = slot {
        result["display"] = json!(slot);
    }
    if args.has("full") {
        result["pids"] = json!(
            request
                .targets
                .iter()
                .map(|target| target.pid)
                .collect::<Vec<_>>()
        );
    } else {
        result["pid"] = json!(request.targets[0].pid);
    }
    Ok(result)
}

fn capture_slot(
    mode: BackendMode,
    request: &CommandRequest,
    args: &Args,
) -> BackendResult<Option<u32>> {
    let slot = match mode {
        BackendMode::Display => Some(
            request
                .display
                .filter(|slot| (1..=8).contains(slot))
                .ok_or_else(|| BackendError::new("capture requires an owned hidden display"))?,
        ),
        BackendMode::Isolated => {
            if args.has("full")
                || args.used("display")
                || args.opt("mode").is_some_and(|mode| mode != "isolated")
                || request.display.is_some()
                || request.targets.len() != 1
                || request.targets[0].user_owned
            {
                return Err(BackendError::new(
                    "isolated capture requires one managed app in the child desktop",
                ));
            }
            None
        }
    };
    if request.targets.iter().any(|target| target.display != slot) {
        return Err(BackendError::new(
            "capture targets span more than one display",
        ));
    }
    Ok(slot)
}

fn source_valid(chosen: CaptureSource, routes: &dyn QualifiedRoutes, scene: &Scene) -> bool {
    chosen != CaptureSource::Unavailable
        && routes.capture_source(scene) == chosen
        && (scene.snapshot_valid)()
}

fn composition(args: &Args, scene: &Scene) -> BackendResult<(Monitor, Vec<Window>)> {
    let explicit = args.opt("window");
    let candidates = match explicit {
        Some(selector) => std::slice::from_ref(window_by_selector(&scene.windows, selector)?),
        None => scene.windows.as_slice(),
    };
    let display = scene.monitor;
    let mut windows = Vec::new();
    for window in candidates.iter().filter(|w| w.visible && !w.minimized) {
        let b = window.bounds;
        if b.right <= b.left
            || b.bottom <= b.top
            || b.left < display.left
            || b.top < display.top
            || b.right > display.right
            || b.bottom > display.bottom
            || !scene.check(window)
        {
            return Err(BackendError::new(
                "window is outside the owned display or session",
            ));
        }
        windows.push(window.clone());
    }
    let bounds = if args.has("full") {
        display
    } else if let Some(window) = windows.first() {
        if explicit.is_some() {
            window.bounds
        } else {
            Monitor {
                right: windows
                    .iter()
                    .map(|w| w.bounds.right)
                    .max()
                    .unwrap_or(window.bounds.right),
                bottom: windows
                    .iter()
                    .map(|w| w.bounds.bottom)
                    .max()
                    .unwrap_or(window.bounds.bottom),
                ..display
            }
        }
    } else {
        return Err(BackendError::new("no visible managed window to capture"));
    };
    Ok((bounds, windows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revoked_source_cannot_publish_even_an_empty_canvas() {
        struct Qualification(std::sync::atomic::AtomicBool);
        impl QualifiedRoutes for Qualification {
            fn capture_source(&self, _: &Scene) -> CaptureSource {
                if self.0.load(std::sync::atomic::Ordering::Acquire) {
                    CaptureSource::WindowsGraphicsCapture
                } else {
                    CaptureSource::Unavailable
                }
            }
        }
        let mut scene = crate::tests::scene();
        scene.windows.clear();
        let policy = Qualification(true.into());
        let chosen = policy.capture_source(&scene);
        assert!(source_valid(chosen, &policy, &scene));
        policy.0.store(false, std::sync::atomic::Ordering::Release);
        assert!(!source_valid(chosen, &policy, &scene));
    }

    #[test]
    fn isolated_capture_refuses_other_desktops_and_foreign_windows() {
        let request = crate::tests::request;
        let mode = BackendMode::Isolated;
        let mut isolated = request(&["screenshot"]);
        let args = Args::parse(&isolated.argv).unwrap();
        assert!(capture_slot(mode, &isolated, &args).is_err());
        isolated.display = None;
        assert!(capture_slot(mode, &isolated, &args).is_err());
        isolated.targets[0].display = None;
        assert_eq!(capture_slot(mode, &isolated, &args).unwrap(), None);

        for invocation in [
            request(&["screenshot", "--full"]),
            request(&["screenshot", "--full", "--display", "2"]),
            request(&["screenshot", "--full", "--mode", "isolated"]),
        ] {
            let args = Args::parse(&invocation.argv).unwrap();
            assert!(capture_slot(mode, &isolated, &args).is_err());
        }
        let home = tempfile::tempdir().unwrap();
        let provider = crate::Senses::new(home.path().into());
        let mut scene = crate::tests::scene();
        assert!(
            provider
                .capture_isolated_window(&isolated, &scene, &|| false)
                .unwrap_err()
                .error
                .contains("capture unavailable")
        );
        assert!(!home.path().join("shots").exists());
        scene.in_scope = std::sync::Arc::new(|_| false);
        assert!(
            provider
                .capture_isolated_window(&isolated, &scene, &|| false)
                .unwrap_err()
                .error
                .contains("outside the owned display or session")
        );
        assert!(!home.path().join("shots").exists());
        isolated.targets[0].user_owned = true;
        assert!(capture_slot(mode, &isolated, &args).is_err());
    }

    #[test]
    fn crop_and_origin_follow_the_hidden_output_coordinate_system() {
        let scene = crate::tests::scene();
        let parse = |args: &[&str]| {
            Args::parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
        };
        let (whole, _) = composition(&parse(&["screenshot", "--full"]), &scene).unwrap();
        assert_eq!(whole, scene.monitor);
        let (cropped, windows) = composition(&parse(&["screenshot"]), &scene).unwrap();
        assert_eq!(
            (cropped.left, cropped.top, cropped.right, cropped.bottom),
            (-1920, 0, -1600, 180)
        );
        let (selected, _) =
            composition(&parse(&["screenshot", "--window", "w100"]), &scene).unwrap();
        assert_eq!(selected, windows[0].bounds);
        assert_eq!(selected.left - scene.monitor.left, 160);
    }
}
