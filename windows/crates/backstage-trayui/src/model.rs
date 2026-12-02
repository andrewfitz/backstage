use backstage_backend::tray::TraySnapshot;
use backstage_backend::{Availability, BackendMode, RequestedMode};
use serde::Serialize;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuModel {
    pub app_count: usize,
    pub tray_enabled: bool,
    pub icon_visible: bool,
    pub tooltip: String,
    pub send: MenuItem,
    pub shortcut: Option<String>,
    pub apps: Vec<AppMenu>,
    pub settings: SettingsMenu,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppMenu {
    pub pid: u32,
    pub birth: u64,
    pub name: String,
    pub mode: BackendMode,
    pub preview: PreviewKind,
    pub label: String,
    pub show: MenuItem,
    pub quit: MenuItem,
    pub force_quit: MenuItem,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PreviewKind {
    Live,
    Viewer,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsMenu {
    pub automatic: MenuItem,
    pub display: MenuItem,
    pub isolated: MenuItem,
    pub keep_in_tray: MenuItem,
    pub start_at_login: MenuItem,
    pub install_driver: MenuItem,
    pub open_isolated: MenuItem,
    pub quit_backstage: MenuItem,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct MenuItem {
    pub label: &'static str,
    pub enabled: bool,
    pub checked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl MenuItem {
    fn new(label: &'static str) -> Self {
        Self {
            label,
            enabled: true,
            checked: false,
            reason: None,
        }
    }

    fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    fn availability(mut self, availability: &Availability) -> Self {
        self.enabled = availability.available && !availability.suspended;
        if !self.enabled {
            self.reason = Some(availability.reason.clone().unwrap_or_else(|| {
                if availability.suspended {
                    "Suspended"
                } else {
                    "Unavailable"
                }
                .into()
            }));
        }
        self
    }

    fn enabled(mut self, enabled: bool, reason: &'static str) -> Self {
        self.enabled = enabled;
        if !enabled {
            self.reason = Some(reason.into());
        }
        self
    }
}

/// The shortcut is the binding that actually registered. It can differ from the
/// saved setting if Windows or another application already uses that shortcut.
pub fn menu_model(snapshot: &TraySnapshot, shortcut: Option<&str>) -> MenuModel {
    let mut apps = snapshot
        .apps
        .iter()
        .map(|app| {
            let target = &app.target;
            let name: String = target
                .name
                .chars()
                .take(96)
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .collect();
            let name = if name.trim().is_empty() {
                "Application".into()
            } else {
                name
            };
            let backend = match app.mode {
                BackendMode::Display => "Hidden display",
                BackendMode::Isolated => "Isolated desktop",
            };
            AppMenu {
                pid: target.pid,
                birth: target.birth,
                label: format!("{name} — {backend}, PID {}", target.pid),
                name,
                mode: app.mode,
                preview: match app.mode {
                    BackendMode::Display
                        if snapshot.display.available && !snapshot.display.suspended =>
                    {
                        PreviewKind::Live
                    }
                    BackendMode::Display => PreviewKind::Unavailable,
                    BackendMode::Isolated => PreviewKind::Viewer,
                },
                show: MenuItem::new(match app.mode {
                    BackendMode::Display => "Show on My Screen",
                    BackendMode::Isolated => "Show in Viewer",
                }),
                quit: MenuItem::new("Quit"),
                force_quit: MenuItem::new("Force Quit").enabled(
                    !target.user_owned,
                    "Backstage can force quit only apps it launched",
                ),
            }
        })
        .collect::<Vec<_>>();
    apps.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.pid.cmp(&right.pid))
            .then_with(|| left.birth.cmp(&right.birth))
    });
    let app_count = apps.len();
    let tooltip = match app_count {
        0 => "Backstage · No apps".into(),
        1 => "Backstage · 1 app".into(),
        count => format!("Backstage · {count} apps"),
    };
    let mode = snapshot.settings.mode;
    MenuModel {
        app_count,
        tray_enabled: snapshot.tray_enabled,
        icon_visible: snapshot.tray_enabled && (snapshot.keep_in_tray || app_count != 0),
        tooltip,
        send: MenuItem::new("Send Front Window Backstage").availability(&snapshot.display),
        shortcut: shortcut
            .filter(|_| snapshot.tray_enabled)
            .map(str::to_owned),
        apps,
        settings: SettingsMenu {
            automatic: MenuItem::new("Automatic").checked(mode == RequestedMode::Automatic),
            display: MenuItem::new("Hidden Display")
                .checked(mode == RequestedMode::Display)
                .availability(&snapshot.display),
            isolated: MenuItem::new("Isolated Desktop")
                .checked(mode == RequestedMode::Isolated)
                .availability(&snapshot.isolated),
            keep_in_tray: MenuItem::new("Keep in Tray").checked(snapshot.keep_in_tray),
            start_at_login: MenuItem::new("Start at Login")
                .checked(snapshot.settings.start_at_login.unwrap_or(false)),
            install_driver: MenuItem::new("Install Display Driver").enabled(
                snapshot.can_install_display_driver,
                "Driver installation unavailable",
            ),
            open_isolated: MenuItem::new("Open Isolated Desktop").availability(&snapshot.isolated),
            quit_backstage: MenuItem::new("Quit Backstage"),
        },
    }
}

#[cfg(test)]
mod tests {
    use backstage_backend::{AppTarget, tray::TrayApp};
    use backstage_core::settings::Settings;

    use super::*;

    fn snapshot() -> TraySnapshot {
        TraySnapshot {
            apps: Vec::new(),
            settings: Settings::default(),
            display: Availability::suspended("No active physical display"),
            isolated: Availability::ready(),
            default_home: true,
            tray_enabled: true,
            keep_in_tray: false,
            can_install_display_driver: false,
        }
    }

    fn app(pid: u32, user_owned: bool, mode: BackendMode) -> TrayApp {
        TrayApp {
            target: AppTarget {
                pid,
                birth: u64::from(pid) + 50,
                name: if user_owned { "Editor" } else { "browser" }.into(),
                app_id: None,
                executable: "example.exe".into(),
                display: None,
                user_owned,
            },
            mode,
            session: "fixture".into(),
        }
    }

    #[test]
    fn idle_menu_hides_icon_and_reports_unavailable_backend() {
        let model = menu_model(&snapshot(), None);
        assert!(!model.icon_visible);
        assert_eq!(model.tooltip, "Backstage · No apps");
        assert!(!model.send.enabled);
        assert_eq!(
            model.send.reason.as_deref(),
            Some("No active physical display")
        );
        assert!(model.settings.automatic.checked);
        assert!(!model.settings.display.enabled);
        assert!(model.settings.open_isolated.enabled);
        assert!(!model.settings.install_driver.enabled);
    }

    #[test]
    fn orders_apps_and_limits_force_quit_to_launched_apps() {
        let mut snapshot = snapshot();
        snapshot.display = Availability::ready();
        snapshot.can_install_display_driver = true;
        snapshot.settings.mode = RequestedMode::Isolated;
        snapshot.settings.start_at_login = Some(true);
        snapshot.apps = vec![
            app(7, true, BackendMode::Display),
            app(9, false, BackendMode::Isolated),
            app(2, true, BackendMode::Display),
        ];
        let model = menu_model(&snapshot, Some("ctrl+alt+shift+b"));
        assert!(model.icon_visible);
        assert!(model.send.enabled);
        assert_eq!(model.shortcut.as_deref(), Some("ctrl+alt+shift+b"));
        assert_eq!(model.tooltip, "Backstage · 3 apps");
        assert_eq!(
            model.apps.iter().map(|row| row.pid).collect::<Vec<_>>(),
            [9, 2, 7]
        );
        assert_eq!(model.apps[0].show.label, "Show in Viewer");
        assert_eq!(model.apps[0].preview, PreviewKind::Viewer);
        assert!(model.apps[0].force_quit.enabled);
        assert_eq!(model.apps[1].show.label, "Show on My Screen");
        assert_eq!(model.apps[1].preview, PreviewKind::Live);
        assert!(!model.apps[1].force_quit.enabled);
        assert_eq!(model.apps[1].birth, 52);
        assert!(model.settings.isolated.checked);
        assert!(model.settings.start_at_login.checked);
        assert!(model.settings.install_driver.enabled);
    }

    #[test]
    fn disabled_tray_hides_the_icon_and_shortcut_with_running_apps() {
        let mut snapshot = snapshot();
        snapshot.tray_enabled = false;
        snapshot.keep_in_tray = true;
        snapshot.apps.push(app(7, false, BackendMode::Display));
        let model = menu_model(&snapshot, Some("ctrl+alt+win+b"));
        assert_eq!(model.app_count, 1);
        assert!(!model.tray_enabled);
        assert!(!model.icon_visible);
        assert_eq!(model.shortcut, None);
    }
}
