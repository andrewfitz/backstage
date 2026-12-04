//! Operations implemented by the display daemon and isolated desktop helper.

use std::{
    collections::BTreeMap,
    fmt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod authority;
mod routing;
pub mod tray;

pub use authority::{
    DisplayBounds, OperationAuthority, ProcessAuthority, ProcessIdentity, WindowIdentity,
};
pub use backstage_core::settings::{BackendMode, Mode as RequestedMode};
pub use routing::{LaunchSelection, select_backend, select_backend_with};

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Strictness {
    #[default]
    BestEffort,
    Windows,
    Full,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LaunchTier {
    BestEffort,
    Hooked,
    Isolated,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Containment {
    BestEffort,
    Windows,
    Full,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Audio {
    Silent,
    MutedAfterStart,
    Attenuated,
    Unsupported,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Availability {
    pub available: bool,
    pub suspended: bool,
    pub reason: Option<String>,
}

impl Availability {
    pub const fn ready() -> Self {
        Self {
            available: true,
            suspended: false,
            reason: None,
        }
    }

    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            available: false,
            suspended: false,
            reason: Some(reason.into()),
        }
    }

    pub fn suspended(reason: impl Into<String>) -> Self {
        Self {
            available: false,
            suspended: true,
            reason: Some(reason.into()),
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DisplayRequest {
    Existing(u32),
    New,
}

#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationContext {
    pub session: String,
    pub cwd: PathBuf,
    pub settings: BTreeMap<String, String>,
}

/// The executor builds the normal Windows user environment and applies these
/// overrides. The server validates caller environment variable names.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchRequest {
    pub context: OperationContext,
    pub target: String,
    pub args: Vec<String>,
    pub open: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub explicit_environment: BTreeMap<String, String>,
    pub project_root: Option<PathBuf>,
    pub mode: RequestedMode,
    pub display: Option<DisplayRequest>,
    pub strictness: Strictness,
    pub measure_audio: bool,
    pub inaudible: bool,
    pub hook_dll: bool,
    pub taskbar: bool,
    pub deadline_millis: Option<u64>,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchProfile {
    pub tier: LaunchTier,
    pub containment: Containment,
    pub audio: Audio,
    pub audio_measurement: bool,
    pub requires_real_input: bool,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppTarget {
    pub pid: u32,
    pub birth: u64,
    pub name: String,
    pub app_id: Option<String>,
    pub executable: PathBuf,
    pub display: Option<u32>,
    pub user_owned: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchOutcome {
    pub app: AppTarget,
    /// Additional command result data supplied by the backend, such as dpiAwareness.
    pub result: Value,
}

#[derive(Debug, Clone)]
pub struct Adoption {
    pub app: AppTarget,
    pub audio: Audio,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandRequest {
    pub context: OperationContext,
    /// Canonical command name. For subcommands, argv retains the original words.
    pub command: String,
    pub argv: Vec<String>,
    /// The daemon verifies session ownership before forwarding. A full screenshot
    /// gets all the apps the requesting session owns in this backend and display.
    pub targets: Vec<AppTarget>,
    pub display: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendError {
    pub error: String,
    #[serde(default)]
    pub details: BTreeMap<String, Value>,
}

impl BackendError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            error: message.into(),
            details: BTreeMap::new(),
        }
    }

    pub fn needs(mut self, capability: &'static str) -> Self {
        self.details.insert("needs".into(), json!(capability));
        self
    }

    pub fn forwarded(mut self) -> Self {
        self.details.insert("forwarded".into(), json!(true));
        self
    }

    pub fn as_json(&self) -> Value {
        let mut result: serde_json::Map<_, _> = self.details.clone().into_iter().collect();
        result.insert("ok".into(), json!(false));
        result.insert("error".into(), json!(self.error));
        Value::Object(result)
    }
}

impl fmt::Display for BackendError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.error)
    }
}

impl std::error::Error for BackendError {}

pub type BackendResult<T> = Result<T, BackendError>;

pub trait Cancellation: Send + Sync {
    fn is_cancelled(&self) -> bool;

    fn check(&self) -> BackendResult<()> {
        if self.is_cancelled() {
            Err(BackendError::new("command cancelled"))
        } else {
            Ok(())
        }
    }
}

impl<F: Fn() -> bool + Send + Sync> Cancellation for F {
    fn is_cancelled(&self) -> bool {
        self()
    }
}

/// The daemon publishes ownership once persistence succeeds and launch cancellation is closed.
#[derive(Clone)]
pub struct LaunchCommit(Arc<AtomicBool>);

impl LaunchCommit {
    pub fn pending() -> (Self, impl FnOnce()) {
        let published = Arc::new(AtomicBool::new(false));
        (Self(published.clone()), move || {
            published.store(true, Ordering::Release);
        })
    }

    pub fn is_published(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Assessment is read-only: it must never start an executable or desktop
/// session. Launch is invoked once, on the selected backend.
pub trait Backend: Send + Sync {
    fn mode(&self) -> BackendMode;
    fn health(&self) -> Availability;

    fn launch_ready(&self) -> BackendResult<()> {
        let health = self.health();
        if health.available && !health.suspended {
            return Ok(());
        }
        let mode = self.mode();
        Err(BackendError::new(
            health
                .reason
                .unwrap_or_else(|| format!("{mode} mode is unavailable")),
        )
        .needs(mode.as_str()))
    }

    fn assess_launch(&self, request: &LaunchRequest) -> BackendResult<LaunchProfile>;
    fn launch(
        &self,
        request: &LaunchRequest,
        profile: &LaunchProfile,
        cancellation: &dyn Cancellation,
        commit: LaunchCommit,
    ) -> BackendResult<LaunchOutcome>;
    fn execute(
        &self,
        request: &CommandRequest,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value>;

    /// Reports whether the backend still owns this exact process or its job.
    fn is_live(&self, target: &AppTarget) -> bool;

    /// Polls topology, guards and launch state without acting on unowned apps.
    fn maintain(&self) -> BackendResult<()> {
        Ok(())
    }

    fn drain_adoptions(&self) -> BackendResult<Vec<Adoption>> {
        Ok(Vec::new())
    }

    fn exempt_visible_launch(&self, _target: &str, _cwd: &std::path::Path) -> BackendResult<()> {
        Ok(())
    }

    fn preview_windows(&self, _target: &AppTarget) -> BackendResult<Vec<tray::TrayWindow>> {
        Ok(Vec::new())
    }

    /// Leaves surviving user-owned applications on the user desktop.
    fn shutdown(&self) -> BackendResult<()> {
        Ok(())
    }
}
