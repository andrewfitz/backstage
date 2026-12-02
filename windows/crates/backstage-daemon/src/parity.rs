//! Platform-independent decisions for daemon operations. Callers supply observations
//! from the Windows runtime while holding the appropriate state locks.

mod displays;
pub use backstage_core::hotkey::*;
pub use displays::*;

use std::path::Path;

use backstage_core::settings::{AutoSendRule, AutoSendTarget};

/// Paths are the executable's resolved image path and the actual Windows directory.
/// The caller resolves filesystem aliases before comparing paths.
#[derive(Clone, Copy, Debug)]
pub struct AppFacts<'a> {
    pub exe: &'a Path,
    pub aumid: Option<&'a str>,
    pub windows_directory: &'a Path,
    pub shell_host: bool,
    pub backstage_process: bool,
    pub elevated: bool,
    pub responsible_for_backstage: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendRefusal {
    DisplayUnavailable,
    AudioUnavailable,
    ProcessGone,
    UnverifiedImage,
    Backstage,
    WindowsSystemApp,
    Elevated,
    AlreadyManaged,
    OtherBackstageDisplay,
    WindowQueryFailed,
    NoOpenWindow,
    ExclusiveFullScreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendCaution {
    TerminalAgentOrRemoteControl,
    BackstageHost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendDecision {
    Send,
    Confirm(SendCaution),
    Refuse(SendRefusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Windows {
    Unavailable,
    NoOpenWindow,
    Open,
    ExclusiveFullScreen,
}

#[derive(Clone, Copy, Debug)]
pub struct SendFacts<'a> {
    pub app: AppFacts<'a>,
    pub display_available: bool,
    pub audio_available: bool,
    pub live: bool,
    pub managed: bool,
    pub on_other_backstage_display: bool,
    pub windows: Windows,
}

fn path_key(path: &Path) -> Option<String> {
    let path = path.to_str()?.replace('/', "\\");
    let path = match path.strip_prefix("\\\\?\\") {
        Some(rest)
            if rest
                .get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("UNC\\")) =>
        {
            format!("\\\\{}", &rest[4..])
        }
        Some(rest) => rest.to_owned(),
        None => path,
    };
    let path = path.trim_end_matches('\\').to_ascii_uppercase();
    absolute_windows_path(&path).then_some(path)
}

fn absolute_windows_path(key: &str) -> bool {
    if let Some(unc) = key.strip_prefix(r"\\") {
        let mut parts = unc.split('\\');
        let valid = |part: &str| !matches!(part, "" | "." | ".." | "?");
        return parts.next().is_some_and(valid)
            && parts.next().is_some_and(valid)
            && parts.all(valid);
    }
    let bytes = key.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1..3) == Some(b":\\")
        && key[3..]
            .split('\\')
            .all(|part| !matches!(part, "" | "." | ".."))
}

pub fn send_refusal(app: &AppFacts<'_>) -> Option<SendRefusal> {
    let Some(exe) = path_key(app.exe) else {
        return Some(SendRefusal::UnverifiedImage);
    };
    let file = exe.rsplit('\\').next().unwrap_or_default();
    if app.backstage_process
        || matches!(
            file,
            "BACKSTAGE.EXE"
                | "BACKSTAGE-DAEMON.EXE"
                | "BACKSTAGE-STAGE.EXE"
                | "BACKSTAGE-TRAYUI.EXE"
                | "BACKSTAGE-VIEWER.EXE"
                | "BACKSTAGE-SETUP.EXE"
        )
    {
        return Some(SendRefusal::Backstage);
    }

    let Some(windows_directory) = path_key(app.windows_directory) else {
        return Some(SendRefusal::UnverifiedImage);
    };
    if app.shell_host
        || matches!(
            file,
            "EXPLORER.EXE"
                | "SHELLEXPERIENCEHOST.EXE"
                | "SHELLHOST.EXE"
                | "STARTMENUEXPERIENCEHOST.EXE"
                | "SEARCHHOST.EXE"
                | "SEARCHAPP.EXE"
                | "RUNTIMEBROKER.EXE"
                | "APPLICATIONFRAMEHOST.EXE"
                | "DWM.EXE"
                | "TASKHOSTW.EXE"
                | "WIDGETS.EXE"
        )
        || exe == windows_directory
        || exe
            .strip_prefix(&windows_directory)
            .is_some_and(|suffix| suffix.starts_with('\\'))
    {
        return Some(SendRefusal::WindowsSystemApp);
    }
    if app.elevated {
        return Some(SendRefusal::Elevated);
    }
    None
}

pub fn send_caution(app: &AppFacts<'_>) -> Option<SendCaution> {
    let exe = path_key(app.exe)?;
    let file = exe.rsplit('\\').next().unwrap_or_default();
    if matches!(
        file,
        "WINDOWSTERMINAL.EXE"
            | "WT.EXE"
            | "OPENCONSOLE.EXE"
            | "CMD.EXE"
            | "POWERSHELL.EXE"
            | "PWSH.EXE"
            | "ALACRITTY.EXE"
            | "WEZTERM-GUI.EXE"
            | "WARP.EXE"
            | "KITTY.EXE"
            | "HYPER.EXE"
            | "CLAUDE.EXE"
            | "CODEX.EXE"
            | "CHATGPT.EXE"
            | "PARSEC.EXE"
            | "PARSECD.EXE"
            | "ANYDESK.EXE"
            | "TEAMVIEWER.EXE"
            | "RUSTDESK.EXE"
            | "MSRDC.EXE"
    ) {
        Some(SendCaution::TerminalAgentOrRemoteControl)
    } else if app.responsible_for_backstage {
        Some(SendCaution::BackstageHost)
    } else {
        None
    }
}

pub fn assess_send(facts: &SendFacts<'_>, confirmed: bool) -> SendDecision {
    let refusal = if !facts.display_available {
        Some(SendRefusal::DisplayUnavailable)
    } else if !facts.audio_available {
        Some(SendRefusal::AudioUnavailable)
    } else if !facts.live {
        Some(SendRefusal::ProcessGone)
    } else if let Some(reason) = send_refusal(&facts.app) {
        Some(reason)
    } else if facts.managed {
        Some(SendRefusal::AlreadyManaged)
    } else if facts.on_other_backstage_display {
        Some(SendRefusal::OtherBackstageDisplay)
    } else {
        match facts.windows {
            Windows::Unavailable => Some(SendRefusal::WindowQueryFailed),
            Windows::NoOpenWindow => Some(SendRefusal::NoOpenWindow),
            Windows::ExclusiveFullScreen => Some(SendRefusal::ExclusiveFullScreen),
            Windows::Open => None,
        }
    };

    if let Some(reason) = refusal {
        return SendDecision::Refuse(reason);
    }
    if !confirmed && let Some(reason) = send_caution(&facts.app) {
        return SendDecision::Confirm(reason);
    }
    SendDecision::Send
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoSendTrigger {
    FreshLaunch,
    AlreadyRunning,
}

#[derive(Clone, Copy, Debug)]
pub struct AutoSendFacts<'a> {
    pub send: SendFacts<'a>,
    pub trigger: AutoSendTrigger,
    pub show_exempt: bool,
    pub agent_launch_pending: bool,
    pub own_relaunch_pending: bool,
    /// A launch is only eligible for relaunch if its launch context can be
    /// preserved and the runtime has established that it is safe to restart.
    pub can_relaunch_safely: bool,
    pub send_busy: bool,
    /// Monotonic timestamps for retrying an already queued send.
    pub queued_at: Option<u64>,
    pub monotonic_now: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoSendDecision {
    Ignore,
    Wait,
    SendAsIs,
    RelaunchHidden,
}

pub const AUTO_SEND_WINDOW_TIMEOUT_SECS: u64 = 30;

pub fn matches_auto_send_rule(rule: &AutoSendRule, app: &AppFacts<'_>, now: u64) -> bool {
    if rule.expires_at.is_some_and(|expires_at| expires_at <= now) {
        return false;
    }
    match &rule.target {
        AutoSendTarget::Exe(path) => {
            path_key(path).is_some_and(|key| path_key(app.exe).as_ref() == Some(&key))
        }
        AutoSendTarget::Aumid(aumid) => !aumid.is_empty() && app.aumid == Some(aumid.as_str()),
    }
}

pub fn decide_auto_send(
    facts: &AutoSendFacts<'_>,
    rules: &[AutoSendRule],
    wall_epoch: u64,
) -> AutoSendDecision {
    let send = &facts.send;
    let Some(rule) = rules
        .iter()
        .find(|rule| matches_auto_send_rule(rule, &send.app, wall_epoch))
    else {
        return AutoSendDecision::Ignore;
    };

    if facts.show_exempt
        || facts.agent_launch_pending
        || facts.own_relaunch_pending
        || facts.queued_at.is_some_and(|queued_at| {
            facts.monotonic_now.saturating_sub(queued_at) > AUTO_SEND_WINDOW_TIMEOUT_SECS
        })
    {
        return AutoSendDecision::Ignore;
    }
    let decision = assess_send(send, rule.confirmed);
    if matches!(
        decision,
        SendDecision::Refuse(
            SendRefusal::DisplayUnavailable
                | SendRefusal::AudioUnavailable
                | SendRefusal::ProcessGone
                | SendRefusal::UnverifiedImage
                | SendRefusal::WindowsSystemApp
                | SendRefusal::Backstage
                | SendRefusal::Elevated
                | SendRefusal::AlreadyManaged
                | SendRefusal::OtherBackstageDisplay
        )
    ) || (!rule.confirmed && send_caution(&send.app).is_some())
    {
        return AutoSendDecision::Ignore;
    }
    if facts.send_busy {
        return AutoSendDecision::Wait;
    }
    if rule.relaunch
        && facts.trigger == AutoSendTrigger::FreshLaunch
        && facts.can_relaunch_safely
        && facts.queued_at.is_none()
        && matches!(send.windows, Windows::Open | Windows::NoOpenWindow)
    {
        return AutoSendDecision::RelaunchHidden;
    }
    match decision {
        SendDecision::Send => AutoSendDecision::SendAsIs,
        SendDecision::Refuse(
            SendRefusal::WindowQueryFailed
            | SendRefusal::NoOpenWindow
            | SendRefusal::ExclusiveFullScreen,
        ) => AutoSendDecision::Wait,
        _ => AutoSendDecision::Ignore,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send_facts(exe: &str) -> SendFacts<'_> {
        SendFacts {
            app: AppFacts {
                exe: Path::new(exe),
                aumid: None,
                windows_directory: Path::new(r"C:\Windows"),
                shell_host: false,
                backstage_process: false,
                elevated: false,
                responsible_for_backstage: false,
            },
            display_available: true,
            audio_available: true,
            live: true,
            managed: false,
            on_other_backstage_display: false,
            windows: Windows::Open,
        }
    }

    #[test]
    fn confirmation_does_not_bypass_refusals() {
        let mut terminal = send_facts(r"C:\Apps\WindowsTerminal.exe");
        assert_eq!(
            assess_send(&terminal, false),
            SendDecision::Confirm(SendCaution::TerminalAgentOrRemoteControl),
        );
        assert_eq!(assess_send(&terminal, true), SendDecision::Send);
        terminal.windows = Windows::ExclusiveFullScreen;
        assert_eq!(
            assess_send(&terminal, true),
            SendDecision::Refuse(SendRefusal::ExclusiveFullScreen),
        );
        let system = send_facts(r"\\?\c:\WINDOWS\System32\tool.exe");
        assert_eq!(
            assess_send(&system, true),
            SendDecision::Refuse(SendRefusal::WindowsSystemApp),
        );
        assert_eq!(
            assess_send(&send_facts(r"C:\WindowsTools\tool.exe"), false),
            SendDecision::Send,
        );
    }

    #[test]
    fn an_existing_editor_is_sent_as_is_and_a_fresh_editor_can_relaunch() {
        let rules = [AutoSendRule {
            target: AutoSendTarget::Exe(r"c:/EDITORS/editor.exe".into()),
            relaunch: true,
            confirmed: false,
            expires_at: Some(100),
        }];
        let mut facts = AutoSendFacts {
            send: send_facts(r"\\?\C:\Editors\Editor.exe"),
            trigger: AutoSendTrigger::AlreadyRunning,
            show_exempt: false,
            agent_launch_pending: false,
            own_relaunch_pending: false,
            can_relaunch_safely: true,
            send_busy: false,
            queued_at: None,
            monotonic_now: 0,
        };
        assert_eq!(
            decide_auto_send(&facts, &rules, 99),
            AutoSendDecision::SendAsIs
        );
        assert_eq!(
            decide_auto_send(&facts, &rules, 100),
            AutoSendDecision::Ignore
        );
        facts.trigger = AutoSendTrigger::FreshLaunch;
        assert_eq!(
            decide_auto_send(&facts, &rules, 99),
            AutoSendDecision::RelaunchHidden
        );
        facts.agent_launch_pending = true;
        assert_eq!(
            decide_auto_send(&facts, &rules, 99),
            AutoSendDecision::Ignore
        );
        facts.agent_launch_pending = false;
        facts.send.windows = Windows::NoOpenWindow;
        facts.queued_at = Some(0);
        assert_eq!(decide_auto_send(&facts, &rules, 99), AutoSendDecision::Wait);
        facts.monotonic_now = 31;
        assert_eq!(
            decide_auto_send(&facts, &rules, 99),
            AutoSendDecision::Ignore
        );
    }

    #[test]
    fn default_hotkey_has_one_fallback_and_custom_bindings_do_not() {
        let default = HotkeySetting::parse(None, true).unwrap();
        assert_eq!(
            default
                .registration_candidates()
                .map(|key| key.to_string())
                .collect::<Vec<_>>(),
            ["ctrl+alt+win+b", "ctrl+alt+shift+b"],
        );
        let custom = HotkeySetting::parse(Some("WIN+ctrl+F6"), false).unwrap();
        assert_eq!(
            custom
                .registration_candidates()
                .next()
                .unwrap()
                .virtual_key(),
            0x75
        );
        assert_eq!(custom.registration_candidates().count(), 1);
        assert_eq!(
            HotkeySetting::parse(None, false).unwrap(),
            HotkeySetting::Off
        );
    }

    #[test]
    fn forced_agent_close_cannot_displace_user_apps_and_cannot_interrupt_a_launch() {
        use backstage_core::{registry::AppOwner, settings::BackendMode};

        let owner = AppOwner::Agent("agent".into());
        let actor = DisplayActor::for_session(&owner).unwrap();
        let extras = [ExtraDisplay {
            slot: 2,
            reservation: None,
            closing: false,
        }];
        let apps = [DisplayApp {
            pid: 5,
            owner: &AppOwner::User,
            mode: BackendMode::Display,
            slot: Some(2),
            live: true,
        }];
        let mut policy = DisplayPolicy {
            available: true,
            primary: 1,
            creatable: &[2, 3],
            extras: &extras,
            apps: &apps,
            pending_launches: &[],
            now_epoch: 30,
        };
        assert_eq!(policy.grant(DisplayRequest::New, actor).unwrap().slot, 3);
        assert_eq!(
            policy.move_app(5, DisplayRequest::Slot(1), actor),
            Err(DisplayError::AppNotOwned(5))
        );
        assert_eq!(
            policy.close(2, actor, true),
            Err(DisplayError::OtherOwners(2))
        );
        assert_eq!(
            policy.close(2, DisplayActor::trusted_user(), true),
            Ok(DisplayClose::RehomeThenClose {
                primary: 1,
                pids: vec![5]
            }),
        );
        policy.pending_launches = &[2];
        assert_eq!(
            policy.close(2, DisplayActor::trusted_user(), true),
            Err(DisplayError::LaunchPending(2)),
        );
    }
}
