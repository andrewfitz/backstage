use std::{
    collections::BTreeMap,
    error::Error,
    fmt, io,
    path::{Path, PathBuf},
    str::FromStr,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    args::Args,
    hotkey::{Hotkey, HotkeySetting},
    state::{read_json, with_lock, write_json},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Automatic,
    Display,
    Isolated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendMode {
    Display,
    Isolated,
}

impl BackendMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Display => "display",
            Self::Isolated => "isolated",
        }
    }
}

impl fmt::Display for BackendMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Display => "display",
            Self::Isolated => "isolated",
        }
    }

    /// The launch flag takes precedence over the command environment and saved settings.
    pub fn resolve(self, flag: Option<&str>, environment: Option<&str>) -> Result<Self, ModeError> {
        flag.or_else(|| environment.filter(|value| !value.is_empty()))
            .map(str::parse)
            .unwrap_or(Ok(self))
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Mode {
    type Err = ModeError;

    fn from_str(s: &str) -> Result<Self, ModeError> {
        match s.to_ascii_lowercase().as_str() {
            "automatic" => Ok(Self::Automatic),
            "display" => Ok(Self::Display),
            "isolated" => Ok(Self::Isolated),
            _ => Err(ModeError),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeError;

impl fmt::Display for ModeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("mode must be automatic, display, or isolated")
    }
}

impl Error for ModeError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AutoSendTarget {
    Exe(PathBuf),
    Aumid(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoSendRule {
    pub target: AutoSendTarget,
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default = "default_relaunch")]
    pub relaunch: bool,
}

fn default_relaunch() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub mode: Mode,
    pub hook_dll: bool,
    pub keep_in_menu_bar: Option<bool>,
    pub hotkey: Option<String>,
    pub start_at_login: Option<bool>,
    pub auto_send: Vec<AutoSendRule>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::Automatic,
            hook_dll: true,
            keep_in_menu_bar: None,
            hotkey: None,
            start_at_login: None,
            auto_send: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> io::Result<Self> {
        Ok(read_json(path)?.unwrap_or_default())
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        with_lock(path, || write_json(path, self))
    }

    /// Reload under the settings lock so independent changes are not overwritten.
    pub fn update(
        path: &Path,
        change: impl FnOnce(&mut Self) -> io::Result<()>,
    ) -> io::Result<Self> {
        with_lock(path, || {
            let current = Self::load(path)?;
            let mut updated = current.clone();
            change(&mut updated)?;
            if updated != current {
                write_json(path, &updated)?;
            }
            Ok(updated)
        })
    }

    pub fn keep_in_tray(&self, default_home: bool) -> bool {
        self.keep_in_menu_bar.unwrap_or(default_home)
    }
}

pub fn status_values(settings: &Settings, default_home: bool) -> Value {
    let keep = settings.keep_in_tray(default_home);
    let hotkey = match settings.hotkey.as_deref() {
        Some("default") => Hotkey::DEFAULT.to_string(),
        Some(value) => value.to_owned(),
        None if default_home => Hotkey::DEFAULT.to_string(),
        None => "off".to_owned(),
    };
    serde_json::json!({
        "autoHide": !keep,
        "keepInMenuBar": keep,
        "hotkey": hotkey,
        "startAtLogin": settings.start_at_login.unwrap_or(false),
        "autoSend": settings.auto_send,
        "mode": settings.mode,
        "hookDll": settings.hook_dll,
    })
}

pub fn parse_switch(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Some(true),
        "off" | "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

/// Read or change settings that have no OS side effects. The daemon handles the other actions.
pub fn run_local(args: &Args, path: &Path, default_home: bool) -> io::Result<Option<Settings>> {
    enum Change {
        Mode(Mode),
        KeepInTray(bool),
        HookDll(bool),
        Hotkey(String),
    }
    let value = args.pos(1).unwrap_or_default();
    let switch = || {
        parse_switch(value)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "expected on or off"))
    };
    let change = match (args.pos(0), args.pos(1)) {
        (None, _) | (Some("auto-send"), None | Some("list")) => {
            return Settings::load(path).map(Some);
        }
        (Some("start-at-login" | "auto-send"), _) => return Ok(None),
        (Some("mode"), _) => Change::Mode(value.parse().map_err(io::Error::other)?),
        (Some("auto-hide"), _) => Change::KeepInTray(!switch()?),
        (Some("keep-in-menu-bar"), _) => Change::KeepInTray(switch()?),
        (Some("hook-dll"), _) => Change::HookDll(switch()?),
        (Some("hotkey"), _) => {
            let setting =
                match HotkeySetting::parse(Some(value), default_home).map_err(io::Error::other)? {
                    HotkeySetting::Default => "default".to_owned(),
                    HotkeySetting::Off => "off".to_owned(),
                    HotkeySetting::Custom(key) => key.to_string(),
                };
            Change::Hotkey(setting)
        }
        (Some(_), _) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown Backstage setting",
            ));
        }
    };
    Settings::update(path, |settings| {
        match change {
            Change::Mode(mode) => settings.mode = mode,
            Change::KeepInTray(keep) => settings.keep_in_menu_bar = Some(keep),
            Change::HookDll(enabled) => settings.hook_dll = enabled,
            Change::Hotkey(setting) => settings.hotkey = Some(setting),
        }
        Ok(())
    })
    .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_mode_and_toggle_without_daemon() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let mode = ["settings", "mode", "Isolated"].map(str::to_owned);
        let toggle = ["settings", "hook-dll", "NO"].map(str::to_owned);
        run_local(&Args::parse(&mode).unwrap(), &path, false).unwrap();
        run_local(&Args::parse(&toggle).unwrap(), &path, false).unwrap();
        let saved = Settings::load(&path).unwrap();
        assert_eq!(saved.mode, Mode::Isolated);
        assert!(!saved.hook_dll);
    }

    #[test]
    fn updates_preserve_unknown_settings() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        write_json(&path, &serde_json::json!({"futureSetting": ["value"]})).unwrap();
        Settings::update(&path, |settings| {
            settings.mode = Mode::Display;
            Ok(())
        })
        .unwrap();
        let contents = read_json::<Value>(&path).unwrap().unwrap();
        assert_eq!(contents["mode"], "display");
        assert_eq!(contents["futureSetting"], serde_json::json!(["value"]));
    }
}
