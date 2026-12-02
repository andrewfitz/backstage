use crate::{CliResult, write_json};
use backstage_core::{
    args::Args,
    session::Session,
    settings::{Settings, run_local, status_values},
};
use serde_json::json;
use std::{env, path::PathBuf};

pub struct Home {
    pub path: PathBuf,
    pub is_default: bool,
}

pub fn backstage_home() -> CliResult<Home> {
    let default = env::var_os("LOCALAPPDATA")
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(path).join("Backstage"));
    if let Some(home) = env::var_os("BACKSTAGE_HOME").filter(|home| !home.is_empty()) {
        let path = std::path::absolute(home)?;
        let is_default = default
            .is_some_and(|standard| standard.as_os_str().eq_ignore_ascii_case(path.as_os_str()));
        return Ok(Home { path, is_default });
    }
    let path = default.ok_or("LOCALAPPDATA is unavailable")?;
    Ok(Home {
        path: std::path::absolute(path)?,
        is_default: true,
    })
}

pub fn without_daemon(args: &Args, home: &Home, session: &Session) -> CliResult<i32> {
    let daemon_required = "Backstage daemon is not running. Run backstage start.";
    let result = match args.command.as_str() {
        "stop" => json!({"ok": true, "session": session.id, "quit": [], "daemon": "not running"}),
        "list" => json!({"session": session.id, "apps": []}),
        "status" => {
            let settings = Settings::load(&home.path.join("settings.json"))?;
            json!({
                "ok": true,
                "home": home.path,
                "version": env!("CARGO_PKG_VERSION"),
                "daemon": null,
                "mode": settings.mode,
                "driver": "unknown",
                "elevated": false,
                "session": {"id": session.id, "from": session.source},
                "managedApps": [],
                "settings": status_values(&settings, home.is_default),
            })
        }
        "settings" => {
            let path = home.path.join("settings.json");
            let settings = run_local(args, &path, home.is_default)?.ok_or(daemon_required)?;
            let mut result = status_values(&settings, home.is_default);
            result["ok"] = json!(true);
            result["file"] = json!(path);
            result["daemon"] = json!("not running");
            result
        }
        _ => return Err(daemon_required.into()),
    };
    write_json(&result)?;
    Ok(0)
}
