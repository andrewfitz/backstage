use std::{
    error::Error,
    fmt, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    session::ProcessIdentity,
    settings::BackendMode,
    state::{read_json, write_json},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppOwner {
    Agent(String),
    User,
    Legacy,
}

impl AppOwner {
    pub fn is_agent(&self, session: &str) -> bool {
        matches!(self, Self::Agent(owner) if owner == session)
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Agent(owner) => owner,
            Self::User => "user",
            Self::Legacy => "legacy",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedApp {
    #[serde(flatten)]
    pub identity: ProcessIdentity,
    pub owner: AppOwner,
    pub name: String,
    pub app_id: Option<String>,
    pub exe: PathBuf,
    pub display: Option<u32>,
    pub mode: BackendMode,
    pub tier: Option<String>,
    pub containment: Option<String>,
    #[serde(default)]
    pub audio: Option<String>,
    #[serde(default)]
    pub log: Option<PathBuf>,
}

/// The daemon is the sole registry writer. Entries are in launch order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Registry {
    apps: Vec<ManagedApp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppTarget<'a> {
    Default,
    Pid(u32),
    App(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    InvalidIdentity,
    InvalidDisplay,
    DuplicatePid(u32),
    NotManaged(u32),
    OtherSession(u32),
    NoMatch(String),
    NoApps,
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIdentity => f.write_str("managed app needs a PID and process birth"),
            Self::InvalidDisplay => f.write_str("managed app display must be between 1 and 8"),
            Self::DuplicatePid(pid) => write!(f, "pid {pid} already has a managed app record"),
            Self::NotManaged(pid) => write!(f, "pid {pid} is not a live managed app"),
            Self::OtherSession(pid) => write!(
                f,
                "pid {pid} belongs to another backstage session; a session can only use apps it launched (see `backstage list`)"
            ),
            Self::NoMatch(name) => write!(
                f,
                "no managed app matching '{name}' in this session or sent backstage by the user"
            ),
            Self::NoApps => {
                f.write_str("no managed apps in this session; run `backstage launch <app>` first")
            }
        }
    }
}

impl Error for RegistryError {}

impl Registry {
    pub fn load(path: &Path) -> io::Result<Self> {
        let Some(records) = read_json::<Vec<ManagedApp>>(path)? else {
            return Ok(Self::default());
        };
        let mut registry = Self::default();
        for app in records {
            registry
                .insert(app)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        }
        Ok(registry)
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        write_json(path, self)
    }

    pub fn insert(&mut self, app: ManagedApp) -> Result<(), RegistryError> {
        if !app.identity.is_valid() {
            return Err(RegistryError::InvalidIdentity);
        }
        validate_display(app.display)?;
        if self
            .apps
            .iter()
            .any(|record| record.identity.pid == app.identity.pid)
        {
            return Err(RegistryError::DuplicatePid(app.identity.pid));
        }
        self.apps.push(app);
        Ok(())
    }

    pub fn remove(&mut self, identity: ProcessIdentity) -> Option<ManagedApp> {
        let index = self.apps.iter().position(|app| app.identity == identity)?;
        Some(self.apps.remove(index))
    }

    pub fn set_display(
        &mut self,
        identity: ProcessIdentity,
        display: Option<u32>,
    ) -> Result<(), RegistryError> {
        validate_display(display)?;
        let app = self
            .apps
            .iter_mut()
            .find(|app| app.identity == identity)
            .ok_or(RegistryError::NotManaged(identity.pid))?;
        app.display = display;
        Ok(())
    }

    pub fn retain(&mut self, keep: impl FnMut(&ManagedApp) -> bool) {
        self.apps.retain(keep);
    }

    pub fn retain_live(&mut self, mut birth: impl FnMut(u32) -> Option<u64>) {
        self.apps
            .retain(|app| app.identity.matches_birth(birth(app.identity.pid)));
    }

    /// Iterate stored metadata. Check the process birth before acting on a record.
    pub fn list<'a>(
        &'a self,
        session: &'a str,
        all: bool,
    ) -> impl DoubleEndedIterator<Item = &'a ManagedApp> + 'a {
        self.apps
            .iter()
            .filter(move |app| all || app.owner.is_agent(session))
    }

    /// Select from registered apps. The caller checks the identity against the live process
    /// before using it, including for explicit PIDs.
    pub fn select(
        &self,
        session: &str,
        target: AppTarget<'_>,
    ) -> Result<&ManagedApp, RegistryError> {
        match target {
            AppTarget::Default => self
                .apps
                .iter()
                .rev()
                .find(|app| app.owner.is_agent(session))
                .ok_or(RegistryError::NoApps),
            AppTarget::Pid(pid) => {
                let app = self
                    .apps
                    .iter()
                    .find(|app| app.identity.pid == pid)
                    .ok_or(RegistryError::NotManaged(pid))?;
                if matches!(app.owner, AppOwner::Agent(_)) && !app.owner.is_agent(session) {
                    return Err(RegistryError::OtherSession(pid));
                }
                Ok(app)
            }
            AppTarget::App(name) => {
                let lower = name.to_lowercase();
                let pick = |owner: &dyn Fn(&AppOwner) -> bool| {
                    let candidates = self.apps.iter().rev().filter(|app| owner(&app.owner));
                    candidates
                        .clone()
                        .find(|app| {
                            app.name.to_lowercase() == lower
                                || app
                                    .app_id
                                    .as_ref()
                                    .is_some_and(|id| id.to_lowercase() == lower)
                        })
                        .or_else(|| {
                            candidates
                                .clone()
                                .find(|app| app.name.to_lowercase().contains(&lower))
                        })
                };
                pick(&|owner| owner.is_agent(session))
                    .or_else(|| pick(&|owner| *owner == AppOwner::User))
                    .ok_or_else(|| RegistryError::NoMatch(name.into()))
            }
        }
    }
}

fn validate_display(display: Option<u32>) -> Result<(), RegistryError> {
    if display.is_some_and(|slot| !(1..=8).contains(&slot)) {
        return Err(RegistryError::InvalidDisplay);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(pid: u32, owner: AppOwner, name: &str) -> ManagedApp {
        ManagedApp {
            identity: ProcessIdentity { pid, birth: 42 },
            owner,
            name: name.into(),
            app_id: None,
            exe: PathBuf::from(name),
            display: Some(1),
            mode: BackendMode::Display,
            tier: None,
            containment: None,
            audio: None,
            log: None,
        }
    }

    #[test]
    fn target_selection_respects_sessions_and_explicit_user_access() {
        let mut registry = Registry::default();
        registry
            .insert(app(1, AppOwner::Agent("one".into()), "Note"))
            .unwrap();
        registry
            .insert(app(2, AppOwner::Agent("two".into()), "Editor"))
            .unwrap();
        registry.insert(app(3, AppOwner::User, "Note")).unwrap();
        assert_eq!(registry.list("one", false).count(), 1);
        assert_eq!(
            registry
                .select("one", AppTarget::Default)
                .unwrap()
                .identity
                .pid,
            1
        );
        assert_eq!(
            registry
                .select("one", AppTarget::App("NOTE"))
                .unwrap()
                .identity
                .pid,
            1
        );
        assert_eq!(
            registry
                .select("two", AppTarget::App("NOTE"))
                .unwrap()
                .identity
                .pid,
            3
        );
        assert_eq!(
            registry.select("one", AppTarget::Pid(2)),
            Err(RegistryError::OtherSession(2))
        );
        registry.retain_live(|pid| if pid == 1 { Some(43) } else { Some(42) });
        assert_eq!(
            registry.select("one", AppTarget::Pid(1)),
            Err(RegistryError::NotManaged(1))
        );
    }
}
