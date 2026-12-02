use super::*;
use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, GetLastError, HWND, POINT, RECT, SetLastError,
};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    IsWindowEnabled, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const LEFT_DOWN: usize = 0x0001;
const RIGHT_DOWN: usize = 0x0002;
const MAX_DRAG_STEPS: u32 = 1000;

struct DpiScope(DPI_AWARENESS_CONTEXT);

impl DpiScope {
    fn new() -> Result<Self, InputError> {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.is_null() {
            return Err(InputError::NeedsRealInput);
        }
        Ok(Self(previous))
    }
}

impl Drop for DpiScope {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Recipient {
    hwnd: HWND,
    thread: u32,
}

impl Recipient {
    fn identify(hwnd: HWND, expected: &Window) -> Result<Self, InputError> {
        let mut pid = 0;
        // PostMessageW treats null as a thread post and 0xffff as broadcast.
        if hwnd.is_null() || hwnd == HWND_BROADCAST {
            return Err(InputError::TargetChanged);
        }
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if thread == 0 || pid == 0 || pid != expected.pid {
            return Err(InputError::TargetChanged);
        }
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return Err(InputError::TargetChanged);
        }
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let read =
            unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) };
        unsafe { CloseHandle(process) };
        let birth = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        if read == 0 || birth != expected.birth {
            return Err(InputError::TargetChanged);
        }
        let current_thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if current_thread != thread || pid != expected.pid {
            return Err(InputError::TargetChanged);
        }
        Ok(Self { hwnd, thread })
    }

    fn bounds(self, monitor: Monitor) -> Result<Monitor, InputError> {
        let mut bounds = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut bounds) } == 0
            || unsafe { IsWindowVisible(self.hwnd) } == 0
            || unsafe { IsWindowEnabled(self.hwnd) } == 0
            || unsafe { IsIconic(self.hwnd) } != 0
            || bounds.left < monitor.left
            || bounds.top < monitor.top
            || bounds.right > monitor.right
            || bounds.bottom > monitor.bottom
            || bounds.left >= bounds.right
            || bounds.top >= bounds.bottom
        {
            return Err(InputError::TargetChanged);
        }
        Ok(Monitor {
            left: bounds.left,
            top: bounds.top,
            right: bounds.right,
            bottom: bounds.bottom,
        })
    }
}

struct Session<'a> {
    expected: &'a Window,
    root: Recipient,
    monitor: Monitor,
    sequence: PostSequence<'a>,
}

impl Session<'_> {
    fn root_snapshot(&self) -> Result<Window, InputError> {
        let live = Recipient::identify(self.root.hwnd, self.expected)?;
        if live != self.root || unsafe { GetAncestor(live.hwnd, GA_ROOT) } != live.hwnd {
            return Err(InputError::TargetChanged);
        }
        let bounds = live.bounds(self.monitor)?;
        require_uncloaked(live.hwnd)?;
        let title = window_title(live.hwnd)?;
        if Recipient::identify(live.hwnd, self.expected)? != live {
            return Err(InputError::TargetChanged);
        }
        Ok(Window {
            hwnd: live.hwnd as usize,
            pid: self.expected.pid,
            birth: self.expected.birth,
            title,
            bounds,
            visible: true,
            minimized: false,
        })
    }

    fn recipient(&self, hwnd: HWND) -> Result<Recipient, InputError> {
        let recipient = Recipient::identify(hwnd, self.expected)?;
        if recipient.hwnd != self.root.hwnd
            && (unsafe { IsChild(self.root.hwnd, recipient.hwnd) } == 0
                || unsafe { GetAncestor(recipient.hwnd, GA_ROOT) } != self.root.hwnd)
        {
            return Err(InputError::TargetChanged);
        }
        recipient.bounds(self.monitor)?;
        Ok(recipient)
    }

    fn post(
        &mut self,
        target: Recipient,
        message: u32,
        wparam: usize,
        position: Position,
    ) -> Result<(), InputError> {
        if self.recipient(target.hwnd)? != target {
            return Err(InputError::TargetChanged);
        }
        let lparam = match position {
            Position::Focus(value, implicit) => {
                if implicit && self.focus()? != target.hwnd {
                    return Err(InputError::TargetChanged);
                }
                if message == WM_CHAR && unsafe { IsWindowUnicode(target.hwnd) } == 0 {
                    return Err(InputError::NeedsRealInput);
                }
                value
            }
            Position::Pointer(point, coordinates) => {
                self.validate_pointer(point)?;
                match coordinates {
                    PointerCoordinates::Screen => {
                        if self.hit_test(point)? != target {
                            return Err(InputError::TargetChanged);
                        }
                        pack_point(point)?
                    }
                    PointerCoordinates::Client => {
                        if self.hit_test(point)? != target {
                            return Err(InputError::TargetChanged);
                        }
                        pack_point(client_point(target.hwnd, point, true)?)?
                    }
                    PointerCoordinates::Drag => {
                        pack_point(client_point(target.hwnd, point, false)?)?
                    }
                }
            }
        };
        if target != self.root {
            require_uncloaked(target.hwnd)?;
        }
        let live = self.root_snapshot()?;
        self.sequence.post(&live, || {
            if unsafe { PostMessageW(target.hwnd, message, wparam, lparam) } == 0 {
                return Err(InputError::PostFailed(io::Error::last_os_error()));
            }
            Ok(())
        })
    }

    fn validate_pointer(&self, point: POINT) -> Result<(), InputError> {
        client_point(self.root.hwnd, point, true)?;
        let visible = self.recipient(unsafe { WindowFromPoint(point) })?;
        if unsafe { GetAncestor(visible.hwnd, GA_ROOT) } != self.root.hwnd {
            return Err(InputError::TargetChanged);
        }
        Ok(())
    }

    fn hit_test(&self, point: POINT) -> Result<Recipient, InputError> {
        let mut current = self.root;
        // Win32 returns the parent itself when no immediate child covers the point.
        // Bound traversal so a changing window tree cannot cycle indefinitely.
        for _ in 0..128 {
            let client = client_point(current.hwnd, point, true)?;
            let child = unsafe {
                ChildWindowFromPointEx(
                    current.hwnd,
                    client,
                    CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT,
                )
            };
            if child == current.hwnd {
                return Ok(current);
            }
            current = self.recipient(child)?;
        }
        Err(InputError::TargetChanged)
    }

    fn focus(&self) -> Result<HWND, InputError> {
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetGUIThreadInfo(self.root.thread, &mut info) } == 0 || info.hwndFocus.is_null()
        {
            return Err(InputError::NeedsRealInput);
        }
        Ok(info.hwndFocus)
    }

    fn keyboard_target(&self, target: Option<usize>) -> Result<Recipient, InputError> {
        let hwnd = match target {
            Some(hwnd) => hwnd as HWND,
            None => self.focus()?,
        };
        self.recipient(hwnd)
    }

    fn pointer(
        &mut self,
        target: Recipient,
        message: u32,
        wparam: usize,
        point: POINT,
        coordinates: PointerCoordinates,
    ) -> Result<(), InputError> {
        self.post(
            target,
            message,
            wparam,
            Position::Pointer(point, coordinates),
        )
    }

    fn click(&mut self, at: Point, right: bool, double: bool) -> Result<(), InputError> {
        let point = screen_point(self.monitor, at)?;
        let target = self.hit_test(point)?;
        let (down, up, double_click, flag) = if right {
            (WM_RBUTTONDOWN, WM_RBUTTONUP, WM_RBUTTONDBLCLK, RIGHT_DOWN)
        } else {
            (WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, LEFT_DOWN)
        };
        self.pointer(target, WM_MOUSEMOVE, 0, point, PointerCoordinates::Client)?;
        self.pointer(target, down, flag, point, PointerCoordinates::Client)?;
        self.pointer(target, up, 0, point, PointerCoordinates::Client)?;
        if double {
            self.pointer(
                target,
                double_click,
                flag,
                point,
                PointerCoordinates::Client,
            )?;
            self.pointer(target, up, 0, point, PointerCoordinates::Client)?;
        }
        Ok(())
    }

    fn drag(&mut self, start: Point, end: Point, steps: u32) -> Result<(), InputError> {
        if !(1..=MAX_DRAG_STEPS).contains(&steps) {
            return Err(InputError::InvalidCoordinates);
        }
        let from = screen_point(self.monitor, start)?;
        let to = screen_point(self.monitor, end)?;
        let target = self.hit_test(from)?;
        let trajectory = (1..=steps).map(|step| POINT {
            x: interpolate(from.x, to.x, step, steps),
            y: interpolate(from.y, to.y, step, steps),
        });
        // Check the entire planned gesture before posting its first message.
        // Each point is checked again immediately before it is posted.
        for point in trajectory.clone() {
            self.validate_pointer(point)?;
            pack_point(client_point(target.hwnd, point, false)?)?;
        }
        self.pointer(target, WM_MOUSEMOVE, 0, from, PointerCoordinates::Client)?;
        self.pointer(
            target,
            WM_LBUTTONDOWN,
            LEFT_DOWN,
            from,
            PointerCoordinates::Client,
        )?;
        // Keep the drag bound to the recipient of the button-down, even when it
        // passes over other controls in the same top-level window.
        for point in trajectory {
            self.pointer(
                target,
                WM_MOUSEMOVE,
                LEFT_DOWN,
                point,
                PointerCoordinates::Drag,
            )?;
        }
        self.pointer(target, WM_LBUTTONUP, 0, to, PointerCoordinates::Drag)
    }

    fn scroll(&mut self, at: Point, dx: i16, dy: i16) -> Result<(), InputError> {
        let point = screen_point(self.monitor, at)?;
        let target = self.hit_test(point)?;
        if dy == 0 && dx == 0 {
            return Err(InputError::InvalidCoordinates);
        }
        for (message, delta) in [(WM_MOUSEWHEEL, dy), (WM_MOUSEHWHEEL, dx)] {
            if delta != 0 {
                self.pointer(
                    target,
                    message,
                    usize::from(delta as u16) << 16,
                    point,
                    PointerCoordinates::Screen,
                )?;
            }
        }
        Ok(())
    }

    fn type_text(&mut self, text: &str, hwnd: Option<usize>) -> Result<(), InputError> {
        if text.is_empty()
            || text.encode_utf16().take(4097).count() > 4096
            || text.chars().any(char::is_control)
        {
            return Err(InputError::NeedsRealInput);
        }
        let target = self.keyboard_target(hwnd)?;
        for code_unit in text.encode_utf16() {
            self.post(
                target,
                WM_CHAR,
                usize::from(code_unit),
                Position::Focus(1, hwnd.is_none()),
            )?;
        }
        Ok(())
    }

    fn keys(&mut self, keys: &[u16], hwnd: Option<usize>) -> Result<(), InputError> {
        if keys.is_empty() || keys.len() > 128 {
            return Err(InputError::NeedsRealInput);
        }
        let parameters = keys
            .iter()
            .copied()
            .map(key_parameters)
            .collect::<Result<Vec<_>, _>>()?;
        let target = self.keyboard_target(hwnd)?;
        for (&key, (down, up)) in keys.iter().zip(parameters) {
            self.post(
                target,
                WM_KEYDOWN,
                usize::from(key),
                Position::Focus(down, hwnd.is_none()),
            )?;
            self.post(
                target,
                WM_KEYUP,
                usize::from(key),
                Position::Focus(up, hwnd.is_none()),
            )?;
        }
        Ok(())
    }

    fn run(&mut self, action: Action<'_>) -> Result<(), InputError> {
        self.sequence.check(&self.root_snapshot()?)?;
        match action {
            Action::Click { at, right, double } => self.click(at, right, double),
            Action::Hover { at } => {
                let point = screen_point(self.monitor, at)?;
                let target = self.hit_test(point)?;
                self.pointer(target, WM_MOUSEMOVE, 0, point, PointerCoordinates::Client)
            }
            Action::Drag { from, to, steps } => self.drag(from, to, steps),
            Action::Scroll { at, dx, dy } => self.scroll(at, dx, dy),
            Action::Type { text, target } => self.type_text(text, target),
            Action::Key { key, target } => self.keys(&[key], target),
            Action::Keys { keys, target } => self.keys(keys, target),
        }
    }
}

#[derive(Clone, Copy)]
enum PointerCoordinates {
    Client,
    Screen,
    Drag,
}

enum Position {
    Focus(isize, bool),
    Pointer(POINT, PointerCoordinates),
}

fn screen_point(monitor: Monitor, at: Point) -> Result<POINT, InputError> {
    let x = monitor
        .left
        .checked_add(at.x)
        .ok_or(InputError::InvalidCoordinates)?;
    let y = monitor
        .top
        .checked_add(at.y)
        .ok_or(InputError::InvalidCoordinates)?;
    if at.x < 0 || at.y < 0 || x >= monitor.right || y >= monitor.bottom {
        return Err(InputError::InvalidCoordinates);
    }
    Ok(POINT { x, y })
}

fn client_point(hwnd: HWND, screen: POINT, contained: bool) -> Result<POINT, InputError> {
    let mut point = screen;
    if unsafe { ScreenToClient(hwnd, &mut point) } == 0 {
        return Err(InputError::TargetChanged);
    }
    if contained {
        let mut bounds = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut bounds) } == 0 {
            return Err(InputError::TargetChanged);
        }
        if point.x < bounds.left
            || point.x >= bounds.right
            || point.y < bounds.top
            || point.y >= bounds.bottom
        {
            return Err(InputError::InvalidCoordinates);
        }
    }
    Ok(point)
}

fn pack_point(point: POINT) -> Result<isize, InputError> {
    let x = i16::try_from(point.x).map_err(|_| InputError::InvalidCoordinates)?;
    let y = i16::try_from(point.y).map_err(|_| InputError::InvalidCoordinates)?;
    Ok((u32::from(x as u16) | (u32::from(y as u16) << 16)) as isize)
}

fn interpolate(from: i32, to: i32, step: u32, steps: u32) -> i32 {
    let from = i64::from(from);
    (from + (i64::from(to) - from) * i64::from(step) / i64::from(steps)) as i32
}

pub(super) fn key_parameters(key: u16) -> Result<(isize, isize), InputError> {
    if !ordinary_key(key) {
        return Err(InputError::NeedsRealInput);
    }
    let scan = unsafe { MapVirtualKeyW(u32::from(key), MAPVK_VK_TO_VSC_EX) };
    let prefix = scan >> 8;
    if scan == 0 || !matches!(prefix, 0 | 0xe0) {
        return Err(InputError::NeedsRealInput);
    }
    let extended = u32::from(prefix == 0xe0) << 24;
    let down = 1 | ((scan & 0xff) << 16) | extended;
    let up = down | (1 << 30) | (1 << 31);
    Ok((down as i32 as isize, up as i32 as isize))
}

fn require_uncloaked(hwnd: HWND) -> Result<(), InputError> {
    let mut cloaked = 0u32;
    let result = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    };
    if result < 0 || cloaked != 0 {
        return Err(InputError::TargetChanged);
    }
    Ok(())
}

fn window_title(hwnd: HWND) -> Result<String, InputError> {
    unsafe { SetLastError(0) };
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    if !(0..32767).contains(&length) || (length == 0 && unsafe { GetLastError() } != 0) {
        return Err(InputError::TargetChanged);
    }
    // An extra code unit distinguishes a complete copy from a title that
    // grew after the length query. Treat concurrent growth as a stale snapshot.
    let mut text = vec![0u16; length as usize + 2];
    unsafe { SetLastError(0) };
    let copied = unsafe { GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32) };
    if copied < 0 || copied > length || (copied == 0 && unsafe { GetLastError() } != 0) {
        return Err(InputError::TargetChanged);
    }
    Ok(String::from_utf16_lossy(&text[..copied as usize]))
}

pub(super) fn perform(
    window: &Window,
    monitor: Monitor,
    authorize: &dyn Fn(&Window) -> bool,
    support: &dyn Fn(&Window, Operation) -> bool,
    action: Action<'_>,
) -> Result<Delivery, InputError> {
    let _dpi = DpiScope::new()?;
    let root = Recipient::identify(window.hwnd as HWND, window)?;
    let mut session = Session {
        expected: window,
        root,
        monitor,
        sequence: PostSequence {
            operation: action.operation(),
            authorize,
            support,
            posted: false,
        },
    };
    let result = session.run(action);
    session.sequence.finish(result)
}
