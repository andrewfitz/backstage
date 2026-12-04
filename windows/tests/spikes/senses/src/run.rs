use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::{activation, capture, desktop, input};

const USAGE: &str = "\
senses-probe capture <wgc|printwindow> <uncovered|covered|locked|uac> <fixture> <absolute.exe> [fixture args...]
senses-probe input <operation> <plain|pretend> <cold|warm> <fixture> <absolute.exe> [fixture args...]
senses-probe input-guided <uia-invoke|posted-click> plain cold win32 <absolute.exe> [--activate-owned-control]
senses-probe input-warm-owned <uia-invoke|posted-click> plain warm <flutter|electron> <absolute.exe> [fixture args...]
senses-probe input-warm-yield <uia-invoke|posted-click> plain warm <flutter|electron> <absolute.exe> [fixture args...]
senses-probe input-warm-delegate <uia-invoke|posted-click> plain warm <flutter|electron> <absolute.exe> [fixture args...]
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
    if command == "sample" {
        capture::stage("worker-runtime-initialize", Value::Null)?;
    }
    let _runtime = desktop::Runtime::initialize()?;
    if command == "sample" {
        capture::stage("worker-verify-fixture", Value::Null)?;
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
            let profile = arg(3)?;
            let executable = Path::new(arg(4)?);
            let fixture_args = &arguments[5..];
            let refresh = fixture_args
                .iter()
                .any(|argument| argument == "--senses-wgc-refresh");
            ensure!(
                !refresh || (source == "wgc" && scenario == "uncovered" && profile == "win32"),
                "the refresh tile is only for the uncovered Win32 WGC diagnostic"
            );
            let durable = std::env::var_os("BACKSTAGE_SENSES_WGC_TRACE");
            let mut trace = match durable.as_deref() {
                None => None,
                Some(flag) => {
                    ensure!(
                        flag == "1"
                            && source == "wgc"
                            && scenario == "uncovered"
                            && profile == "win32"
                            && (fixture_args.is_empty() || (refresh && fixture_args.len() == 1)),
                        "durable worker traces are only for the protected uncovered Win32 WGC cases"
                    );
                    Some(capture::LiveTrace::prove(
                        executable,
                        gate.as_deref()
                            .context("durable trace requires the case start gate")?,
                        refresh,
                    )?)
                }
            };
            let covered = match std::env::var_os("BACKSTAGE_SENSES_COVERED").as_deref() {
                None => None,
                Some(flag) => {
                    ensure!(
                        flag == "1"
                            && scenario == "covered"
                            && profile == "win32"
                            && fixture_args.is_empty()
                            && trace.is_none(),
                        "guarded overlap is only for the protected static Win32 capture case"
                    );
                    let (gates, live_trace) = capture::CoveredGates::prove(
                        executable,
                        source,
                        gate.as_deref().context("overlap needs a start gate")?,
                        evidence_gate("BACKSTAGE_SENSES_COMPOSITOR")?
                            .context("overlap needs an independent compositor gate")?,
                        evidence_gate("BACKSTAGE_SENSES_DONE")?
                            .context("overlap needs a completion gate")?,
                    )?;
                    trace = Some(live_trace);
                    Some(gates)
                }
            };
            if let Some(flag) = std::env::var_os("BACKSTAGE_SENSES_FRAMEWORK_TRACE") {
                ensure!(
                    flag == "1" && scenario == "uncovered" && trace.is_none(),
                    "framework evidence is only for a protected uncovered capture case"
                );
                trace = Some(capture::LiveTrace::prove_framework(
                    executable,
                    source,
                    profile,
                    fixture_args,
                    gate.as_deref()
                        .context("framework evidence needs a start gate")?,
                )?);
            }
            let fixture = desktop::Fixture::launch(profile, executable, fixture_args, true)?;
            capture::run(
                source,
                scenario,
                &fixture,
                gate.as_deref(),
                refresh,
                trace,
                covered,
            )
        }
        "input"
        | "input-guided"
        | "input-warm-owned"
        | "input-warm-yield"
        | "input-warm-delegate" => {
            let guided = command == "input-guided";
            let fixture_yield = command == "input-warm-yield";
            let delegate = command == "input-warm-delegate";
            let warm_owned = command == "input-warm-owned" || fixture_yield || delegate;
            let requested_native =
                guided && arguments.len() == 7 && arg(6)? == "--activate-owned-control";
            let done = evidence_gate("BACKSTAGE_SENSES_DONE")?;
            ensure!(
                done.is_none() || (gate.is_some() && done != gate),
                "use distinct start and completion evidence gates"
            );
            let operation = arg(1)?;
            let activation = arg(2)?;
            let history = arg(3)?;
            let profile = arg(4)?;
            let executable = Path::new(arg(5)?);
            ensure!(input::OPERATIONS.contains(&operation), "{USAGE}");
            ensure!(matches!(activation, "plain" | "pretend"), "{USAGE}");
            ensure!(matches!(history, "cold" | "warm"), "{USAGE}");
            if guided {
                ensure!(
                    matches!(operation, "uia-invoke" | "posted-click")
                        && activation == "plain"
                        && history == "cold"
                        && profile == "win32"
                        && (arguments.len() == 6 || requested_native)
                        && gate.is_some()
                        && done.is_some(),
                    "guided input requires one plain cold Win32 click or invoke and both evidence gates"
                );
                ensure!(
                    executable.is_absolute() && executable.is_file(),
                    "supply the absolute fixture executable path"
                );
            }
            let native = if requested_native {
                Some(activation::Permit::prove(
                    executable,
                    gate.as_deref()
                        .context("owned activation needs the action gate")?,
                    done.as_deref()
                        .context("owned activation needs the completion gate")?,
                    operation,
                )?)
            } else {
                None
            };
            let warm_permit = if warm_owned {
                ensure!(activation == "plain" && history == "warm", "{USAGE}");
                Some(activation::WarmPermit::prove(
                    profile,
                    operation,
                    executable,
                    gate.as_deref()
                        .context("owned warm input needs the action gate")?,
                    done.as_deref()
                        .context("owned warm input needs the completion gate")?,
                    &arguments[6..],
                    fixture_yield,
                    delegate,
                )?)
            } else {
                None
            };
            let control = desktop::TestWindow::create(
                RECT {
                    left: 10,
                    top: 10,
                    right: 365,
                    bottom: 130,
                },
                false,
            )?;
            if !warm_owned || fixture_yield {
                control
                    .acquire_control(Duration::from_secs(if guided { 90 } else { 15 }), native)?;
            }
            let cold_watch = if history == "cold" {
                Some(desktop::ForegroundWatch::start(control.0)?)
            } else {
                None
            };
            if let Some(watch) = &cold_watch {
                watch.unchanged()?;
            }
            let mut fixture_args = if guided {
                Vec::new()
            } else {
                arguments[6..].to_vec()
            };
            if let Some(argument) = warm_permit
                .as_ref()
                .and_then(activation::WarmPermit::fixture_argument)
            {
                fixture_args.push(argument);
            }
            let fixture = input::trace("fixture-launch", control.0, || {
                desktop::Fixture::launch(profile, executable, &fixture_args, history == "warm")
            })?;
            let trial = input::Trial::new(&fixture, operation, activation)?;
            trial.launched(control.0, history)?;
            let startup_control = warm_permit
                .as_ref()
                .is_some_and(activation::WarmPermit::extended_startup);
            let flutter_child_diagnostic = warm_permit
                .as_ref()
                .is_some_and(activation::WarmPermit::flutter_child_diagnostic);
            let flutter_msaa_diagnostic = operation == "uia-invoke"
                && warm_permit
                    .as_ref()
                    .is_some_and(activation::WarmPermit::flutter_msaa_read);
            let discovery_seconds = crate::activation_policy::window_discovery_seconds(
                profile,
                operation,
                startup_control,
            );
            if startup_control {
                desktop::emit(
                    json!({"event":"fixture-startup-control", "timeoutSeconds":discovery_seconds}),
                )?;
            }
            let window = input::trace("fixture-window-discovery", control.0, || {
                // Check the prelaunch foreground watch while waiting, including if no window appears.
                let discovered = desktop::wait(Duration::from_secs(discovery_seconds), || {
                    if let Some(watch) = &cold_watch {
                        watch.unchanged()?;
                    }
                    fixture.find_window(true)
                })?;
                if delegate && discovered.is_none() {
                    fixture.report_window_discovery()?;
                }
                discovered.context("expected fixture window did not appear in the launched process")
            })?;
            input::phase("fixture-window-ready", window)?;
            if let Some(permit) = warm_permit {
                input::trace("warm-fixture-foreground", window, || {
                    desktop::wait(Duration::from_secs(3), || {
                        Ok((unsafe { GetForegroundWindow() } == window).then_some(()))
                    })?
                    .context("fixture startup did not foreground the exact owned window")
                })?;
                permit.restore_control(window, control.0, trial.nonce(), || {
                    Ok(fixture.find_window(true)? == Some(window))
                })?;
                control.acquire_control(Duration::from_secs(2), None)?;
            } else if history == "warm" {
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
            watch.unchanged()?;
            trial.ready(fixture.title, history, window, control.0)?;
            input::trace("start-gate", window, || {
                desktop::wait_for_evidence(gate.as_deref())
            })?;
            let result = input::run(
                &trial,
                window,
                &watch,
                flutter_child_diagnostic,
                flutter_msaa_diagnostic,
            );
            input::trace("completion-gate", window, || {
                desktop::wait_for_evidence(done.as_deref())
            })?;
            let unchanged = watch.unchanged();
            let status = result?;
            unchanged?;
            Ok(status)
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
