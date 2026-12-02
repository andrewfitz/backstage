//! In-process control used by the per-user Windows tray UI.

use backstage_core::settings::{Mode, Settings};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{AppTarget, Availability, BackendMode, BackendResult};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayApp {
    pub target: AppTarget,
    pub mode: BackendMode,
    pub session: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraySnapshot {
    pub apps: Vec<TrayApp>,
    pub settings: Settings,
    pub display: Availability,
    pub isolated: Availability,
    pub keep_in_tray: bool,
    pub can_install_display_driver: bool,
    pub default_home: bool,
    #[serde(default = "default_tray_enabled")]
    pub tray_enabled: bool,
}

fn default_tray_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Copy)]
pub struct TrayWindow {
    pub hwnd: u64,
    pub pid: u32,
    pub birth: u64,
}

#[derive(Debug, Clone)]
pub enum TrayAction {
    SendFront { window: TrayWindow, confirmed: bool },
    Show { pid: u32, birth: u64 },
    Quit { pid: u32, birth: u64, force: bool },
    SelectMode(Mode),
    KeepInTray(bool),
    StartAtLogin(bool),
    InstallDisplayDriver,
    OpenIsolatedDesktop,
    QuitBackstage,
}

pub trait TrayController: Send + Sync {
    fn snapshot(&self) -> BackendResult<TraySnapshot>;
    fn perform(&self, action: TrayAction) -> BackendResult<Value>;

    fn preview_windows(&self, _pid: u32, _birth: u64) -> BackendResult<Vec<TrayWindow>> {
        Ok(Vec::new())
    }

    fn should_exit(&self) -> bool {
        false
    }
}
