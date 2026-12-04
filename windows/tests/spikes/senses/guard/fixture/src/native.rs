use crate::commands::{Command, FocusState, command};
use crate::desktop::{require_active_desktop, require_interactive_user};
use crate::protocol::{Config, Mode, config};
use crate::test_input::{MAX_TEST_CHARACTERS, MAX_TEST_EDGES, test_character};
use backstage_fixture_hook::FixtureHook;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::io::{self, BufRead, Write};
use std::ptr::null_mut;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{FILETIME, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE,
    GetForegroundWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    MONITORINFOF_PRIMARY, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassW, SW_HIDE,
    SW_SHOWNOACTIVATE, SetForegroundWindow, ShowWindow, TranslateMessage, WM_CHAR, WM_CLOSE,
    WM_KEYDOWN, WM_KEYUP, WM_QUIT, WNDCLASSW, WS_EX_NOACTIVATE, WS_OVERLAPPEDWINDOW,
};

#[derive(Default)]
struct Occupancy {
    text: String,
    edges: Vec<(io::Result<i64>, bool)>,
    downs: usize,
    ups: usize,
    failure: Option<&'static str>,
}

thread_local! {
    static OCCUPANCY: RefCell<Occupancy> = RefCell::new(Occupancy::default());
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_CLOSE => {
            unsafe { PostQuitMessage(1) };
            0
        }
        WM_CHAR => {
            OCCUPANCY.with_borrow_mut(|occupancy| {
                if occupancy.failure.is_some() {
                    return;
                }
                match test_character(wparam) {
                    Some(character) if occupancy.text.len() < MAX_TEST_CHARACTERS => {
                        occupancy.text.push(character);
                    }
                    Some(_) => occupancy.failure = Some("fixture text exceeded the test limit"),
                    None => {
                        occupancy.failure =
                            Some("fixture received a character outside the test alphabet")
                    }
                }
            });
            0
        }
        WM_KEYDOWN | WM_KEYUP => {
            let down = message == WM_KEYDOWN;
            OCCUPANCY.with_borrow_mut(|occupancy| {
                if occupancy.failure.is_some() {
                    return;
                }
                if occupancy.downs + occupancy.ups == MAX_TEST_EDGES {
                    occupancy.failure = Some("fixture key edges exceeded the test limit");
                    return;
                }
                if down {
                    occupancy.downs += 1;
                } else {
                    occupancy.ups += 1;
                }
                occupancy.edges.push((qpc(), down));
            });
            0
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

fn qpc() -> io::Result<i64> {
    let mut counter = 0;
    if unsafe { QueryPerformanceCounter(&mut counter) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(counter)
}

struct Evidence<'a> {
    config: &'a Config,
    window: HWND,
    output: (HMONITOR, [i32; 4]),
    birth: u64,
    qpc_frequency: i64,
}

impl<'a> Evidence<'a> {
    fn new(config: &'a Config, window: HWND) -> io::Result<Self> {
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let mut qpc_frequency = 0;
        if unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        } == 0
            || unsafe { QueryPerformanceFrequency(&mut qpc_frequency) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            config,
            window,
            output: verified_output(window)?,
            birth: (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime),
            qpc_frequency,
        })
    }

    fn emit(
        &self,
        out: &mut impl Write,
        event: &str,
        qpc: i64,
        mut fields: Value,
    ) -> io::Result<()> {
        fields["event"] = json!(event);
        fields["role"] = json!("fixture");
        fields["run_nonce"] = json!(self.config.nonce);
        fields["mode"] = json!(self.config.mode.name());
        fields["fixture_pid"] = json!(std::process::id());
        fields["fixture_birth_100ns"] = json!(self.birth);
        fields["fixture_window"] = json!(format!("{:#x}", self.window as usize));
        fields["qpc"] = json!(qpc);
        fields["qpc_frequency"] = json!(self.qpc_frequency);
        writeln!(out, "{fields}")?;
        out.flush()
    }

    fn verify_window(&self) -> io::Result<()> {
        require_active_desktop()?;
        let mut pid = 0;
        if unsafe { GetWindowThreadProcessId(self.window, &mut pid) } == 0
            || pid != std::process::id()
            || verified_output(self.window)? != self.output
            || (unsafe { GetWindowLongW(self.window, GWL_EXSTYLE) } as u32 & WS_EX_NOACTIVATE != 0)
                != self.config.mode.cooperative()
        {
            return Err(io::Error::other(
                "owned fixture window or test output changed",
            ));
        }
        Ok(())
    }

    fn attempt(&self, out: &mut impl Write, attempt_id: u32) -> io::Result<()> {
        self.verify_window()?;
        let start = qpc()?;
        let accepted = unsafe { SetForegroundWindow(self.window) } != 0;
        let fixture_foreground = unsafe { GetForegroundWindow() } == self.window;
        self.emit(
            out,
            "activation_attempt",
            start,
            json!({
                "attempt_id": attempt_id,
                "qpc_end": qpc()?,
                "action": "activate",
                "native_dispatch": true,
                "native_result": accepted,
                "status": if accepted { "accepted" } else { "denied" },
                "fixture_foreground": fixture_foreground,
            }),
        )
    }

    fn yield_foreground(&self, out: &mut impl Write, id: u32) -> io::Result<()> {
        self.verify_window()?;
        let start = qpc()?;
        if unsafe { GetForegroundWindow() } != self.window {
            return Err(io::Error::other("fixture no longer owns foreground"));
        }
        unsafe { ShowWindow(self.window, SW_HIDE) };
        if unsafe { IsWindowVisible(self.window) != 0 || GetForegroundWindow() == self.window } {
            return Err(io::Error::other(
                "fixture did not relinquish its own foreground",
            ));
        }
        self.emit(
            out,
            "fixture-self-yield",
            start,
            json!({"attempt_id":id,"qpc_end":qpc()?}),
        )
    }

    fn rearm(&self, out: &mut impl Write, id: u32) -> io::Result<()> {
        self.verify_window()?;
        let foreground = unsafe { GetForegroundWindow() };
        if foreground.is_null()
            || foreground == self.window
            || unsafe { IsWindowVisible(self.window) } != 0
        {
            return Err(io::Error::other(
                "expected the same hidden challenger and another foreground",
            ));
        }
        unsafe { ShowWindow(self.window, SW_SHOWNOACTIVATE) };
        self.verify_window()?;
        if unsafe { IsWindowVisible(self.window) } == 0
            || unsafe { GetForegroundWindow() } != foreground
        {
            return Err(io::Error::other(
                "rearming the challenger disturbed foreground",
            ));
        }
        self.emit(out, "fixture-rearmed", qpc()?, json!({"attempt_id":id}))
    }

    fn emit_edges(&self, out: &mut impl Write) -> io::Result<()> {
        let edges = OCCUPANCY.with_borrow_mut(|occupancy| {
            if let Some(failure) = occupancy.failure {
                return Err(io::Error::other(failure));
            }
            Ok(std::mem::take(&mut occupancy.edges))
        })?;
        for (time, down) in edges {
            self.emit(out, "key_edge", time?, json!({ "down": down }))?;
        }
        Ok(())
    }

    fn done(&self, out: &mut impl Write, attempt_count: u32) -> io::Result<()> {
        let fields = OCCUPANCY.with_borrow(|occupancy| -> io::Result<_> {
            if let Some(failure) = occupancy.failure {
                return Err(io::Error::other(failure));
            }
            Ok(json!({
                "text": occupancy.text,
                "key_downs": occupancy.downs,
                "key_ups": occupancy.ups,
                "attempt_count": attempt_count,
                "cooperative_placement": self.config.mode.cooperative(),
            }))
        })?;
        self.emit(out, "done", qpc()?, fields)
    }
}

fn verified_output(window: HWND) -> io::Result<(HMONITOR, [i32; 4])> {
    let output = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONULL) };
    let mut rect = RECT::default();
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if output.is_null()
        || unsafe { GetMonitorInfoW(output, &mut info) } == 0
        || info.dwFlags & MONITORINFOF_PRIMARY != 0
        || unsafe { GetWindowRect(window, &mut rect) } == 0
        || rect.left < info.rcMonitor.left
        || rect.top < info.rcMonitor.top
        || rect.right > info.rcMonitor.right
        || rect.bottom > info.rcMonitor.bottom
    {
        return Err(io::Error::other(
            "fixture must be on an existing non-primary test output",
        ));
    }
    let bounds = info.rcMonitor;
    Ok((
        output,
        [bounds.left, bounds.top, bounds.right, bounds.bottom],
    ))
}

fn create_window(config: &Config) -> io::Result<HWND> {
    let class = windows_sys::w!("BackstageE8Challenger");
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let definition = WNDCLASSW {
        hInstance: instance,
        lpfnWndProc: Some(window_proc),
        lpszClassName: class,
        ..Default::default()
    };
    if unsafe { RegisterClassW(&definition) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let window = unsafe {
        CreateWindowExW(
            0,
            class,
            class,
            WS_OVERLAPPEDWINDOW,
            config.x,
            config.y,
            360,
            180,
            null_mut(),
            null_mut(),
            instance,
            std::ptr::null(),
        )
    };
    if window.is_null() {
        return Err(io::Error::last_os_error());
    }
    verified_output(window)?;
    Ok(window)
}

fn stdin_commands() -> Receiver<io::Result<String>> {
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let terminal = line.as_ref().map(|line| line == "done").unwrap_or(true);
            if send.send(line).is_err() || terminal {
                break;
            }
        }
    });
    receive
}

pub fn run() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let config = config(&args)?;
    require_interactive_user()?;
    if unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut hook = match config.mode {
        mode if mode.cooperative() => {
            Some(FixtureHook::from_inherited_channel()?.ok_or_else(|| {
                io::Error::other("guarded mode requires the inherited hook channel")
            })?)
        }
        _ if std::env::var_os(backstage_fixture_hook::CHANNEL_ENV).is_some() => {
            return Err(io::Error::other(
                "control mode cannot inherit the hook channel",
            ));
        }
        _ => None,
    };
    let window = create_window(&config)?;
    if config.mode != Mode::PreShow {
        unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
    }
    let evidence = Evidence::new(&config, window)?;
    evidence.verify_window()?;
    let mut out = io::stdout().lock();
    let commands = stdin_commands();
    if config.mode == Mode::PreShow {
        if unsafe { IsWindowVisible(window) } != 0 {
            return Err(io::Error::other(
                "the owned fixture was visible before the show gate",
            ));
        }
        evidence.emit(
            &mut out,
            "pre-show",
            qpc()?,
            json!({"cooperative_placement":true}),
        )?;
        let command = commands
            .recv_timeout(Duration::from_secs(10))
            .map_err(io::Error::other)??;
        if command != "show" || unsafe { IsWindowVisible(window) } != 0 {
            return Err(io::Error::other(
                "expected an explicit show of the same hidden fixture",
            ));
        }
        evidence.verify_window()?;
        unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
        evidence.verify_window()?;
        if unsafe { IsWindowVisible(window) } == 0 || unsafe { GetForegroundWindow() } == window {
            return Err(io::Error::other(
                "the contained fixture did not show without activating",
            ));
        }
    }
    evidence.emit(
        &mut out,
        "ready",
        qpc()?,
        json!({
            "fixture_foreground": unsafe { GetForegroundWindow() } == window,
            "cooperative_placement": hook.is_some(),
        }),
    )?;
    let mut attempts = 0;
    let mut focus_state = FocusState::Ready;
    loop {
        let mut message = MSG::default();
        for _ in 0..256 {
            if unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } == 0 {
                break;
            }
            if message.message == WM_QUIT {
                return Err(io::Error::other("fixture quit before completion"));
            }
            if message.hwnd == window {
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
        evidence.emit_edges(&mut out)?;
        if let Some(hook) = &mut hook
            && hook.poll_release()?
        {
            return Err(io::Error::other(
                "guarded run lost its hook before completion",
            ));
        }
        match commands.try_recv() {
            Ok(line) => match command(&line?, config.mode, attempts + 1, focus_state)? {
                Command::Attempt(id) => {
                    evidence.attempt(&mut out, id)?;
                    attempts += 1;
                    focus_state = FocusState::Acquired;
                }
                Command::Yield(id) => {
                    evidence.yield_foreground(&mut out, id)?;
                    focus_state = FocusState::Yielded;
                }
                Command::Rearm(id) => {
                    evidence.rearm(&mut out, id)?;
                    focus_state = FocusState::Ready;
                }
                Command::Done => {
                    evidence.verify_window()?;
                    evidence.done(&mut out, attempts)?;
                    unsafe { DestroyWindow(window) };
                    return Ok(());
                }
            },
            Err(TryRecvError::Empty) => thread::sleep(Duration::from_millis(5)),
            Err(TryRecvError::Disconnected) => {
                return Err(io::Error::other("command pipe closed before done"));
            }
        }
    }
}
