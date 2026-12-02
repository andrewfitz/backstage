use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId};
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, OpenProcessToken,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PWSTR, w};

use crate::{Result, sessions::qpc};

fn desktop_name(handle: HDESK) -> Result<String> {
    let mut buffer = [0u16; 128];
    let mut needed = 0;
    unsafe {
        GetUserObjectInformationW(
            HANDLE(handle.0),
            UOI_NAME,
            Some(buffer.as_mut_ptr().cast()),
            std::mem::size_of_val(&buffer) as u32,
            Some(&mut needed),
        )?;
    }
    let length = needed as usize / std::mem::size_of::<u16>();
    if !(1..=buffer.len()).contains(&length) || buffer[length - 1] != 0 {
        return Err("invalid desktop name".into());
    }
    Ok(String::from_utf16(&buffer[..length - 1])?)
}

pub fn require_test_desktop() -> Result<()> {
    let mut session = 0;
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session)? };
    if session == 0 || session != unsafe { WTSGetActiveConsoleSessionId() } {
        return Err("run in the active Windows guest console session".into());
    }
    let mut token = HANDLE::default();
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0;
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let result = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        );
        CloseHandle(token)?;
        result?;
    }
    if elevation.TokenIsElevated != 0 {
        return Err("run the probe with the signed-in user's ordinary token".into());
    }
    let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId())? };
    let input = unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)? };
    let name = desktop_name(input);
    unsafe { CloseDesktop(input)? };
    if desktop_name(desktop)? != "Default" || name? != "Default" {
        return Err("run in the signed-in test guest's unlocked Default desktop".into());
    }
    Ok(())
}

fn pid_of(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
}

pub fn fixture_window(pid: u32) -> Result<HWND> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut last = None;
        while let Ok(window) = unsafe {
            FindWindowExW(
                None,
                last,
                w!("BackstageWin32Fixture"),
                w!("Backstage Win32 Fixture"),
            )
        } {
            if pid_of(window) == pid {
                return Ok(window);
            }
            last = Some(window);
        }
        if Instant::now() >= deadline {
            return Err("owned Win32 fixture window did not appear".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub struct ToneInterval {
    pub dispatch_qpc: i64,
    pub completed_qpc: i64,
}

pub struct Tone {
    worker: Option<std::thread::JoinHandle<std::io::Result<ToneInterval>>>,
}

impl Tone {
    pub fn finish(mut self) -> Result<ToneInterval> {
        Ok(self
            .worker
            .take()
            .ok_or("missing tone dispatch worker")?
            .join()
            .map_err(|_| "tone dispatch worker panicked")??)
    }
}

impl Drop for Tone {
    fn drop(&mut self) {
        // Preserve the bounded dispatch record on a phase failure that occurs
        // before its caller reaches finish, while the owned fixture is live.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub fn play(pid: u32, recording: &str, frequency: i64, approved_qpc: i64) -> Result<Tone> {
    let window = fixture_window(pid)?;
    let button = unsafe { FindWindowExW(Some(window), None, w!("Button"), w!("Play Tone"))? };
    let control_id = unsafe { GetDlgCtrlID(button) };
    if control_id <= 0 || pid_of(window) != pid || pid_of(button) != pid {
        return Err("Play Tone control does not belong to the owned fixture".into());
    }
    let window = window.0 as usize;
    let button = button.0 as usize;
    let recording = recording.to_owned();
    let (started, starting) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("e11-fixture-tone".into())
        .spawn(move || {
            let window = HWND(window as *mut _);
            let button = HWND(button as *mut _);
            if pid_of(window) != pid || pid_of(button) != pid {
                return Err(std::io::Error::other(
                    "the owned tone control changed before dispatch",
                ));
            }
            started.send(()).map_err(std::io::Error::other)?;
            let mut fixture_completed = 0;
            let dispatch_qpc = qpc().map_err(std::io::Error::other)?;
            if approved_qpc <= 0 || dispatch_qpc <= approved_qpc {
                return Err(std::io::Error::other(
                    "tone dispatch did not follow verified pre-roll",
                ));
            }
            let result = unsafe {
                SendMessageTimeoutW(
                    window,
                    WM_COMMAND,
                    WPARAM(control_id as usize),
                    LPARAM(button.0 as isize),
                    SMTO_ABORTIFHUNG,
                    1_000,
                    Some(&mut fixture_completed),
                )
            };
            let completed_qpc = qpc().map_err(std::io::Error::other)?;
            crate::emit(serde_json::json!({
                "event": "stimulus_interval", "recording": recording,
                "command_qpc": dispatch_qpc, "completed_qpc": completed_qpc,
                "preroll_approved_qpc": approved_qpc,
                "qpc_frequency": frequency,
                "command_returned": result.0 != 0, "fixture_completed": fixture_completed == 1
            }))
            .map_err(|error| std::io::Error::other(error.to_string()))?;
            if result.0 == 0 || fixture_completed != 1 {
                return Err(std::io::Error::other(
                    "owned synchronous fixture tone was not completed",
                ));
            }
            Ok(ToneInterval {
                dispatch_qpc,
                completed_qpc,
            })
        })?;
    starting.recv_timeout(Duration::from_secs(1))?;
    Ok(Tone {
        worker: Some(worker),
    })
}

fn parent_of(snapshot: HANDLE, target: u32) -> Result<u32> {
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    unsafe { Process32FirstW(snapshot, &mut entry)? };
    loop {
        if entry.th32ProcessID == target {
            return Ok(entry.th32ParentProcessID);
        }
        unsafe { Process32NextW(snapshot, &mut entry)? };
    }
}

fn process_image(pid: u32) -> Result<PathBuf> {
    // QueryFullProcessImageNameW supports the Win32 long-path limit.
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        CloseHandle(process)?;
        result?;
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length as usize])).canonicalize()?)
}

pub fn verify_worker_parent(target: u32, fixture_path: &Path) -> Result<()> {
    require_test_desktop()?;
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)? };
    let parents = (|| -> Result<_> {
        let worker = unsafe { GetCurrentProcessId() };
        Ok((parent_of(snapshot, worker)?, parent_of(snapshot, target)?))
    })();
    unsafe { CloseHandle(snapshot)? };
    let (worker_parent, target_parent) = parents?;
    if worker_parent == 0 || worker_parent != target_parent {
        return Err("mute worker and owned fixture must share the probe controller parent".into());
    }
    if process_image(worker_parent)? != std::env::current_exe()?.canonicalize()?
        || process_image(target)? != fixture_path.canonicalize()?
    {
        return Err(
            "mute worker requires the probe controller and its private fixture copy".into(),
        );
    }
    Ok(())
}
