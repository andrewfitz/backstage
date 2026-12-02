use backstage_core::{
    args::{Args, help},
    session::{ProcessIdentity, ProcessSnapshot, derive_verified_session},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    env,
    error::Error,
    io::{self, Read, Write},
    process,
};

mod offline;
#[cfg(windows)]
mod windows_client;

type CliResult<T> = Result<T, Box<dyn Error>>;

fn main() {
    let result = (|| {
        let raw = env::args_os()
            .skip(1)
            .map(|arg| {
                arg.into_string()
                    .map_err(|_| "arguments must be valid Unicode")
            })
            .collect::<Result<Vec<_>, _>>()?;
        run(raw)
    })();
    match result {
        Ok(status) => process::exit(status),
        Err(error) => {
            let _ = write_json(&json!({"ok": false, "error": error.to_string()}));
            process::exit(1);
        }
    }
}

fn run(raw: Vec<String>) -> CliResult<i32> {
    let args = Args::parse(&raw)?;
    if args.command == "help" || args.has("help") {
        io::stdout().write_all(help(Some(&args.command)).as_bytes())?;
        return Ok(0);
    }
    match args.command.as_str() {
        "version" => writeln!(io::stdout(), "backstage {}", env!("CARGO_PKG_VERSION"))?,
        "__session" => return session_fixture(),
        "skill" | "hook" | "install" | "uninstall" | "__classify" => {
            return Err("agent integration is unavailable in this build".into());
        }
        _ => {
            #[cfg(windows)]
            return windows_client::forward(raw, &args);

            #[cfg(not(windows))]
            {
                let env = std::env::var("BACKSTAGE_SESSION")
                    .ok()
                    .map(|id| BTreeMap::from([("BACKSTAGE_SESSION".into(), id)]))
                    .unwrap_or_default();
                let session = derive_verified_session(&env, &[], None)?;
                return offline::without_daemon(
                    &args.command,
                    &offline::backstage_home()?,
                    &session,
                );
            }
        }
    }
    Ok(0)
}

fn write_json(value: &serde_json::Value) -> io::Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, value)?;
    writeln!(output)?;
    output.flush()
}

#[derive(Deserialize)]
struct SessionFixture {
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    ancestors: Vec<ProcessSnapshot>,
    console: Option<ProcessIdentity>,
}

fn session_fixture() -> CliResult<i32> {
    const LIMIT: u64 = 1024 * 1024;
    let mut data = Vec::new();
    io::stdin().lock().take(LIMIT + 1).read_to_end(&mut data)?;
    if data.len() as u64 > LIMIT {
        return Err("session fixture exceeds 1 MiB".into());
    }
    let fixture: SessionFixture = serde_json::from_slice(&data)?;
    let session = derive_verified_session(&fixture.env, &fixture.ancestors, fixture.console)?;
    write_json(&json!({"id": session.id, "from": session.source}))?;
    Ok(0)
}
