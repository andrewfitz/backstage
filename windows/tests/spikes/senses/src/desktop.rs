use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::QueryPerformanceCounter;
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId};
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, w};

pub const FIXTURES: &[(&str, &str)] = &[
    ("win32", "Backstage Win32 Fixture"),
    ("wpf", "Backstage WPF Fixture"),
    ("winui", "Backstage WinUI 3 Fixture"),
    ("electron", "Backstage Electron Fixture"),
    ("qt-widgets", "Backstage Qt Widgets"),
    ("qt-quick", "Backstage Qt Quick"),
    ("flutter", "Backstage Flutter"),
];

pub(crate) fn same_path(actual: &Path, expected: &Path) -> bool {
    actual
        .to_str()
        .zip(expected.to_str())
        .is_some_and(|(actual, expected)| actual.eq_ignore_ascii_case(expected))
}

pub(crate) fn ordinary_path(path: &Path) -> Result<()> {
    for part in path.ancestors().filter(|part| !part.as_os_str().is_empty()) {
        let metadata = std::fs::symlink_metadata(part)?;
        ensure!(
            metadata.file_attributes() & 0x400 == 0,
            "test path has a reparse point"
        );
    }
    Ok(())
}

pub fn emit(record: Value) -> Result<()> {
    let mut output = io::stdout().lock();
    writeln!(output, "{record}")?;
    output.flush()?;
    Ok(())
}

pub fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

pub fn pump() {
    let mut message = MSG::default();
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

pub fn wait<T>(
    limit: Duration,
    mut observe: impl FnMut() -> Result<Option<T>>,
) -> Result<Option<T>> {
    let deadline = Instant::now() + limit;
    loop {
        pump();
        if let Some(value) = observe()? {
            return Ok(Some(value));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(15));
    }
}

pub fn wait_for_evidence(gate: Option<&Path>) -> Result<()> {
    if let Some(path) = gate {
        wait(Duration::from_secs(30), || Ok(path.is_file().then_some(())))?
            .context("evidence gate was not opened")?;
    }
    Ok(())
}

pub struct Runtime;

impl Runtime {
    pub fn initialize() -> Result<Self> {
        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)? };
        let token = Handle(token);
        let mut elevation = TOKEN_ELEVATION::default();
        let mut length = 0;
        unsafe {
            GetTokenInformation(
                token.0,
                TokenElevation,
                Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
                std::mem::size_of_val(&elevation) as u32,
                &mut length,
            )?;
        }
        ensure!(
            elevation.TokenIsElevated == 0,
            "use the guest's ordinary token"
        );
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        Ok(Self)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

pub fn input_desktop() -> Result<String> {
    unsafe {
        let desktop = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)?;
        let mut name = [0u16; 256];
        let mut size = 0;
        let status = GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            std::mem::size_of_val(&name) as u32,
            Some(&mut size),
        );
        let _ = CloseDesktop(desktop);
        status?;
        Ok(String::from_utf16_lossy(
            &name[..name
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(name.len())],
        ))
    }
}

pub fn require_console() -> Result<()> {
    let mut session = 0;
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session)? };
    ensure!(
        session != 0 && session == unsafe { WTSGetActiveConsoleSessionId() },
        "start in the dedicated guest's signed-in console session"
    );
    ensure!(
        input_desktop()? == "Default",
        "start with the console unlocked"
    );
    Ok(())
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub struct Fixture {
    _job: Handle,
    process: Handle,
    pub pid: u32,
    pub title: &'static str,
}

fn append_argument(command: &mut Vec<u16>, argument: &OsStr) {
    let quote = b'"' as u16;
    let slash = b'\\' as u16;
    command.push(quote);
    let mut slashes = 0;
    for unit in argument.encode_wide() {
        if unit == slash {
            slashes += 1;
            continue;
        }
        let count = if unit == quote {
            2 * slashes + 1
        } else {
            slashes
        };
        command.extend(std::iter::repeat_n(slash, count));
        command.push(unit);
        slashes = 0;
    }
    command.extend(std::iter::repeat_n(slash, 2 * slashes));
    command.push(quote);
}

impl Fixture {
    pub fn birth_time(&self) -> Result<u64> {
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        unsafe {
            GetProcessTimes(
                self.process.0,
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )?
        };
        Ok((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
    }

    pub fn launch(
        profile: &str,
        exe: &Path,
        arguments: &[OsString],
        activate: bool,
    ) -> Result<Self> {
        let title = FIXTURES
            .iter()
            .find(|(name, _)| *name == profile)
            .map(|(_, title)| *title)
            .context("unknown fixture profile")?;
        ensure!(
            exe.is_absolute() && exe.is_file(),
            "supply the absolute fixture executable path"
        );
        let application = wide(exe.as_os_str());
        let mut command = Vec::new();
        append_argument(&mut command, exe.as_os_str());
        for argument in arguments {
            command.push(b' ' as u16);
            append_argument(&mut command, argument);
        }
        command.push(0);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let job = Handle(unsafe { CreateJobObjectW(None, PCWSTR::null())? });
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )?;
        }
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESHOWWINDOW,
            wShowWindow: if activate {
                SW_SHOWNORMAL.0
            } else {
                SW_SHOWNOACTIVATE.0
            } as u16,
            ..Default::default()
        };
        let mut created = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(
                PCWSTR(application.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_SUSPENDED,
                None,
                PCWSTR::null(),
                &startup,
                &mut created,
            )?;
        }
        let process = Handle(created.hProcess);
        let thread = Handle(created.hThread);
        unsafe {
            if let Err(error) = AssignProcessToJobObject(job.0, process.0) {
                let _ = TerminateProcess(process.0, 1);
                return Err(error).context("assign fixture to the disposable job");
            }
            ensure!(ResumeThread(thread.0) != u32::MAX, "resume fixture");
        }
        Ok(Self {
            _job: job,
            process,
            pid: created.dwProcessId,
            title,
        })
    }

    pub fn find_window(&self, visible_only: bool) -> Result<Option<HWND>> {
        ensure!(
            unsafe { WaitForSingleObject(self.process.0, 0) } == WAIT_TIMEOUT,
            "fixture process exited before creating its expected window"
        );
        let mut found = WindowSearch {
            pid: self.pid,
            title: self.title,
            visible_only,
            found_visible: false,
            window: HWND::default(),
        };
        unsafe {
            EnumWindows(
                Some(find_window),
                LPARAM((&mut found as *mut WindowSearch).expose_provenance() as isize),
            )?
        };
        Ok((!found.window.is_invalid()).then_some(found.window))
    }

    pub fn report_window_discovery(&self) -> Result<()> {
        let mut inventory = (self.pid, Vec::<Value>::new());
        unsafe {
            EnumWindows(
                Some(collect_fixture_windows),
                LPARAM((&mut inventory as *mut (u32, Vec<Value>)).expose_provenance() as isize),
            )?
        };
        emit(json!({
            "event": "fixture-window-discovery-diagnostic",
            "fixturePid": self.pid, "fixtureBirth100ns": self.birth_time()?,
            "expectedTitle": self.title, "windows": inventory.1
        }))
    }
}

unsafe extern "system" fn collect_fixture_windows(
    window: HWND,
    argument: LPARAM,
) -> windows::core::BOOL {
    let (pid, windows) = unsafe { &mut *(argument.0 as *mut (u32, Vec<Value>)) };
    if window_pid(window) == *pid && windows.len() < 16 {
        let mut class = [0u16; 128];
        let length = unsafe { GetClassNameW(window, &mut class) }.max(0) as usize;
        windows.push(json!({
            "hwnd": window.0.addr(),
            "visible": unsafe { IsWindowVisible(window) }.as_bool(),
            "title": window_title(window),
            "class": String::from_utf16_lossy(&class[..length])
        }));
    }
    true.into()
}

struct WindowSearch<'a> {
    pid: u32,
    title: &'a str,
    visible_only: bool,
    found_visible: bool,
    window: HWND,
}

unsafe extern "system" fn find_window(window: HWND, argument: LPARAM) -> windows::core::BOOL {
    let search = unsafe { &mut *(argument.0 as *mut WindowSearch) };
    if window_pid(window) == search.pid && window_title(window) == search.title {
        let visible = unsafe { IsWindowVisible(window) }.as_bool();
        if visible || (!search.visible_only && !search.found_visible) {
            search.window = window;
            search.found_visible = visible;
        }
    }
    true.into()
}

pub fn window_pid(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
}

pub fn window_title(window: HWND) -> String {
    let mut title = [0; 256];
    let count = unsafe { GetWindowTextW(window, &mut title) };
    String::from_utf16_lossy(&title[..count as usize])
}

pub fn window_rect(window: HWND) -> Result<RECT> {
    let mut bounds = RECT::default();
    unsafe { GetWindowRect(window, &mut bounds)? };
    Ok(bounds)
}

pub const FOREIGN_RGB: u32 = 0x24c78f;

const CONTROL_TITLE: &str = "Senses foreground control";
const SWATCH_TITLE: &str = "Foreign fixture swatch";

thread_local! {
    static SWATCH_REPAINT: Cell<Option<(HWND, RECT)>> = const { Cell::new(None) };
}

pub struct TestWindow(pub HWND);

impl TestWindow {
    pub fn repaint_swatch(&self) -> Result<()> {
        ensure!(
            window_pid(self.0) == unsafe { GetCurrentProcessId() }
                && window_title(self.0) == SWATCH_TITLE
                && unsafe { GetWindowLongPtrW(self.0, GWL_EXSTYLE) } as u32 & WS_EX_NOACTIVATE.0
                    != 0,
            "repaint requires the owned nonactivating swatch"
        );
        let mut client = RECT::default();
        unsafe { GetClientRect(self.0, &mut client)? };
        ensure!(
            client.right > client.left
                && client.bottom > client.top
                && SWATCH_REPAINT.get().is_none(),
            "swatch does not have one paintable client area"
        );
        SWATCH_REPAINT.set(Some((self.0, client)));
        let redrawn = unsafe {
            RedrawWindow(
                Some(self.0),
                None,
                None,
                RDW_INVALIDATE | RDW_UPDATENOW | RDW_NOERASE | RDW_NOCHILDREN,
            )
        };
        let painted = SWATCH_REPAINT.take().is_none();
        ensure!(
            redrawn.as_bool() && painted && unsafe { GdiFlush().as_bool() },
            "the owned swatch did not repaint its entire client area"
        );
        Ok(())
    }

    pub fn create(bounds: RECT, overlap: bool) -> Result<Self> {
        let module = unsafe { GetModuleHandleW(None)? };
        let class = WNDCLASSW {
            lpfnWndProc: Some(test_window_proc),
            hInstance: HINSTANCE(module.0),
            lpszClassName: w!("BackstageSensesTestWindow"),
            ..Default::default()
        };
        ensure!(
            unsafe { RegisterClassW(&class) } != 0,
            "register test window class"
        );
        let ex_style = if overlap {
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
        } else {
            WS_EX_TOOLWINDOW
        };
        let window = Self(unsafe {
            CreateWindowExW(
                ex_style,
                class.lpszClassName,
                if overlap {
                    w!("Foreign fixture swatch")
                } else {
                    w!("Senses foreground control")
                },
                if overlap {
                    WS_POPUP
                } else {
                    WS_OVERLAPPEDWINDOW
                },
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                None,
                None,
                Some(HINSTANCE(module.0)),
                None,
            )?
        });
        if overlap {
            unsafe {
                SetWindowPos(
                    window.0,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )?;
            }
        } else {
            unsafe {
                SetWindowPos(
                    window.0,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )?;
                let _ = ShowWindow(window.0, SW_SHOW);
            }
        }
        pump();
        Ok(window)
    }

    fn control_target(&self) -> Result<(RECT, POINT, u32)> {
        let pid = unsafe { GetCurrentProcessId() };
        ensure!(
            window_pid(self.0) == pid
                && window_title(self.0) == CONTROL_TITLE
                && unsafe { IsWindowVisible(self.0) }.as_bool(),
            "owned foreground control is unavailable"
        );
        let rect = window_rect(self.0)?;
        let mut client = RECT::default();
        unsafe { GetClientRect(self.0, &mut client)? };
        let mut point = POINT {
            x: client.left.midpoint(client.right),
            y: client.top.midpoint(client.bottom),
        };
        ensure!(
            client.right > client.left
                && client.bottom > client.top
                && unsafe { ClientToScreen(self.0, &mut point) }.as_bool(),
            "foreground control has no physical client click point"
        );
        ensure!(
            rect.left <= point.x
                && point.x < rect.right
                && rect.top <= point.y
                && point.y < rect.bottom
                && !unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONULL) }.is_invalid()
                && unsafe { WindowFromPoint(point) } == self.0,
            "foreground control click point is not visible on the owned window"
        );
        Ok((rect, point, pid))
    }

    pub fn acquire_control(
        &self,
        limit: Duration,
        native: Option<crate::activation::Permit>,
    ) -> Result<()> {
        let (rect, point, pid) = self.control_target()?;
        emit(json!({
            "event": "foreground-control", "controlHwnd": self.0.0.addr(), "controlPid": pid,
            "controlTitle": CONTROL_TITLE, "controlRect": [rect.left, rect.top, rect.right, rect.bottom],
            "activationPoint": [point.x, point.y], "activationWaitMs": limit.as_millis(),
            "foregroundHwnd": unsafe { GetForegroundWindow() }.0.addr(),
            "nativeActivation": native.is_some()
        }))?;
        if let Some(native) = native {
            native.acquire(self.0, (rect, point, pid), || self.control_target())?;
        }
        let mut quiet = None;
        wait(limit, || {
            if unsafe { GetForegroundWindow() } != self.0
                || [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
                    .iter()
                    .any(|button| unsafe { GetAsyncKeyState(i32::from(button.0)) } < 0)
            {
                quiet = None;
                return Ok(None);
            }
            let mut cursor = POINT::default();
            unsafe { GetCursorPos(&mut cursor)? };
            let (position, since) = quiet.get_or_insert_with(|| (cursor, Instant::now()));
            if cursor != *position {
                *position = cursor;
                *since = Instant::now();
            }
            Ok((since.elapsed() >= Duration::from_millis(175)).then_some(()))
        })?
        .context("test window did not acquire quiet foreground before fixture launch")?;
        let (current_rect, current_point, _) = self.control_target()?;
        ensure!(
            rect == current_rect
                && point == current_point
                && unsafe { GetForegroundWindow() } == self.0,
            "foreground control changed during acquisition"
        );
        emit(json!({
            "event": "foreground-control-acquired", "controlHwnd": self.0.0.addr(), "controlPid": pid,
            "controlRect": [rect.left, rect.top, rect.right, rect.bottom], "activationPoint": [point.x, point.y]
        }))
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

unsafe extern "system" fn test_window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    crate::activation::observe_click(window, message, lparam);
    unsafe {
        if message != WM_PAINT {
            return DefWindowProcW(window, message, wparam, lparam);
        }
        let mut paint = PAINTSTRUCT::default();
        let dc = BeginPaint(window, &mut paint);
        let bgr = ((FOREIGN_RGB & 0xff) << 16) | (FOREIGN_RGB & 0xff00) | (FOREIGN_RGB >> 16);
        let brush = CreateSolidBrush(COLORREF(bgr));
        let filled = FillRect(dc, &paint.rcPaint, brush) != 0;
        let _ = DeleteObject(brush.into());
        let ended = EndPaint(window, &paint).as_bool();
        if filled && ended && SWATCH_REPAINT.get() == Some((window, paint.rcPaint)) {
            SWATCH_REPAINT.set(None);
        }
        LRESULT(0)
    }
}

thread_local! {
    static FOREGROUND_EVENTS: Cell<u32> = const { Cell::new(0) };
    static FOREGROUND_PENDING: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "system" fn foreground_event(
    _: HWINEVENTHOOK,
    _: u32,
    window: HWND,
    _: i32,
    _: i32,
    thread: u32,
    event_tick: u32,
) {
    let mut callback_qpc = -1;
    let _ = unsafe { QueryPerformanceCounter(&mut callback_qpc) };
    let callback_tick = unsafe { GetTickCount64() };
    // WinEvent reports a 32-bit uptime timestamp. Extend it to the same
    // 64-bit uptime epoch as the probe's phase boundaries.
    let age = (callback_tick as u32).wrapping_sub(event_tick);
    let event_uptime = callback_tick.checked_sub(u64::from(age));
    FOREGROUND_EVENTS.set(FOREGROUND_EVENTS.get().saturating_add(1));
    FOREGROUND_PENDING.with_borrow_mut(|pending| {
        pending.push(json!({
            "event": "foreground-callback",
            "window": window.0 as usize,
            "windowPid": window_pid(window),
            "eventThread": thread,
            "eventTick32Ms": event_tick,
            "eventTick64Ms": event_uptime,
            "callbackTick64Ms": callback_tick,
            "callbackQpc": callback_qpc
        }));
    });
}

pub struct ForegroundWatch {
    expected: HWND,
    cursor: POINT,
    hook: HWINEVENTHOOK,
}

impl ForegroundWatch {
    pub fn start(expected: HWND) -> Result<Self> {
        let mut cursor = POINT::default();
        unsafe { GetCursorPos(&mut cursor)? };
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(foreground_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        ensure!(!hook.is_invalid(), "could not observe foreground changes");
        FOREGROUND_EVENTS.set(0);
        FOREGROUND_PENDING.with_borrow_mut(Vec::clear);
        Ok(Self {
            expected,
            cursor,
            hook,
        })
    }

    pub fn observation(&self) -> Result<Value> {
        pump();
        for event in FOREGROUND_PENDING.with_borrow_mut(std::mem::take) {
            emit(event)?;
        }
        let count = FOREGROUND_EVENTS.get();
        let mut cursor = POINT::default();
        unsafe { GetCursorPos(&mut cursor)? };
        Ok(json!({
            "foregroundEvents": count,
            "foregroundStillControl": unsafe { GetForegroundWindow() } == self.expected,
            "cursorAtInitialPosition": cursor == self.cursor
        }))
    }

    pub fn unchanged(&self) -> Result<()> {
        let reading = self.observation()?;
        if reading["foregroundEvents"] != 0
            || reading["foregroundStillControl"] != true
            || reading["cursorAtInitialPosition"] != true
        {
            emit(json!({"event":"foreground-violation","observation":reading}))?;
            bail!(
                "fixture operation disturbed foreground or cursor, or the guest was used during the case"
            );
        }
        Ok(())
    }
}

impl Drop for ForegroundWatch {
    fn drop(&mut self) {
        let _ = unsafe { UnhookWinEvent(self.hook) };
    }
}
