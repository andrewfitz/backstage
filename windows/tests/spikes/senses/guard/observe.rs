// Read-only foreground and cursor sampler for the controlled E3 desktop.
use std::ffi::c_void;
use std::io::{self, BufRead, Write};
use std::mem::size_of;
use std::ptr::{NonNull, null_mut};

type Handle = *mut c_void;
type Window = *mut c_void;
type Monitor = *mut c_void;

mod cursor_repeat_observer;
mod cursor_repeat_protocol;

#[repr(C)]
#[derive(Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Default, PartialEq, Eq)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Rect {
    fn contains(&self, point: &Point) -> bool {
        (self.left..self.right).contains(&point.x) && (self.top..self.bottom).contains(&point.y)
    }
}

#[repr(C)]
struct MonitorInfo {
    size: u32,
    bounds: Rect,
    work_area: Rect,
    flags: u32,
}

#[repr(C)]
struct IntegrityLabel {
    sid: *mut c_void,
    attributes: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SetProcessDpiAwarenessContext(context: isize) -> i32;
    fn GetForegroundWindow() -> Window;
    fn GetWindowThreadProcessId(window: Window, pid: *mut u32) -> u32;
    fn FindWindowExW(parent: Window, after: Window, class: *const u16, title: *const u16)
    -> Window;
    fn MonitorFromWindow(window: Window, flags: u32) -> Monitor;
    fn GetMonitorInfoW(monitor: Monitor, info: *mut MonitorInfo) -> i32;
    fn GetCursorPos(point: *mut Point) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> Handle;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn CloseHandle(handle: Handle) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn GetTokenInformation(
        token: Handle,
        class: u32,
        info: *mut c_void,
        size: u32,
        needed: *mut u32,
    ) -> i32;
    fn GetSidSubAuthorityCount(sid: *mut c_void) -> *mut u8;
    fn GetSidSubAuthority(sid: *mut c_void, index: u32) -> *mut u32;
}

struct OwnedHandle(NonNull<c_void>);

impl OwnedHandle {
    fn checked(handle: Handle) -> io::Result<Self> {
        NonNull::new(handle)
            .map(Self)
            .ok_or_else(io::Error::last_os_error)
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0.as_ptr()) };
    }
}

fn bail(reason: &str) -> io::Error {
    io::Error::other(reason)
}

fn integrity(process: Handle) -> io::Result<u32> {
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_INTEGRITY_LEVEL: u32 = 25;

    let mut handle = null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut handle) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = OwnedHandle::checked(handle)?;
    let mut needed = 0;
    unsafe {
        GetTokenInformation(
            token.0.as_ptr(),
            TOKEN_INTEGRITY_LEVEL,
            null_mut(),
            0,
            &mut needed,
        );
    }
    if needed < size_of::<IntegrityLabel>() as u32 {
        return Err(bail("could not size the integrity label"));
    }
    // A pointer-aligned buffer holds both TOKEN_MANDATORY_LABEL and its SID.
    let mut words = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.0.as_ptr(),
            TOKEN_INTEGRITY_LEVEL,
            words.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let label = unsafe { &*words.as_ptr().cast::<IntegrityLabel>() };
    let count = unsafe { *GetSidSubAuthorityCount(label.sid) };
    if count == 0 {
        return Err(bail("integrity SID has no authority identifier"));
    }
    Ok(unsafe { *GetSidSubAuthority(label.sid, u32::from(count - 1)) })
}

fn window_pid(window: Window) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    pid
}

fn fixture_window(pid: u32, class: &str) -> io::Result<Window> {
    let class: Vec<u16> = class.encode_utf16().chain([0]).collect();
    let mut window = null_mut();
    loop {
        window = unsafe { FindWindowExW(null_mut(), window, class.as_ptr(), std::ptr::null()) };
        if window.is_null() {
            return Err(bail("no window matches the supplied fixture PID and class"));
        }
        if window_pid(window) == pid {
            return Ok(window);
        }
    }
}

fn monitor_info(window: Window) -> io::Result<(Monitor, MonitorInfo)> {
    const MONITOR_DEFAULTTONULL: u32 = 0;
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONULL) };
    let mut info = MonitorInfo {
        size: size_of::<MonitorInfo>() as u32,
        bounds: Rect::default(),
        work_area: Rect::default(),
        flags: 0,
    };
    if monitor.is_null() || unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return Err(bail("fixture must be on an attached output"));
    }
    Ok((monitor, info))
}

fn pid_arg(value: &str) -> io::Result<u32> {
    value
        .parse::<u32>()
        .ok()
        .filter(|&pid| pid != 0)
        .ok_or_else(|| bail("invalid fixture PID"))
}

fn run() -> io::Result<()> {
    const PER_MONITOR_AWARE_V2: isize = -4;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const MEDIUM_INTEGRITY: u32 = 0x2000;
    const HIGH_INTEGRITY: u32 = 0x3000;
    const MONITORINFOF_PRIMARY: u32 = 1;

    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, repeat @ ..] = args.as_slice()
        && flag == "--e3-cursor-repeat"
    {
        return cursor_repeat_observer::run(repeat);
    }
    let (front_pid, challenger_pid, challenger_class) = match args.as_slice() {
        [front, challenger] => (front, challenger, "BackstageWin32Fixture"),
        [flag, front, challenger] if flag == "--e8-challenger" => {
            (front, challenger, "BackstageE8Challenger")
        }
        _ => {
            return Err(bail(
                "usage: guard-observe [--e8-challenger] KEY_SINK_PID FIXTURE_PID",
            ));
        }
    };
    let front_pid = pid_arg(front_pid)?;
    let challenger_pid = pid_arg(challenger_pid)?;
    if front_pid == challenger_pid {
        return Err(bail("the test windows must belong to separate processes"));
    }
    if unsafe { SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let probe_integrity = integrity(unsafe { GetCurrentProcess() })?;
    if probe_integrity != MEDIUM_INTEGRITY {
        return Err(bail(
            "start the observer at medium integrity in the interactive guest",
        ));
    }
    let front = fixture_window(front_pid, "BackstageTestKeySink")?;
    let challenger = fixture_window(challenger_pid, challenger_class)?;
    if unsafe { GetForegroundWindow() } != front {
        return Err(bail(
            "focus the dedicated test key sink before starting the observer",
        ));
    }
    let front_process = OwnedHandle::checked(unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, front_pid)
    })?;
    let front_integrity = integrity(front_process.0.as_ptr())?;
    if !matches!(front_integrity, MEDIUM_INTEGRITY | HIGH_INTEGRITY) {
        return Err(bail(
            "the foreground test sink must use a medium or high integrity token",
        ));
    }
    let (front_monitor, _) = monitor_info(front)?;
    let (hidden_monitor, initial_info) = monitor_info(challenger)?;
    if hidden_monitor == front_monitor || initial_info.flags & MONITORINFOF_PRIMARY != 0 {
        return Err(bail(
            "the challenger must be on the separate, non-primary test output",
        ));
    }

    let mut out = io::stdout().lock();
    writeln!(
        out,
        "{{\"event\":\"ready\",\"front_integrity\":{front_integrity},\"probe_integrity\":{probe_integrity}}}"
    )?;
    out.flush()?;
    let mut crossings = 0;
    let mut focus_trials = 0;
    for line in io::stdin().lock().lines() {
        if window_pid(front) != front_pid || window_pid(challenger) != challenger_pid {
            return Err(bail("the supplied fixture windows changed during the test"));
        }
        let (current_hidden, current_info) = monitor_info(challenger)?;
        let (current_front, _) = monitor_info(front)?;
        if current_hidden != hidden_monitor
            || current_info.bounds != initial_info.bounds
            || current_info.flags != initial_info.flags
            || current_front != front_monitor
        {
            return Err(bail("the test output changed during the run"));
        }
        match line?.trim() {
            "crossing" if crossings < 10_000 => {
                let mut cursor = Point::default();
                if unsafe { GetCursorPos(&mut cursor) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                crossings += 1;
                let hidden = initial_info.bounds.contains(&cursor);
                writeln!(
                    out,
                    "{{\"event\":\"crossing\",\"trial\":{crossings},\"inside_hidden\":{hidden}}}"
                )?;
            }
            "focus" if focus_trials < 10_000 => {
                let foreground = unsafe { GetForegroundWindow() };
                focus_trials += 1;
                let challenger_foreground = window_pid(foreground) == challenger_pid;
                let front_restored = foreground == front;
                writeln!(
                    out,
                    "{{\"event\":\"focus\",\"trial\":{focus_trials},\"challenger_foreground\":{challenger_foreground},\"front_restored\":{front_restored}}}"
                )?;
            }
            "done" => {
                writeln!(out, "{{\"event\":\"done\"}}")?;
                return out.flush();
            }
            _ => {
                return Err(bail(
                    "expected crossing, focus, or done within the trial limit",
                ));
            }
        }
        out.flush()?;
    }
    Err(bail(
        "observer input closed before the explicit done command",
    ))
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("guard observer: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
