use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString, c_void},
    fs, io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::null_mut,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use backstage_backend::{
    Adoption, AppTarget, Audio, BackendError, BackendResult, CommandRequest, LaunchRequest,
    OperationContext,
};
use backstage_core::{
    registry::AppOwner,
    session::ProcessIdentity,
    settings::{AutoSendRule, AutoSendTarget, Settings},
    state::{read_json, write_json},
};
use backstage_launch::{
    AdoptedWindow, AppOwnership, Monitor, ReleaseEffects, Target, Window, WindowRestore,
    process_image, process_is_elevated, resolve,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, HWND, LPARAM},
    Security::{TOKEN_DUPLICATE, TOKEN_QUERY},
    Storage::Packaging::Appx::GetApplicationUserModelId,
    System::{
        Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
    UI::{
        HiDpi::{GetProcessDpiAwareness, PROCESS_DPI_AWARENESS},
        Input::KeyboardAndMouse::IsWindowEnabled,
        WindowsAndMessaging::{EnumWindows, GW_ENABLEDPOPUP, GW_OWNER, GetWindow, IsWindowVisible},
    },
};

use super::{AppTransfer, DisplayApp, DisplayBackend, NativeApp, launch_error};
use crate::{
    error,
    parity::{
        AppFacts, AutoSendDecision, AutoSendFacts, SendDecision, SendFacts, Windows, assess_send,
        decide_auto_send,
    },
};

const AUTO_SEND_POLL: Duration = Duration::from_millis(500);
const VISIBLE_LAUNCH_EXEMPTION: Duration = Duration::from_secs(20);

#[derive(Default)]
pub(super) struct AutoSendState {
    scan_after: Option<Instant>,
    visible_launches: Vec<(Option<AutoSendTarget>, Instant)>,
    released: BTreeSet<ProcessIdentity>,
    pending: Vec<Adoption>,
}

impl AutoSendState {
    pub(super) fn exempt_process(&mut self, id: ProcessIdentity) {
        self.released.insert(id);
    }

    pub(super) fn drain(&mut self) -> Vec<Adoption> {
        std::mem::take(&mut self.pending)
    }

    fn exempt(&mut self, id: ProcessIdentity, app: &AppFacts<'_>) -> bool {
        if self.released.contains(&id) {
            return true;
        }
        if self
            .visible_launches
            .iter()
            .any(|(target, _)| match target {
                Some(AutoSendTarget::Exe(exe)) => {
                    exe.as_os_str().eq_ignore_ascii_case(app.exe.as_os_str())
                }
                Some(AutoSendTarget::Aumid(aumid)) => app.aumid == Some(aumid),
                None => false,
            })
        {
            self.released.insert(id);
            return true;
        }
        self.visible_launches
            .iter()
            .any(|(target, _)| target.is_none())
    }
}

enum SendPolicy<'a> {
    Explicit {
        expected: ProcessIdentity,
        confirmed: bool,
    },
    Automatic(&'a [AutoSendRule]),
}

impl DisplayBackend {
    pub(super) fn send_user(&self, request: &CommandRequest) -> BackendResult<Value> {
        let [hwnd, pid, birth, confirmed] = request.argv.as_slice() else {
            return Err(BackendError::new("send needs an identified window"));
        };
        let hwnd = hwnd.parse::<usize>().map_err(error)?;
        let id = ProcessIdentity {
            pid: pid.parse().map_err(error)?,
            birth: birth.parse().map_err(error)?,
        };
        let confirmed = confirmed.parse().map_err(error)?;
        let app = self
            .adopt_user(
                hwnd,
                SendPolicy::Explicit {
                    expected: id,
                    confirmed,
                },
                &request.context,
            )?
            .ok_or_else(|| BackendError::new("the selected window could not be sent backstage"))?;
        Ok(json!({"ok": true, "pid": id.pid, "app": app, "audio": "muted-after-start"}))
    }

    fn adopt_user(
        &self,
        hwnd: usize,
        policy: SendPolicy<'_>,
        context: &OperationContext,
    ) -> BackendResult<Option<AppTarget>> {
        let automatic = matches!(policy, SendPolicy::Automatic(_));
        let prepared = AdoptedWindow::prepare(hwnd).map_err(launch_error)?;
        let id = ProcessIdentity {
            pid: prepared.identity().pid,
            birth: prepared.identity().created_at,
        };
        if matches!(policy, SendPolicy::Explicit { expected, .. } if expected != id) {
            return Err(BackendError::new("the selected window has changed"));
        }
        let (mut managed, epoch, jobs) = {
            let state = self.state()?;
            if !state.pending_launches.is_empty() || !state.busy_apps.is_empty() {
                if automatic {
                    return Ok(None);
                }
                return Err(BackendError::new("another app placement is in progress"));
            }
            let jobs = state
                .apps
                .values()
                .filter_map(|app| match &app.native {
                    NativeApp::Job(process) => Some(process.ownership()),
                    NativeApp::User(_) => None,
                })
                .collect::<Vec<_>>();
            (state.apps.contains_key(&id), state.topology_epoch, jobs)
        };
        for job in jobs {
            if managed {
                break;
            }
            managed = job
                .owns_process(prepared.identity())
                .map_err(launch_error)?;
        }
        if automatic && managed {
            return Ok(None);
        }
        let executable = process_image(id.pid).map_err(launch_error)?;
        let aumid = process_aumid(id.pid);
        let windows_directory = super::super::platform::windows_directory()
            .map_err(error)?
            .canonicalize()
            .map_err(error)?;
        let window = prepared.window().map_err(launch_error)?;
        let user_monitor = self.host.physical_monitor_of(&window)?;
        let host_ready =
            self.host.window_placement_ready().is_ok() && self.host.health()?.allows_pixels();
        let audio_available = self.host.audio_available();
        let elevated = process_is_elevated(id.pid).map_err(launch_error)?;
        let windows = if automatic && has_open_dialog(hwnd) {
            Windows::OwnedDialog
        } else if user_monitor.is_some_and(|monitor| covers(window.bounds, monitor)) {
            Windows::ExclusiveFullScreen
        } else {
            Windows::Open
        };
        let mut state = self.state()?;
        if state.topology_epoch != epoch
            || !state.pending_launches.is_empty()
            || !state.busy_apps.is_empty()
        {
            if automatic {
                return Ok(None);
            }
            return Err(BackendError::new("app placement changed before send"));
        }
        let facts = SendFacts {
            app: AppFacts {
                exe: &executable,
                aumid: aumid.as_deref(),
                windows_directory: &windows_directory,
                shell_host: false,
                backstage_process: id.pid == std::process::id(),
                elevated,
                responsible_for_backstage: false,
            },
            display_available: state.pixels_available() && host_ready,
            audio_available,
            live: true,
            managed,
            on_other_backstage_display: user_monitor.is_none(),
            windows,
        };
        let decision = match policy {
            SendPolicy::Explicit { confirmed, .. } => assess_send(&facts, confirmed),
            SendPolicy::Automatic(rules) => {
                let exempt = state.auto_send.exempt(id, &facts.app);
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let facts = AutoSendFacts {
                    send: facts,
                    show_exempt: exempt,
                    agent_launch_pending: false,
                    send_busy: false,
                    queued_at: None,
                    monotonic_now: self.started.elapsed().as_secs(),
                };
                if decide_auto_send(&facts, rules, now) != AutoSendDecision::SendAsIs {
                    return Ok(None);
                }
                SendDecision::Send
            }
        };
        match decision {
            SendDecision::Send => {}
            SendDecision::Confirm(_) => {
                let mut error = BackendError::new(
                    "this app is a terminal, agent, or remote control host. Sending it backstage will hide it from you",
                );
                error
                    .details
                    .insert("confirmationRequired".into(), json!(true));
                error.details.insert("pid".into(), json!(id.pid));
                error.details.insert("birth".into(), json!(id.birth));
                return Err(error);
            }
            SendDecision::Refuse(reason) => {
                return Err(BackendError::new(format!(
                    "this window cannot be sent backstage ({reason:?})"
                )));
            }
        }
        let owner = AppOwner::User;
        state.busy_apps.insert(id);
        let _adopting = AppTransfer {
            backend: self,
            id,
            app: None,
        };
        drop(state);
        let (pending, monitor) = self.reserve(None, context, &owner)?;
        let slot = pending.slot;
        let version = self.placement_version(slot)?;
        let mut audio = self.attach_audio(id, prepared.ownership())?;
        if automatic && has_open_dialog(hwnd) {
            audio.release().map_err(launch_error)?;
            return Ok(None);
        }
        if let Err(failure) = self.verify_placement(slot, monitor, version) {
            audio.release().map_err(launch_error)?;
            return Err(failure);
        }
        let native = match UserWindow::send(&self.home, prepared, monitor) {
            Ok(window) => window,
            Err(failure) => {
                audio.release().map_err(launch_error)?;
                return Err(failure);
            }
        };
        let name = executable
            .file_stem()
            .unwrap_or(executable.as_os_str())
            .to_string_lossy()
            .into_owned();
        let app = AppTarget {
            pid: id.pid,
            birth: id.birth,
            name,
            app_id: aumid,
            executable,
            display: Some(slot),
            user_owned: true,
        };
        self.state()?.apps.insert(
            id,
            DisplayApp {
                owner,
                slot,
                registered: Instant::now(),
                native: NativeApp::User(native),
                audio: Some(audio),
            },
        );
        Ok(Some(app))
    }

    pub(super) fn auto_send(&self) -> BackendResult<()> {
        if !self.host.audio_available() {
            return Ok(());
        }
        let now = Instant::now();
        {
            let mut state = self.state()?;
            if !state.pixels_available()
                || state.auto_send.scan_after.is_some_and(|after| now < after)
            {
                return Ok(());
            }
            state.auto_send.scan_after = Some(now + AUTO_SEND_POLL);
            state
                .auto_send
                .visible_launches
                .retain(|(_, expiry)| *expiry > now);
        }
        let settings = Settings::load(&self.home.join("settings.json")).map_err(error)?;
        if settings.auto_send.is_empty() {
            return Ok(());
        }
        let context = OperationContext {
            session: "user".into(),
            ..Default::default()
        };
        for hwnd in user_windows()? {
            if let Ok(Some(app)) =
                self.adopt_user(hwnd, SendPolicy::Automatic(&settings.auto_send), &context)
            {
                self.state()?.auto_send.pending.push(Adoption {
                    app,
                    audio: Audio::MutedAfterStart,
                });
            }
        }
        Ok(())
    }

    pub(super) fn exempt_target(&self, target: &str, cwd: &Path) -> BackendResult<()> {
        let path = std::env::var_os("PATH");
        let app = resolve(OsStr::new(target), cwd, path.as_deref())
            .ok()
            .and_then(|target| match target {
                Target::Executable(exe) => Some(AutoSendTarget::Exe(exe)),
                Target::Packaged(aumid) => {
                    Some(AutoSendTarget::Aumid(aumid.to_string_lossy().into_owned()))
                }
                Target::Association(_) => None,
            });
        self.state()?
            .auto_send
            .visible_launches
            .push((app, Instant::now() + VISIBLE_LAUNCH_EXEMPTION));
        Ok(())
    }
}

fn has_open_dialog(hwnd: usize) -> bool {
    let hwnd = hwnd as HWND;
    if unsafe { IsWindowEnabled(hwnd) } == 0 {
        return true;
    }
    let popup = unsafe { GetWindow(hwnd, GW_ENABLEDPOPUP) };
    popup.is_null() || (popup != hwnd && unsafe { IsWindowVisible(popup) } != 0)
}

unsafe extern "system" fn visit_user_window(hwnd: HWND, state: LPARAM) -> i32 {
    if unsafe { IsWindowVisible(hwnd) } != 0 && unsafe { GetWindow(hwnd, GW_OWNER) }.is_null() {
        let windows = unsafe { &mut *(state as *mut Vec<usize>) };
        windows.push(hwnd as usize);
    }
    1
}

fn user_windows() -> BackendResult<Vec<usize>> {
    let mut windows = Vec::<usize>::new();
    if unsafe {
        EnumWindows(
            Some(visit_user_window),
            &mut windows as *mut Vec<usize> as LPARAM,
        )
    } == 0
    {
        return Err(error(io::Error::last_os_error()));
    }
    Ok(windows)
}

fn process_aumid(pid: u32) -> Option<String> {
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
    if process.0.is_null() {
        return None;
    }
    let mut name = [0u16; 256];
    let mut length = name.len() as u32;
    let status = unsafe { GetApplicationUserModelId(process.0, &mut length, name.as_mut_ptr()) };
    if status != ERROR_SUCCESS || length <= 1 || length > name.len() as u32 {
        return None;
    }
    String::from_utf16(&name[..length as usize - 1]).ok()
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct Environment(*mut c_void);

impl Drop for Environment {
    fn drop(&mut self) {
        unsafe { DestroyEnvironmentBlock(self.0) };
    }
}

pub(super) fn launch_environment(
    request: &LaunchRequest,
) -> BackendResult<BTreeMap<OsString, OsString>> {
    let mut token = Handle(null_mut());
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_DUPLICATE,
            &mut token.0,
        )
    } == 0
    {
        return Err(error(io::Error::last_os_error()));
    }
    let mut raw = null_mut();
    if unsafe { CreateEnvironmentBlock(&mut raw, token.0, 0) } == 0 {
        return Err(error(io::Error::last_os_error()));
    }
    let environment = Environment(raw);
    let mut values = BTreeMap::new();
    let mut entry = environment.0.cast::<u16>();
    // CreateEnvironmentBlock returns double-null-terminated UTF-16.
    while unsafe { *entry != 0 } {
        let length = (0..)
            .find(|&index| unsafe { *entry.add(index) == 0 })
            .expect("environment entry ends in NUL");
        let units = unsafe { std::slice::from_raw_parts(entry, length) };
        if let Some(eq) = units
            .iter()
            .position(|&unit| unit == u16::from(b'='))
            .filter(|&eq| eq > 0)
        {
            values.insert(
                OsString::from_wide(&units[..eq]),
                OsString::from_wide(&units[eq + 1..]),
            );
        }
        entry = unsafe { entry.add(length + 1) };
    }
    for (key, value) in request
        .environment
        .iter()
        .chain(&request.explicit_environment)
    {
        let key = OsStr::new(key);
        if let Some(previous) = values
            .keys()
            .find(|entry| entry.eq_ignore_ascii_case(key))
            .cloned()
        {
            values.remove(&previous);
        }
        values.insert(key.to_owned(), OsString::from(value));
    }
    Ok(values)
}

pub(super) fn dpi_awareness(pid: u32) -> &'static str {
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
    let mut awareness: PROCESS_DPI_AWARENESS = 0;
    if process.0.is_null() || unsafe { GetProcessDpiAwareness(process.0, &mut awareness) } < 0 {
        "unknown"
    } else {
        match awareness {
            0 => "unaware",
            1 => "system",
            2 => "per-monitor",
            _ => "unknown",
        }
    }
}

#[derive(Deserialize, Serialize)]
struct UserWindowJournal {
    before: WindowRestore,
    written: WindowRestore,
    #[serde(default)]
    hidden: bool,
}

impl UserWindowJournal {
    fn record_hidden(&mut self, path: &Path, hidden: bool) -> io::Result<()> {
        let updated = Self { hidden, ..*self };
        write_json(path, &updated)?;
        *self = updated;
        Ok(())
    }

    fn restore_suspended_visibility(
        &mut self,
        path: &Path,
        show: impl FnOnce() -> BackendResult<()>,
    ) -> BackendResult<()> {
        if self.hidden {
            show()?;
            self.record_hidden(path, false).map_err(error)?;
        }
        Ok(())
    }

    fn restore_owned(&self, path: &Path) -> BackendResult<()> {
        self.before
            .restore_if_owned(self.written)
            .map_err(launch_error)?;
        if self.hidden {
            self.before.show_if_hidden().map_err(launch_error)?;
        }
        remove_file(path)
    }
}

pub(super) struct UserWindow {
    window: AdoptedWindow,
    journal: PathBuf,
    current: UserWindowJournal,
}

impl UserWindow {
    fn send(home: &Path, window: AdoptedWindow, monitor: Monitor) -> BackendResult<Self> {
        let before = window.journal_record();
        let written = window.planned_send(monitor, false);
        let current = UserWindowJournal {
            before,
            written,
            hidden: false,
        };
        let journal = window_journal_dir(home).join(format!(
            "{}-{}-{}.json",
            before.process.pid, before.process.created_at, before.hwnd,
        ));
        write_json(&journal, &current).map_err(error)?;
        if let Err(failure) = window.send(monitor, false) {
            before.restore_if_owned(written).map_err(launch_error)?;
            remove_file(&journal)?;
            return Err(launch_error(failure));
        }
        Ok(Self {
            window,
            journal,
            current,
        })
    }

    #[cfg(test)]
    pub(super) fn for_scope_test(window: AdoptedWindow) -> Self {
        let before = window.journal_record();
        Self {
            window,
            journal: PathBuf::new(),
            current: UserWindowJournal {
                before,
                written: before,
                hidden: false,
            },
        }
    }

    pub(super) fn window(&self) -> BackendResult<Window> {
        self.window.window().map_err(launch_error)
    }

    pub(super) fn ownership(&self) -> AppOwnership {
        self.window.ownership()
    }

    pub(super) fn is_live(&self) -> BackendResult<bool> {
        self.window.is_live().map_err(launch_error)
    }

    pub(super) fn quit(&self) -> BackendResult<()> {
        self.window.quit().map_err(launch_error)
    }

    pub(super) fn resize(
        &mut self,
        width: i32,
        height: i32,
        monitor: Monitor,
    ) -> BackendResult<()> {
        self.window
            .resize(width, height, monitor)
            .map_err(launch_error)?;
        self.refresh()
    }

    pub(super) fn move_to(&mut self, monitor: Monitor) -> BackendResult<()> {
        self.window.move_to(monitor).map_err(launch_error)?;
        self.refresh()
    }

    fn refresh(&mut self) -> BackendResult<()> {
        // Move and resize write geometry only. A later user style edit remains theirs.
        self.current.written.bounds = self.window.current_record().map_err(launch_error)?.bounds;
        write_json(&self.journal, &self.current).map_err(error)
    }

    pub(super) fn hide_for_suspend(&mut self) -> BackendResult<()> {
        if !self.current.hidden {
            if !self.window.window().map_err(launch_error)?.visible {
                return Ok(());
            }
            self.current
                .record_hidden(&self.journal, true)
                .map_err(error)?;
        }
        self.window.set_visible(false).map_err(launch_error)
    }

    pub(super) fn restore_suspended_visibility(&mut self) -> BackendResult<()> {
        self.current
            .restore_suspended_visibility(&self.journal, || {
                self.window.set_visible(true).map_err(launch_error)
            })
    }

    pub(super) fn show(&mut self) -> BackendResult<()> {
        self.window.restore().map_err(launch_error)?;
        self.window.set_visible(true).map_err(launch_error)?;
        if self.current.hidden {
            self.current
                .record_hidden(&self.journal, false)
                .map_err(error)?;
        }
        self.clear_journal()
    }

    pub(super) fn restore_owned(&mut self) -> BackendResult<()> {
        self.current.restore_owned(&self.journal)
    }

    pub(super) fn clear_journal(&mut self) -> BackendResult<()> {
        remove_file(&self.journal)
    }
}

fn remove_file(path: &Path) -> BackendResult<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(failure) => Err(error(failure)),
    }
}

fn window_journal_dir(home: &Path) -> PathBuf {
    home.join("journal").join("windows")
}

pub(super) fn restore_journals(home: &Path) -> BackendResult<()> {
    let directory = window_journal_dir(home);
    let read = match fs::read_dir(directory) {
        Ok(read) => read,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(failure) => return Err(error(failure)),
    };
    for entry in read {
        let entry = entry.map_err(error)?;
        if !entry.file_type().map_err(error)?.is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension() != Some(OsStr::new("json")) {
            continue;
        }
        if let Some(entry) = read_json::<UserWindowJournal>(&path).map_err(error)? {
            entry.restore_owned(&path)?;
        }
    }
    Ok(())
}

fn covers(window: Monitor, output: Monitor) -> bool {
    window.left <= output.left
        && window.right >= output.right
        && window.top <= output.top
        && window.bottom >= output.bottom
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a private signed-in Windows desktop"]
    fn automatic_restore_preserves_later_user_geometry_and_visibility() {
        use std::ptr::null_mut;
        use windows_sys::{
            Win32::{
                Foundation::HWND,
                UI::WindowsAndMessaging::{
                    CreateWindowExW, DestroyWindow, SW_HIDE, SWP_NOACTIVATE, SWP_NOZORDER,
                    SetWindowPos, ShowWindow, WS_CAPTION, WS_EX_NOACTIVATE, WS_POPUP, WS_VISIBLE,
                },
            },
            core::w,
        };

        struct FixtureWindow(HWND);
        impl Drop for FixtureWindow {
            fn drop(&mut self) {
                unsafe { DestroyWindow(self.0) };
            }
        }

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("Backstage automatic restore test"),
                WS_CAPTION | WS_POPUP | WS_VISIBLE,
                16,
                16,
                240,
                100,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        assert!(!hwnd.is_null());
        let _window = FixtureWindow(hwnd);
        let window = AdoptedWindow::prepare(hwnd as usize).unwrap();
        let before = window.journal_record();

        let place = |x, y, width, height| {
            assert_ne!(
                unsafe {
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        x,
                        y,
                        width,
                        height,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    )
                },
                0
            );
        };
        place(80, 80, 240, 100);
        let written = window.current_record().unwrap();
        assert_ne!(written.bounds, before.bounds);
        let home = tempfile::tempdir().unwrap();
        let journal = window_journal_dir(home.path()).join("restore.json");
        let current = UserWindowJournal {
            before,
            written,
            hidden: false,
        };
        write_json(&journal, &current).unwrap();
        let mut attachment = UserWindow {
            window,
            journal,
            current,
        };

        place(120, 140, 330, 160);
        unsafe { ShowWindow(hwnd, SW_HIDE) };
        let user_bounds = attachment.window().unwrap().bounds;
        attachment.hide_for_suspend().unwrap();
        attachment.restore_suspended_visibility().unwrap();
        assert!(!attachment.current.hidden);
        assert!(!attachment.window().unwrap().visible);

        let mut app = super::super::DisplayApp {
            owner: AppOwner::User,
            slot: 1,
            registered: Instant::now(),
            native: super::super::NativeApp::User(attachment),
            audio: None,
        };
        app.restore_for_shutdown().unwrap();
        let actual = app.native.windows().unwrap().pop().unwrap();
        assert_eq!(actual.bounds, user_bounds);
        assert!(!actual.visible);
        assert!(
            !window_journal_dir(home.path())
                .join("restore.json")
                .exists()
        );
    }

    #[test]
    fn suspension_visibility_ownership_is_durable_and_retryable() {
        let directory = tempfile::tempdir().unwrap();
        let blocked_parent = directory.path().join("file");
        fs::write(&blocked_parent, b"not a directory").unwrap();
        let original = WindowRestore {
            hwnd: 10,
            process: backstage_launch::ProcessIdentity {
                pid: 42,
                created_at: 100,
            },
            thread: 20,
            bounds: Monitor {
                left: 0,
                top: 0,
                right: 50,
                bottom: 50,
            },
            ex_style: 0,
        };
        let mut record = UserWindowJournal {
            before: original,
            written: original,
            hidden: false,
        };
        assert!(
            record
                .record_hidden(&blocked_parent.join("window.json"), true)
                .is_err()
        );
        assert!(!record.hidden);
        let available = directory.path().join("window.json");
        record
            .restore_suspended_visibility(&available, || {
                panic!("resume must not reveal a window Backstage did not hide");
            })
            .unwrap();
        assert!(!available.exists());
        record.record_hidden(&available, true).unwrap();
        assert!(record.hidden);
        assert!(
            read_json::<UserWindowJournal>(&available)
                .unwrap()
                .unwrap()
                .hidden
        );
        assert!(
            record
                .restore_suspended_visibility(&available, || {
                    Err(BackendError::new("the window did not confirm the reveal"))
                })
                .is_err()
        );
        assert!(record.hidden);
        assert!(
            read_json::<UserWindowJournal>(&available)
                .unwrap()
                .unwrap()
                .hidden
        );
        let mut shows = 0;
        for _ in 0..2 {
            record
                .restore_suspended_visibility(&available, || {
                    shows += 1;
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(shows, 1);
        assert!(
            !read_json::<UserWindowJournal>(&available)
                .unwrap()
                .unwrap()
                .hidden
        );
    }
}
