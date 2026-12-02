use backstage_backend::{BackendError, BackendResult, Cancellation};
use backstage_core::args::Args;
use backstage_input::{Action, Delivery, InputError, Operation, Point};
use backstage_launch::{Monitor, Window};
use serde_json::{Value, json};

use super::{Scene, real_input};

pub(super) fn execute(
    args: &Args,
    scene: &Scene,
    pid: u32,
    cancellation: &dyn Cancellation,
    support: &dyn Fn(Operation) -> bool,
) -> BackendResult<Value> {
    cancellation.check()?;
    if args.used("ref") {
        return Err(real_input());
    }

    let mut details = json!({"ok": true, "via": "posted"});
    let keys;
    let action = match args.command.as_str() {
        "click" => {
            let at = point(args, 0, scene.monitor)?;
            details["at"] = json!({"x": at.x, "y": at.y});
            Action::Click {
                at,
                right: args.has("right"),
                double: args.has("double"),
            }
        }
        "hover" => Action::Hover {
            at: point(args, 0, scene.monitor)?,
        },
        "drag" => {
            let steps = args.int("steps").unwrap_or(20);
            if !(1..=1000).contains(&steps) {
                return Err(BackendError::new("drag requires between 1 and 1000 steps"));
            }
            Action::Drag {
                from: point(args, 0, scene.monitor)?,
                to: point(args, 2, scene.monitor)?,
                steps: steps as u32,
            }
        }
        // The CLI takes pixel deltas. Posted wheel messages take wheel units.
        "scroll" => return Err(real_input()),
        "type" => {
            let text = args
                .pos(0)
                .ok_or_else(|| BackendError::new("type needs text"))?;
            details["chars"] = json!(text.chars().count());
            Action::Type { text, target: None }
        }
        "key" => {
            keys = args
                .positional
                .iter()
                .map(|key| virtual_key(key))
                .collect::<BackendResult<Vec<_>>>()?;
            Action::Keys {
                keys: &keys,
                target: None,
            }
        }
        _ => return Err(BackendError::new("invalid input command")),
    };

    let window = match action {
        Action::Click { at, .. } | Action::Hover { at } => hit_window(scene, pid, at),
        Action::Drag { from, to, .. } => {
            let start = hit_window(scene, pid, from)?;
            let end = hit_window(scene, pid, to)?;
            if start.hwnd != end.hwnd {
                return Err(real_input());
            }
            Ok(start)
        }
        _ => scene
            .windows
            .iter()
            .find(|w| w.visible && !w.minimized && w.pid == pid && scene.check(w))
            .ok_or_else(real_input),
    }?;
    let authorize = |fresh: &Window| !cancellation.is_cancelled() && scene.check(fresh);
    let delivery = backstage_input::perform(window, scene.monitor, &authorize, support, action)
        .map_err(|error| match error {
            InputError::NeedsRealInput => real_input(),
            InputError::TargetChanged if cancellation.is_cancelled() => {
                BackendError::new("command cancelled")
            }
            _ => BackendError::new(error.to_string()),
        })?;
    details["delivery"] = json!(match delivery {
        Delivery::Queued => "queued",
        Delivery::Unknown => {
            details["note"] = json!(
                "Only some messages were queued. Check the target before repeating the command."
            );
            "unknown"
        }
    });
    Ok(details)
}

fn point(args: &Args, start: usize, monitor: Monitor) -> BackendResult<Point> {
    let scale = args.double("scale").unwrap_or(1.0);
    let relative = |index, origin: i32, edge: i32| -> BackendResult<i32> {
        let value = args
            .pos(index)
            .and_then(|arg| arg.parse::<f64>().ok())
            .ok_or_else(|| BackendError::new("point needs numeric coordinates"))?;
        let coordinate = value / scale;
        let pixels = coordinate.round();
        let extent = f64::from(edge) - f64::from(origin);
        if coordinate < 0.0 || !(0.0..extent).contains(&pixels) || pixels > f64::from(i32::MAX) {
            return Err(BackendError::new("point is outside the managed display"));
        }
        Ok(pixels as i32)
    };
    Ok(Point {
        x: relative(start, monitor.left, monitor.right)?,
        y: relative(start + 1, monitor.top, monitor.bottom)?,
    })
}

fn hit_window(scene: &Scene, pid: u32, at: Point) -> BackendResult<&Window> {
    let x = scene.monitor.left + at.x;
    let y = scene.monitor.top + at.y;
    scene
        .windows
        .iter()
        .find(|w| {
            let bounds = w.bounds;
            w.visible
                && !w.minimized
                && (bounds.left..bounds.right).contains(&x)
                && (bounds.top..bounds.bottom).contains(&y)
        })
        .filter(|w| w.pid == pid && scene.check(w))
        .ok_or_else(real_input)
}

fn virtual_key(arg: &str) -> BackendResult<u16> {
    let name = arg.to_ascii_lowercase();
    let key = match name.as_str() {
        "backspace" => 0x08,
        "tab" => 0x09,
        "enter" | "return" => 0x0d,
        "escape" | "esc" => 0x1b,
        "space" => 0x20,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "insert" => 0x2d,
        "delete" | "forwarddelete" => 0x2e,
        _ => match name.as_bytes() {
            [digit @ b'0'..=b'9'] => u16::from(*digit),
            [letter @ b'a'..=b'z'] => u16::from(letter.to_ascii_uppercase()),
            [b'f', ..] => {
                let number = name[1..]
                    .parse::<u16>()
                    .ok()
                    .filter(|n| (1..=24).contains(n))
                    .ok_or_else(real_input)?;
                0x6f + number
            }
            _ => return Err(real_input()),
        },
    };
    Ok(key)
}
