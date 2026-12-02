use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::{capture, desktop, input};

const USAGE: &str = "\
senses-probe capture <wgc|printwindow> <uncovered|covered|locked|uac> <fixture> <absolute.exe> [fixture args...]
senses-probe input <operation> <plain|pretend> <cold|warm> <fixture> <absolute.exe> [fixture args...]
senses-probe list";

pub fn run(arguments: Vec<OsString>) -> Result<u8> {
    let arg = |index| {
        arguments
            .get(index)
            .and_then(|value: &OsString| value.to_str())
            .context(USAGE)
    };
    let command = arg(0)?;
    if command == "list" || command == "--help" {
        println!("{USAGE}");
        return desktop::emit(json!({
            "fixtures":desktop::FIXTURES.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            "operations":input::OPERATIONS
        }))
        .map(|_| 0);
    }
    let _runtime = desktop::Runtime::initialize()?;
    if command == "sample" {
        // Private worker. A changed HWND or a non-fixture title fails before any capture.
        let window = HWND(std::ptr::without_provenance_mut(arg(2)?.parse::<usize>()?));
        let pid = arg(3)?.parse::<u32>()?;
        let title = arg(4)?;
        ensure!(
            pid != 0
                && desktop::FIXTURES
                    .iter()
                    .any(|(_, allowed)| *allowed == title)
                && desktop::window_pid(window) == pid
                && desktop::window_title(window) == title,
            "capture target no longer matches the owned test fixture"
        );
        capture::sample(arg(1)?, window)?;
        return Ok(0);
    }
    desktop::require_console()?;
    let gate = evidence_gate("BACKSTAGE_SENSES_GO")?;
    match command {
        "capture" => {
            let source = arg(1)?;
            let scenario = arg(2)?;
            ensure!(matches!(source, "wgc" | "printwindow"), "{USAGE}");
            ensure!(
                matches!(scenario, "uncovered" | "covered" | "locked" | "uac"),
                "{USAGE}"
            );
            let fixture =
                desktop::Fixture::launch(arg(3)?, Path::new(arg(4)?), &arguments[5..], true)?;
            capture::run(
                source,
                scenario,
                &fixture,
                fixture.window()?,
                gate.as_deref(),
            )
        }
        "input" => {
            let done = evidence_gate("BACKSTAGE_SENSES_DONE")?;
            ensure!(
                done.is_none() || (gate.is_some() && done != gate),
                "use distinct start and completion evidence gates"
            );
            let operation = arg(1)?;
            let activation = arg(2)?;
            let history = arg(3)?;
            ensure!(input::OPERATIONS.contains(&operation), "{USAGE}");
            ensure!(matches!(activation, "plain" | "pretend"), "{USAGE}");
            ensure!(matches!(history, "cold" | "warm"), "{USAGE}");
            let control = desktop::TestWindow::create(
                RECT {
                    left: 10,
                    top: 10,
                    right: 365,
                    bottom: 130,
                },
                false,
            )?;
            let cold_watch = if history == "cold" {
                Some(desktop::ForegroundWatch::start(control.0)?)
            } else {
                None
            };
            let fixture = desktop::Fixture::launch(
                arg(4)?,
                Path::new(arg(5)?),
                &arguments[6..],
                history == "warm",
            )?;
            let window = fixture.window()?;
            if history == "warm" {
                desktop::emit(json!({
                    "event":"await-fixture",
                    "instruction":"focus the fixture Text field if the fixture is in the background"
                }))?;
                desktop::wait(Duration::from_secs(15), || {
                    Ok((unsafe { GetForegroundWindow() } == window).then_some(()))
                })?
                .context("activate the test fixture before switching to the foreground control")?;
                desktop::emit(json!({
                    "event":"await-control",
                    "instruction":"activate the Senses foreground control before operation"
                }))?;
                desktop::wait(Duration::from_secs(15), || {
                    Ok((unsafe { GetForegroundWindow() } == control.0).then_some(()))
                })?
                .context("foreground was not returned to the test control")?;
            }
            let watch = match cold_watch {
                Some(watch) => watch,
                None => desktop::ForegroundWatch::start(control.0)?,
            };
            desktop::emit(json!({
                "event":"ready","fixturePid":fixture.pid,"title":fixture.title,
                "history":history,"operation":operation,"activation":activation
            }))?;
            desktop::wait_for_evidence(gate.as_deref())?;
            let result = input::run(operation, activation, window, fixture.pid, &watch);
            desktop::wait_for_evidence(done.as_deref())?;
            result
        }
        _ => bail!("{USAGE}"),
    }
}

fn evidence_gate(name: &str) -> Result<Option<std::path::PathBuf>> {
    let gate = std::env::var_os(name).map(std::path::PathBuf::from);
    if let Some(path) = &gate {
        ensure!(
            path.is_absolute() && !path.exists(),
            "{name} must be a new absolute file path"
        );
    }
    Ok(gate)
}
