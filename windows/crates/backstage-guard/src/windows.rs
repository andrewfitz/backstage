use super::{Observation, PauseReason, WindowIdentity, valid_bounds};
use backstage_launch::{Monitor, ProcessIdentity};
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE, HWND, POINT, RECT},
    Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
    Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, IsValidSid,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenElevation, TokenIntegrityLevel, TokenUIAccess,
    },
    System::{
        RemoteDesktop::{
            WTS_CURRENT_SESSION, WTSActive, WTSConnectState, WTSFreeMemory,
            WTSQuerySessionInformationW,
        },
        StationsAndDesktops::{
            CloseDesktop, DESKTOP_READOBJECTS, GetProcessWindowStation, GetThreadDesktop,
            GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
        },
        SystemServices::SECURITY_MANDATORY_HIGH_RID,
        Threading::{
            GetCurrentThreadId, GetProcessId, GetProcessTimes, OpenProcess, OpenProcessToken,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
    UI::WindowsAndMessaging::{
        GA_ROOT, GUITHREADINFO, GetAncestor, GetForegroundWindow, GetGUIThreadInfo,
        GetPhysicalCursorPos, GetWindowThreadProcessId,
    },
};

pub(super) fn observe() -> Result<Observation, PauseReason> {
    if !ordinary_input_desktop() {
        return Err(PauseReason::DesktopUnavailable);
    }
    let foreground = unsafe { GetForegroundWindow() };
    let focus = keyboard_focus(foreground)?;
    let foreground_identity = window_identity(foreground)?;
    let focus_identity = if foreground == focus {
        foreground_identity
    } else {
        window_identity(focus)?
    };

    // Attached input queues may report a focus window outside the foreground
    // window tree. Its position is then outside the frame checked below.
    if focus != foreground && unsafe { GetAncestor(focus, GA_ROOT) } != foreground {
        return Err(PauseReason::ForegroundUnavailable);
    }

    // DWM frame bounds and the physical cursor share the hidden output coordinates.
    let mut rect = RECT::default();
    let status = unsafe {
        DwmGetWindowAttribute(
            foreground,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut rect as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    };
    let bounds = Monitor {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };
    if status < 0 || !valid_bounds(&bounds) {
        return Err(PauseReason::ForegroundUnavailable);
    }
    let mut cursor = POINT::default();
    if unsafe { GetPhysicalCursorPos(&mut cursor) } == 0 || !ordinary_input_desktop() {
        return Err(PauseReason::DesktopUnavailable);
    }
    if unsafe { GetForegroundWindow() } != foreground || keyboard_focus(foreground)? != focus {
        return Err(PauseReason::ForegroundChanged);
    }
    Ok(Observation {
        foreground: foreground_identity,
        focus: focus_identity,
        bounds,
        cursor: (cursor.x, cursor.y),
    })
}

pub(super) fn ordinary_input_desktop() -> bool {
    if !session_active() {
        return false;
    }
    let desktop = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    if desktop.is_null() {
        return false;
    }
    let is_default = object_named(desktop, "Default");
    unsafe { CloseDesktop(desktop) };
    is_default
        && object_named(unsafe { GetProcessWindowStation() }, "WinSta0")
        && object_named(unsafe { GetThreadDesktop(GetCurrentThreadId()) }, "Default")
}

fn session_active() -> bool {
    let mut buffer = null_mut();
    let mut bytes = 0;
    let result = unsafe {
        WTSQuerySessionInformationW(
            null_mut(),
            WTS_CURRENT_SESSION,
            WTSConnectState,
            &mut buffer,
            &mut bytes,
        )
    };
    if result == 0 || buffer.is_null() {
        return false;
    }
    let active = bytes == size_of::<i32>() as u32
        && unsafe { buffer.cast::<i32>().read_unaligned() } == WTSActive;
    unsafe { WTSFreeMemory(buffer.cast()) };
    active
}

fn object_named(object: HANDLE, expected: &str) -> bool {
    if object.is_null() {
        return false;
    }
    let mut name = [0u16; 32];
    let mut bytes = 0;
    let read = unsafe {
        GetUserObjectInformationW(
            object,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            &mut bytes,
        )
    };
    if read == 0 {
        return false;
    }
    // Both accepted names are ASCII. Compare only the returned null-terminated name.
    let len = name
        .iter()
        .position(|&word| word == 0)
        .unwrap_or(name.len());
    String::from_utf16(&name[..len]).is_ok_and(|name| name.eq_ignore_ascii_case(expected))
}

pub(super) fn keyboard_focus(foreground: HWND) -> Result<HWND, PauseReason> {
    if foreground.is_null() {
        return Err(PauseReason::ForegroundUnavailable);
    }
    let thread = unsafe { GetWindowThreadProcessId(foreground, null_mut()) };
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if thread == 0
        || unsafe { GetGUIThreadInfo(thread, &mut gui) } == 0
        || gui.hwndActive != foreground
        || gui.hwndFocus.is_null()
    {
        return Err(PauseReason::ForegroundUnavailable);
    }
    Ok(gui.hwndFocus)
}

pub(super) struct Handle(pub(super) HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn window_identity(hwnd: HWND) -> Result<WindowIdentity, PauseReason> {
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if thread == 0 || pid == 0 {
        return Err(PauseReason::ForegroundUnavailable);
    }
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return Err(PauseReason::ForegroundUnavailable);
    }
    let process = Handle(raw);
    if unsafe { GetProcessId(process.0) } != pid {
        return Err(PauseReason::ForegroundUnavailable);
    }
    if unprivileged_integrity(process.0)? >= SECURITY_MANDATORY_HIGH_RID as u32 {
        return Err(PauseReason::ElevatedForeground);
    }
    let process = process_identity(process.0, pid)?;
    let mut current_pid = 0;
    if unsafe { GetWindowThreadProcessId(hwnd, &mut current_pid) } != thread || current_pid != pid {
        return Err(PauseReason::ForegroundUnavailable);
    }
    Ok(WindowIdentity {
        hwnd: hwnd as usize,
        process,
    })
}

pub(super) fn process_identity(process: HANDLE, pid: u32) -> Result<ProcessIdentity, PauseReason> {
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let read =
        unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) };
    if read == 0 {
        return Err(PauseReason::ForegroundUnavailable);
    }
    Ok(ProcessIdentity {
        pid,
        created_at: (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
    })
}

pub(super) fn unprivileged_integrity(process: HANDLE) -> Result<u32, PauseReason> {
    let mut raw = null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) } == 0 || raw.is_null() {
        return Err(PauseReason::ForegroundUnavailable);
    }
    let token = Handle(raw);
    for class in [TokenElevation, TokenUIAccess] {
        let mut value = 0u32;
        let mut returned = 0;
        let read = unsafe {
            GetTokenInformation(
                token.0,
                class,
                (&mut value as *mut u32).cast(),
                size_of::<u32>() as u32,
                &mut returned,
            )
        };
        if read == 0 || returned != size_of::<u32>() as u32 {
            return Err(PauseReason::ForegroundUnavailable);
        }
        if value != 0 {
            return Err(PauseReason::ElevatedForeground);
        }
    }

    // A native-aligned buffer holds the mandatory label and its embedded SID.
    let mut bytes = 0;
    unsafe { GetTokenInformation(token.0, TokenIntegrityLevel, null_mut(), 0, &mut bytes) };
    if (bytes as usize) < size_of::<TOKEN_MANDATORY_LABEL>() {
        return Err(PauseReason::ForegroundUnavailable);
    }
    let mut buffer = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
    let read = unsafe {
        GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            buffer.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        )
    };
    if read == 0 {
        return Err(PauseReason::ForegroundUnavailable);
    }
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid };
    if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
        return Err(PauseReason::ForegroundUnavailable);
    }
    let count = unsafe { *GetSidSubAuthorityCount(sid) };
    if count == 0 {
        return Err(PauseReason::ForegroundUnavailable);
    }
    let integrity = unsafe { *GetSidSubAuthority(sid, u32::from(count - 1)) };
    Ok(integrity)
}
