use std::{
    collections::BTreeMap,
    error::Error,
    fmt, io,
    path::{Path, PathBuf},
    str::FromStr,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::state::{read_json, with_lock, write_json};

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

#[cfg(test)]
mod tests {
    use super::*;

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
