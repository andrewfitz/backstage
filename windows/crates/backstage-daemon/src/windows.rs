//! Native startup, task registration and command transport.

pub mod console;
pub mod display;
mod isolated;
mod platform;
mod providers;
mod scheduled_task;

use std::{
    env, fs,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use backstage_backend::{Backend, tray::TrayController};
use backstage_ipc::{Cancellation, Reply, Responder, Server, process_is_elevated};
use backstage_win::{InstalledMachine, MachineLaunchGateError};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

use crate::{Daemon, Output};
use platform::WindowsPlatform;

pub fn run() -> io::Result<()> {
    run_with_stage(|| Ok(None))
}

/// Run with a parent connection supplied by the installed viewer. The
/// callback runs after the daemon lock, and only for the installed default
/// home used by the authenticated stage.
pub fn run_with_stage(
    connect: impl FnOnce() -> io::Result<Option<backstage_ipc::StageParent>>,
) -> io::Result<()> {
    run_with_maintenance_wake(
        move |home, default_home, wake| {
            let stage = if default_home { connect()? } else { None }
                .filter(|stage| same_home(home, stage.home()));
            providers::open(home, default_home, stage, wake)
        },
        Some(backstage_trayui::run),
    )
}

/// The product binary supplies the installed display and isolated services
/// and runs the tray message loop on the application thread.
pub fn run_with(
    display: Option<Arc<dyn Backend>>,
    isolated: Option<Arc<dyn Backend>>,
    tray: Option<impl FnOnce(Arc<dyn TrayController>) -> io::Result<()>>,
) -> io::Result<()> {
    run_configured(move |_, _| Ok((display, isolated)), tray)
}

pub type ConfiguredBackends = (Option<Arc<dyn Backend>>, Option<Arc<dyn Backend>>);

/// Backend construction may recover journals, so it runs only after startup
/// verifies the desktop and wins the daemon lock.
pub fn run_configured(
    create_backends: impl FnOnce(&Path, bool) -> io::Result<ConfiguredBackends>,
    tray: Option<impl FnOnce(Arc<dyn TrayController>) -> io::Result<()>>,
) -> io::Result<()> {
    run_with_maintenance_wake(
        move |home, default_home, _| create_backends(home, default_home),
        tray,
    )
}

fn run_with_maintenance_wake(
    create_backends: impl FnOnce(&Path, bool, SyncSender<()>) -> io::Result<ConfiguredBackends>,
    tray: Option<impl FnOnce(Arc<dyn TrayController>) -> io::Result<()>>,
) -> io::Result<()> {
    let (home, default_home, scheduled) = home()?;
    let executable = env::current_exe()?;
    let installed = InstalledMachine::for_executable(&executable)?;
    let startup_lease = installed
        .as_ref()
        .map(InstalledMachine::acquire_launch)
        .transpose()
        .map_err(|failure| match failure {
            MachineLaunchGateError::Busy => {
                io::Error::new(io::ErrorKind::WouldBlock, "Backstage setup is running")
            }
            MachineLaunchGateError::Io(error) => error,
        })?;
    let unprivileged = !process_is_elevated()? && platform::medium_integrity()?;
    let interactive = platform::interactive()?;
    if scheduled && !(unprivileged && interactive) {
        let (code, error) = if !unprivileged {
            (
                "elevated-task",
                "the Backstage startup task did not receive a medium-integrity token",
            )
        } else {
            (
                "no-interactive-desktop",
                "the Backstage startup task has no signed-in desktop",
            )
        };
        let _ = backstage_core::state::write_json(
            &home.join("startup-error.json"),
            &serde_json::json!({
                "ok": false, "code": code, "error": error,
            }),
        );
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, error));
    }
    if !(unprivileged && interactive) {
        return scheduled_task::start(&home, default_home);
    }
    if !platform::build().is_some_and(|build| build >= backstage_win::MINIMUM_WINDOWS_BUILD) {
        return Err(io::Error::other(
            "Backstage requires Windows 11 24H2 or later",
        ));
    }
    // The process manifest may already declare the same awareness. Set it
    // before any tray windows or application coordinate queries are created.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let server = match Server::bind(&home) {
        Ok(server) => server,
        Err(error) if error.raw_os_error() == Some(32) => return Ok(()), // sharing violation
        Err(error) => return Err(error),
    };
    let _ = fs::remove_file(home.join("startup-error.json"));
    // A single pending signal coalesces notifications received during maintenance.
    let (wake, maintenance_wake) = mpsc::sync_channel(1);
    let (display, isolated) = create_backends(&home, default_home, wake.clone())?;
    let shutdown = server.shutdown_handle();
    let daemon_shutdown = shutdown.clone();
    let platform = Arc::new(WindowsPlatform::new(executable, installed));
    let daemon = Arc::new(Daemon::new(
        home.clone(),
        default_home,
        display,
        isolated,
        platform,
        move || daemon_shutdown.trigger(),
    )?);

    drop(startup_lease);
    let request_daemon = daemon.clone();
    let serve = move || {
        server.serve(move |request, responder, cancellation| {
            let result = request_daemon.dispatch(&request, &|| cancellation.is_cancelled());
            finish(result, responder, &cancellation);
        })
    };
    let maintenance_daemon = daemon.clone();
    let maintenance_home = home.clone();
    let maintenance = thread::spawn(move || {
        let mut last_error = None;
        while !maintenance_daemon.stopping() {
            if let Err(error) = maintenance_daemon.maintain() {
                if maintenance_daemon.stopping() {
                    break;
                }
                let message = error.to_string();
                if last_error.as_deref() != Some(message.as_str()) {
                    log_error(&maintenance_home, &message);
                    last_error = Some(message);
                }
            } else {
                last_error = None;
            }
            let _ = maintenance_wake.recv_timeout(Duration::from_millis(50));
        }
    });
    let task_home = home.clone();
    let task_registration = thread::spawn(move || {
        if let Err(error) = scheduled_task::register(&task_home, default_home) {
            log_error(&task_home, &error.to_string());
        }
    });
    let result = if let Some(tray) = tray {
        let daemon = daemon.clone();
        let thread_daemon = daemon.clone();
        let pipe = thread::spawn(move || {
            let result = serve();
            thread_daemon
                .stopping
                .store(true, std::sync::atomic::Ordering::Release);
            result
        });
        let tray_result = tray(daemon);
        shutdown.trigger();
        tray_result.and(join_result(pipe))
    } else {
        serve()
    };
    daemon
        .stopping
        .store(true, std::sync::atomic::Ordering::Release);
    let _ = wake.try_send(());
    let _ = maintenance.join();
    let _ = task_registration.join();
    for backend in daemon.backends.iter().flatten() {
        if let Err(error) = backend.shutdown() {
            log_error(&home, &error.to_string());
        }
    }
    result
}

fn home() -> io::Result<(PathBuf, bool, bool)> {
    let default =
        PathBuf::from(env::var_os("LOCALAPPDATA").ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is unavailable")
        })?)
        .join("Backstage");
    let mut args = env::args_os().skip(1).peekable();
    let scheduled = args.peek().is_some_and(|arg| arg == "--scheduled");
    if scheduled {
        args.next();
    }
    let requested = match args.next() {
        None => env::var_os("BACKSTAGE_HOME").filter(|home| !home.is_empty()),
        Some(arg) if arg == "--home" => Some(
            args.next()
                .ok_or_else(|| io::Error::other("--home needs a path"))?,
        ),
        _ => return Err(io::Error::other("usage: backstage-tray [--home PATH]")),
    };
    if args.next().is_some() {
        return Err(io::Error::other("usage: backstage-tray [--home PATH]"));
    }
    let home = env::current_dir()?.join(requested.map_or_else(|| default.clone(), PathBuf::from));
    let default_home = same_home(&home, &default);
    Ok((home, default_home, scheduled))
}

fn same_home(home: &Path, expected: &Path) -> bool {
    home.as_os_str().eq_ignore_ascii_case(expected.as_os_str())
        || home.canonicalize().is_ok_and(|home| {
            expected
                .canonicalize()
                .is_ok_and(|expected| home.as_os_str().eq_ignore_ascii_case(expected.as_os_str()))
        })
}

fn finish(
    result: backstage_backend::BackendResult<Output>,
    responder: &mut Responder,
    cancellation: &Cancellation,
) {
    let result = match result {
        Ok(Output::Json(result)) => reply_json(responder, &result, crate::result_ok(&result)),
        Ok(Output::Text(mut text)) => {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            reply_bytes(responder, text.as_bytes(), 0)
        }
        Ok(Output::Log { path, lines }) => stream_log(&path, lines, responder, cancellation)
            .and_then(|()| responder.send(&Reply::Exit { code: 0 })),
        Err(error) => reply_json(responder, &error.as_json(), false),
    };
    if let Err(error) = result {
        let _ = reply_json(responder, &crate::error(error).as_json(), false);
    }
}

fn reply_json(
    responder: &mut Responder,
    value: &serde_json::Value,
    success: bool,
) -> io::Result<()> {
    let mut data = serde_json::to_vec(value).map_err(io::Error::other)?;
    data.push(b'\n');
    reply_bytes(responder, &data, if success { 0 } else { 1 })
}

fn reply_bytes(responder: &mut Responder, data: &[u8], code: i32) -> io::Result<()> {
    for chunk in data.chunks(32 * 1024) {
        responder.send(&Reply::Stdout {
            data: chunk.to_vec(),
        })?;
    }
    responder.send(&Reply::Exit { code })
}

fn stream_log(
    path: &Path,
    mut lines: u64,
    responder: &mut Responder,
    cancellation: &Cancellation,
) -> io::Result<()> {
    if lines == 0 {
        return Ok(());
    }
    let mut file = fs::File::open(path)?;
    let end = file.seek(SeekFrom::End(0))?;
    let mut start = end;
    let mut block = [0u8; 32 * 1024];
    'search: while start > 0 && !cancellation.is_cancelled() {
        let len = start.min(block.len() as u64) as usize;
        start -= len as u64;
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut block[..len])?;
        for index in (0..len).rev() {
            let line_start = start + index as u64 + 1;
            if block[index] == b'\n' && line_start < end {
                lines -= 1;
                if lines == 0 {
                    start = line_start;
                    break 'search;
                }
            }
        }
    }
    file.seek(SeekFrom::Start(start))?;
    let mut log = file.take(end - start);
    while !cancellation.is_cancelled() {
        let count = log.read(&mut block)?;
        if count == 0 {
            return Ok(());
        }
        responder.send(&Reply::Stdout {
            data: block[..count].to_vec(),
        })?;
    }
    Err(io::Error::new(
        io::ErrorKind::Interrupted,
        "command cancelled",
    ))
}

fn log_error(home: &Path, error: &str) {
    if let Ok(mut log) = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(home.join("daemon.log"))
    {
        let _ = writeln!(log, "{error}");
    }
}

fn join_result(handle: JoinHandle<io::Result<()>>) -> io::Result<()> {
    handle
        .join()
        .map_err(|_| io::Error::other("Backstage pipe thread panicked"))?
}
