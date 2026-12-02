use super::{Scene, real_input, window_by_selector};
use backstage_backend::{BackendError, BackendResult, Cancellation};
use backstage_core::args::Args;
use backstage_launch::{Monitor, Window};
use backstage_uia::{Delivery, Error, Node, Press, Uia, reference_window};
use serde_json::{Value, json};
use std::fmt::Write;
use std::time::{Duration, Instant};

const MATCH_LIMIT: usize = 200;
const POLL_INTERVAL: Duration = Duration::from_millis(100);

pub(super) fn execute(
    uia: &Uia,
    args: &Args,
    scene: &Scene,
    pid: u32,
    cancellation: &dyn Cancellation,
    may_post_menu: &dyn Fn(&Window) -> bool,
) -> BackendResult<Value> {
    cancellation.check()?;
    let authorized = |window: &Window| !cancellation.is_cancelled() && scene.check(window);
    match args.command.as_str() {
        "tree" | "find" => {
            let windows = selected_windows(scene, args)?;
            let mut visited = Vec::new();
            let mut elements = Vec::new();
            let mut lines = String::new();
            for window in windows {
                cancellation.check()?;
                visited.push(window);
                if args.command == "tree" {
                    let depth =
                        usize::try_from(args.int("depth").unwrap_or(40)).unwrap_or(usize::MAX);
                    let root = read(uia.tree(window, &authorized, Some(depth)), cancellation)?;
                    check_window(scene, window)?;
                    let mut stack = vec![(&root, 0usize)];
                    while let Some((node, depth)) = stack.pop() {
                        cancellation.check()?;
                        let element = present(node, scene.monitor);
                        if args.has("json") {
                            elements.push(element);
                        } else {
                            tree_line(&mut lines, &element, depth);
                        }
                        stack.extend(node.children.iter().rev().map(|child| (child, depth + 1)));
                    }
                } else {
                    let nodes = read(
                        uia.find(window, &authorized, args.opt("role"), text(args)),
                        cancellation,
                    )?;
                    check_window(scene, window)?;
                    elements.extend(
                        nodes
                            .iter()
                            .take(MATCH_LIMIT - elements.len())
                            .map(|node| present(node, scene.monitor)),
                    );
                    if elements.len() == MATCH_LIMIT {
                        break;
                    }
                }
            }
            cancellation.check()?;
            if !(scene.snapshot_valid)() {
                return Err(ui_error(Error::Unauthorized));
            }
            for window in visited {
                check_window(scene, window)?;
            }
            if args.command == "find" {
                Ok(json!({"pid": pid, "count": elements.len(), "elements": elements}))
            } else if args.has("json") {
                Ok(json!({"pid": pid, "elements": elements}))
            } else {
                if lines.is_empty() {
                    lines.push_str(
                        "(no windows — is the app still loading? try `backstage windows`)",
                    );
                }
                Ok(Value::String(lines.trim_end().to_owned()))
            }
        }
        "wait" => wait(uia, args, scene, &authorized, cancellation),
        "menu" => {
            let window = window_by_selector(&scene.windows, "0")?;
            let post_authorized = |window: &Window| authorized(window) && may_post_menu(window);
            let delivery = uia
                .menu_with_post_authority(window, &authorized, &post_authorized, argument(args, 0)?)
                .map_err(ui_error)?;
            Ok(match delivery {
                Delivery::Confirmed => input(),
                Delivery::Queued => json!({"ok": true, "via": "posted", "delivery": "queued"}),
            })
        }
        "action" | "press" | "set" | "focus" | "click" => {
            let reference = if args.command == "click" {
                if args.has("raw") || args.has("right") || args.has("double") {
                    return Err(real_input());
                }
                args.opt("ref").ok_or_else(real_input)?
            } else {
                argument(args, 0)?
            };
            let stale = || ui_error(Error::StaleReference);
            let hwnd = reference_window(reference).ok_or_else(stale)?;
            let window = scene
                .windows
                .iter()
                .find(|window| window.hwnd == hwnd)
                .ok_or_else(stale)?;
            match args.command.as_str() {
                "action" => uia.action(window, &authorized, reference, argument(args, 1)?),
                "focus" => uia.focus(window, &authorized, reference),
                "set" => uia.set(window, &authorized, reference, argument(args, 1)?),
                _ => uia
                    .press(window, &authorized, reference)
                    .and_then(|press| match press {
                        Press::Confirmed => Ok(()),
                        Press::ClickAt { .. } => Err(Error::NeedsRealInput),
                    }),
            }
            .map_err(ui_error)?;
            Ok(input())
        }
        _ => Err(BackendError::new("unsupported accessibility command")),
    }
}

fn argument(args: &Args, index: usize) -> BackendResult<&str> {
    args.pos(index)
        .ok_or_else(|| BackendError::new(format!("{} requires another argument", args.command)))
}

fn text(args: &Args) -> Option<&str> {
    args.opt("text").or_else(|| args.pos(0))
}

fn selected_windows<'a>(scene: &'a Scene, args: &Args) -> BackendResult<&'a [Window]> {
    match args.opt("window") {
        Some(selector) => window_by_selector(&scene.windows, selector).map(std::slice::from_ref),
        None => Ok(&scene.windows),
    }
}

fn check_window(scene: &Scene, window: &Window) -> BackendResult<()> {
    if scene.check(window) {
        Ok(())
    } else {
        Err(ui_error(Error::Unauthorized))
    }
}

fn read<T>(result: Result<T, Error>, cancellation: &dyn Cancellation) -> BackendResult<T> {
    cancellation.check()?;
    result.map_err(ui_error)
}

fn ui_error(error: Error) -> BackendError {
    if error == Error::NeedsRealInput {
        return real_input();
    }
    let mut result = BackendError::new(error.to_string());
    if error == Error::DeliveryUnknown {
        result.details.insert("via".into(), json!("uia"));
        result.details.insert("delivery".into(), json!("unknown"));
    }
    result
}

fn input() -> Value {
    json!({"ok": true, "via": "uia", "delivery": "confirmed"})
}

fn present(node: &Node, monitor: Monitor) -> Value {
    let mut element = json!({
        "ref": node.reference,
        "title": node.name,
        "role": node.role,
        "actions": node.actions,
        "enabled": node.enabled,
        "focused": node.focused,
    });
    if !node.password {
        if let Some(value) = &node.value {
            element["value"] = json!(value);
        }
        if !node.description.is_empty() {
            element["description"] = json!(node.description);
        }
        if !node.identifier.is_empty() {
            element["identifier"] = json!(node.identifier);
        }
    }
    let bounds = node.bounds;
    let left = bounds.left.max(monitor.left);
    let top = bounds.top.max(monitor.top);
    let right = bounds.right.min(monitor.right);
    let bottom = bounds.bottom.min(monitor.bottom);
    if left < right && top < bottom {
        element["frame"] = json!({
            "x": i64::from(left) - i64::from(monitor.left),
            "y": i64::from(top) - i64::from(monitor.top),
            "w": i64::from(right) - i64::from(left),
            "h": i64::from(bottom) - i64::from(top),
        });
    }
    element
}

fn tree_line(lines: &mut String, element: &Value, depth: usize) {
    let reference = element["ref"].as_str().unwrap_or_default();
    let role = element["role"].as_str().unwrap_or_default();
    let _ = write!(
        lines,
        "{:width$}[{reference}] {role}",
        "",
        width = depth * 2
    );
    for (key, label) in [
        ("title", ""),
        ("value", "value="),
        ("description", "description="),
    ] {
        if element[key].as_str().is_some_and(|value| !value.is_empty()) {
            let _ = write!(lines, " {label}{}", element[key]);
        }
    }
    let frame = &element["frame"];
    if frame.is_object() {
        let _ = write!(
            lines,
            " @{},{} {}x{}",
            frame["x"], frame["y"], frame["w"], frame["h"]
        );
    }
    if let Some(actions) = element["actions"].as_array() {
        let actions: Vec<_> = actions.iter().filter_map(Value::as_str).collect();
        if !actions.is_empty() {
            let _ = write!(lines, " {{{}}}", actions.join(", "));
        }
    }
    if element["enabled"] == false {
        lines.push_str(" (disabled)");
    }
    if element["focused"] == true {
        lines.push_str(" (focused)");
    }
    lines.push('\n');
}

fn wait(
    uia: &Uia,
    args: &Args,
    scene: &Scene,
    authorized: &dyn Fn(&Window) -> bool,
    cancellation: &dyn Cancellation,
) -> BackendResult<Value> {
    let role = args.opt("role");
    let text = text(args);
    if role.is_none() && text.is_none() {
        return Err(BackendError::new("wait needs --text and/or --role"));
    }
    let timeout = args.double("timeout").unwrap_or(10.0);
    let budget =
        Duration::try_from_secs_f64(timeout).map_err(|_| BackendError::new("invalid --timeout"))?;
    let gone = args.has("gone");
    let selected = args
        .opt("window")
        .map(|selector| window_by_selector(&scene.windows, selector))
        .transpose()?;
    let start = Instant::now();
    while start.elapsed() < budget {
        cancellation.check()?;
        let windows = scene.current_windows()?;
        let mut matched = None;
        let mut complete_scan = true;
        for window in windows.iter().filter(|window| {
            selected.is_none_or(|selected| {
                (selected.hwnd, selected.pid, selected.birth)
                    == (window.hwnd, window.pid, window.birth)
            })
        }) {
            cancellation.check()?;
            let remaining = budget.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                complete_scan = false;
                break;
            }
            let result = uia.find_with_budget(window, authorized, role, text, remaining);
            cancellation.check()?;
            if !scene.check(window) {
                // A modal or secondary window can close during traversal. Refresh the
                // authorized window list before treating this as a successful --gone poll.
                complete_scan = false;
                break;
            }
            let nodes = result.map_err(ui_error)?;
            if let Some(node) = nodes.first() {
                matched = Some(present(node, scene.monitor));
                break;
            }
        }
        cancellation.check()?;
        if !(scene.snapshot_valid)() {
            return Err(ui_error(Error::Unauthorized));
        }
        if complete_scan && matched.is_none() == gone && start.elapsed() < budget {
            return Ok(json!({
                "ok": true,
                "element": matched.unwrap_or_else(|| json!({"gone": true})),
                "seconds": start.elapsed().as_secs_f64(),
            }));
        }
        std::thread::sleep(POLL_INTERVAL.min(budget.saturating_sub(start.elapsed())));
    }
    cancellation.check()?;
    let disappearance = if gone { "disappearance of " } else { "" };
    Err(BackendError::new(
        format!(
            "timed out after {timeout}s waiting for {disappearance}{} {}",
            text.unwrap_or_default(),
            role.unwrap_or_default(),
        )
        .trim_end(),
    ))
}
