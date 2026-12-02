use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString, c_void},
    fs, io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::null_mut,
};

use backstage_backend::{AppTarget, BackendError, BackendResult, CommandRequest, LaunchRequest};
use backstage_core::{
    registry::AppOwner,
    session::ProcessIdentity,
    state::{read_json, write_json},
};
use backstage_launch::{
    AdoptedWindow, Monitor, Window, WindowRestore, process_image, process_is_elevated,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Security::{TOKEN_DUPLICATE, TOKEN_QUERY},
    System::{
        Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
    UI::HiDpi::{GetProcessDpiAwareness, PROCESS_DPI_AWARENESS},
};

use super::{DisplayApp, DisplayBackend, NativeApp, launch_error};
use crate::{
    error,
    parity::{AppFacts, SendDecision, SendFacts, Windows, assess_send},
};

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
        let app = self.adopt_user(hwnd, id, confirmed, request)?;
        Ok(json!({"ok": true, "pid": id.pid, "app": app, "audio": "muted-after-start"}))
    }

    fn adopt_user(
        &self,
        hwnd: usize,
        id: ProcessIdentity,
        confirmed: bool,
        request: &CommandRequest,
    ) -> BackendResult<AppTarget> {
        let mut state = self.state()?;
        let prepared = AdoptedWindow::prepare(hwnd).map_err(launch_error)?;
        if prepared.identity().pid != id.pid || prepared.identity().created_at != id.birth {
            return Err(BackendError::new("the selected window has changed"));
        }
        let executable = process_image(id.pid).map_err(launch_error)?;
        let windows_directory = super::super::platform::windows_directory()
            .map_err(error)?
            .canonicalize()
            .map_err(error)?;
        let window = prepared.window().map_err(launch_error)?;
        let user_monitor = self.host.user_monitor()?;
        let facts = SendFacts {
            app: AppFacts {
                exe: &executable,
                aumid: None,
                windows_directory: &windows_directory,
                shell_host: false,
                backstage_process: id.pid == std::process::id(),
                elevated: process_is_elevated(id.pid).map_err(launch_error)?,
                responsible_for_backstage: false,
            },
            display_available: state.suspension.pixels_available()
                && self.host.health()?.allows_pixels(),
            audio_available: self.host.audio_available(),
            live: true,
            managed: state.apps.keys().any(|app| app.pid == id.pid),
            on_other_backstage_display: !overlaps(window.bounds, user_monitor),
            windows: if covers(window.bounds, user_monitor) {
                Windows::ExclusiveFullScreen
            } else {
                Windows::Open
            },
        };
        match assess_send(&facts, confirmed) {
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
        let (slot, monitor) = self.reserve(&mut state, None, &request.context, &owner)?;
        let mut audio = self.host.mute(id, &[id.pid])?;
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
            app_id: None,
            executable,
            display: Some(slot),
            user_owned: true,
        };
        state.apps.insert(
            id,
            DisplayApp {
                owner,
                slot,
                native: NativeApp::User(native),
                audio: Some(audio),
            },
        );
        Ok(app)
    }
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
        let current = UserWindowJournal { before, written };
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

    pub(super) fn window(&self) -> BackendResult<Window> {
        self.window.window().map_err(launch_error)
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
        self.current.written = self.window.current_record().map_err(launch_error)?;
        write_json(&self.journal, &self.current).map_err(error)
    }

    pub(super) fn set_visible(&self, visible: bool) -> BackendResult<()> {
        self.window.set_visible(visible).map_err(launch_error)
    }

    pub(super) fn show(&mut self) -> BackendResult<()> {
        self.window.restore().map_err(launch_error)?;
        self.set_visible(true)?;
        self.clear_journal()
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
            entry
                .before
                .restore_if_owned(entry.written)
                .map_err(launch_error)?;
            remove_file(&path)?;
        }
    }
    Ok(())
}

fn overlaps(left: Monitor, right: Monitor) -> bool {
    left.left < right.right
        && left.right > right.left
        && left.top < right.bottom
        && left.bottom > right.top
}

fn covers(window: Monitor, output: Monitor) -> bool {
    window.left <= output.left
        && window.right >= output.right
        && window.top <= output.top
        && window.bottom >= output.bottom
}
