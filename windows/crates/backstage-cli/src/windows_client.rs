use crate::{
    CliResult,
    offline::{backstage_home, without_daemon},
};
use backstage_core::{
    args::Args,
    session::{ProcessIdentity, Session, derive_session},
};
use backstage_ipc::{
    Client, LAUNCH_ENV_ALLOWLIST, PROTOCOL_VERSION, Reply, Request, SETTINGS_ALLOWLIST,
};
use std::{
    collections::BTreeMap,
    env,
    io::{self, Write},
    path::Path,
    process, thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, ERROR_SEM_TIMEOUT};

mod cleanup;
mod processes;
mod startup;

pub use cleanup::cleanup_user;

pub fn forward(argv: Vec<String>, args: &Args) -> CliResult<i32> {
    let home = backstage_home()?;
    let exe = env::current_exe()?.with_file_name("backstage-tray.exe");
    let session = caller_session()?;
    let launch_env = if args.command == "launch" {
        read_variables(LAUNCH_ENV_ALLOWLIST)
    } else {
        BTreeMap::new()
    };
    let request = Request {
        protocol: PROTOCOL_VERSION,
        argv,
        cwd: env::current_dir()?,
        settings: read_variables(SETTINGS_ALLOWLIST),
        session: session.id.clone(),
        session_source: session.source.clone(),
        client_pid: process::id(),
        launch_env,
    };
    request.validate()?;

    let mut client = match Client::connect(&home.path, &exe) {
        Ok(client) => client,
        Err(error) if error.kind() == io::ErrorKind::NotFound => match args.command.as_str() {
            "launch" | "start" => {
                let attempt = startup::activate(&home, &exe)?;
                match wait_for_daemon(&home.path, &exe) {
                    Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                        return Err(attempt.diagnostic().unwrap_or(error).into());
                    }
                    result => result?,
                }
            }
            _ => return without_daemon(args, &home, &session),
        },
        Err(error) if busy(&error) => wait_for_daemon(&home.path, &exe)?,
        Err(error) => return Err(error.into()),
    };

    client.send(&request)?;
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    loop {
        match client.recv()? {
            Reply::Stdout { data } => {
                stdout.write_all(&data)?;
                stdout.flush()?;
            }
            Reply::Stderr { data } => {
                stderr.write_all(&data)?;
                stderr.flush()?;
            }
            Reply::Exit { code } => return Ok(code),
        }
    }
}

fn busy(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error().map(|code| code as u32),
        Some(ERROR_PIPE_BUSY | ERROR_SEM_TIMEOUT)
    )
}

fn wait_for_daemon(home: &Path, exe: &Path) -> io::Result<Client> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match Client::connect(home, exe) {
            Ok(client) => return Ok(client),
            Err(error) if error.kind() == io::ErrorKind::NotFound || busy(&error) => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for the Backstage daemon",
                    ));
                }
                thread::sleep(Duration::from_millis(40));
            }
            Err(error) => return Err(error),
        }
    }
}

fn read_variables(names: &[&str]) -> BTreeMap<String, String> {
    names
        .iter()
        .filter_map(|&name| env::var(name).ok().map(|value| (name.into(), value)))
        .collect()
}

fn caller_session() -> CliResult<Session> {
    let env = read_variables(processes::SESSION_VARIABLES);
    let pid = process::id();
    if env
        .get("BACKSTAGE_SESSION")
        .is_some_and(|id| !id.is_empty())
    {
        return Ok(derive_session(
            &env,
            ProcessIdentity { pid, birth: 0 },
            &|_| None,
            None,
        )?);
    }
    let ancestors = processes::snapshot(pid)?;
    Ok(derive_session(
        &env,
        ancestors.caller,
        &|pid| ancestors.snapshots.get(&pid).cloned(),
        ancestors.console,
    )?)
}
