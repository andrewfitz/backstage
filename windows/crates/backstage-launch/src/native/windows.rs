use super::*;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::{
    Mutex, MutexGuard, OnceLock,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread::JoinHandle;
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Accessibility::*;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows_sys::core::BOOL;

const EX_STYLE_MASK: u32 = WS_EX_APPWINDOW | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;

impl From<RECT> for Monitor {
    fn from(rect: RECT) -> Self {
        Self {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        }
    }
}

impl From<Monitor> for RECT {
    fn from(bounds: Monitor) -> Self {
        Self {
            left: bounds.left,
            top: bounds.top,
            right: bounds.right,
            bottom: bounds.bottom,
        }
    }
}

impl Monitor {
    fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }
    fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct MonitorIdentity {
    handle: usize,
    device: [u16; 32],
}

pub fn validate_monitor(bounds: Monitor, primary: bool) -> Result<MonitorIdentity, LaunchError> {
    if bounds.width() <= 0 || bounds.height() <= 0 {
        return Err(LaunchError::Refused("invalid monitor bounds"));
    }
    let handle = unsafe { MonitorFromRect(&bounds.into(), MONITOR_DEFAULTTONULL) };
    if handle.is_null() {
        return Err(LaunchError::Refused("the requested monitor is unavailable"));
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    checked(
        unsafe { GetMonitorInfoW(handle, &mut info.monitorInfo) },
        "query monitor",
    )?;
    if Monitor::from(info.monitorInfo.rcMonitor) != bounds
        || (info.monitorInfo.dwFlags & 1 != 0) != primary
    {
        return Err(LaunchError::Refused(
            "the requested monitor no longer matches the display topology",
        ));
    }
    if !primary {
        struct Overlap {
            selected: HMONITOR,
            bounds: Monitor,
            found: bool,
        }
        unsafe extern "system" fn inspect(
            monitor: HMONITOR,
            _: HDC,
            bounds: *mut RECT,
            data: LPARAM,
        ) -> BOOL {
            let context = unsafe { &mut *(data as *mut Overlap) };
            if monitor != context.selected && intersects(context.bounds, unsafe { *bounds }.into())
            {
                context.found = true;
            }
            1
        }
        let mut overlap = Overlap {
            selected: handle,
            bounds,
            found: false,
        };
        checked(
            unsafe {
                EnumDisplayMonitors(
                    null_mut(),
                    null(),
                    Some(inspect),
                    (&mut overlap as *mut Overlap) as LPARAM,
                )
            },
            "check for overlapping displays",
        )?;
        if overlap.found {
            return Err(LaunchError::Refused(
                "the requested hidden monitor overlaps another display",
            ));
        }
    }
    Ok(MonitorIdentity {
        handle: handle as usize,
        device: info.szDevice,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WindowOwner {
    process: ProcessIdentity,
    thread: u32,
}

fn window_owner(hwnd: HWND, job: Option<&Handle>) -> Option<WindowOwner> {
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if thread == 0 || pid == 0 {
        return None;
    }
    let process = Handle::new(
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) },
        "open window process",
    )
    .ok()?;
    if let Some(job) = job {
        let mut member = 0;
        if unsafe { IsProcessInJob(process.raw(), job.raw(), &mut member) } == 0 || member == 0 {
            return None;
        }
    }
    let identity = process_identity(process.raw(), pid).ok()?;
    let mut current_pid = 0;
    if unsafe { GetWindowThreadProcessId(hwnd, &mut current_pid) } != thread || current_pid != pid {
        return None;
    }
    Some(WindowOwner {
        process: identity,
        thread,
    })
}

/// A revalidation handle that can be cloned without keeping the app or its job alive.
#[derive(Clone)]
pub struct AppOwnership {
    scope: OwnershipScope,
    lifetime: Weak<()>,
}

#[derive(Clone)]
enum OwnershipScope {
    Job(Weak<Handle>),
    Adopted { hwnd: usize, owner: WindowOwner },
}

impl AppOwnership {
    pub(super) fn job(job: Weak<Handle>, lifetime: Weak<()>) -> Self {
        Self {
            scope: OwnershipScope::Job(job),
            lifetime,
        }
    }

    /// Enumerate current candidates. Revalidate an identity at the point of use.
    pub fn members(&self) -> Result<Vec<ProcessIdentity>, LaunchError> {
        if self.lifetime.strong_count() == 0 {
            return Ok(Vec::new());
        }
        match &self.scope {
            OwnershipScope::Job(job) => {
                let Some(job) = job.upgrade() else {
                    return Ok(Vec::new());
                };
                let mut members = Vec::new();
                for pid in job_pids(&job)? {
                    if let Some(process) = job_process_identity(&job, pid)? {
                        members.push(process);
                    }
                }
                Ok(members)
            }
            OwnershipScope::Adopted { hwnd, owner } => Ok(self
                .owns_window(*hwnd, owner.process)?
                .then_some(owner.process)
                .into_iter()
                .collect()),
        }
    }

    /// Enumerate current candidates. Revalidate an identity at the point of use.
    pub fn windows(&self) -> Result<Vec<Window>, LaunchError> {
        if self.lifetime.strong_count() == 0 {
            return Ok(Vec::new());
        }
        match &self.scope {
            OwnershipScope::Job(job) => match job.upgrade() {
                Some(job) => job_windows(&job),
                None => Ok(Vec::new()),
            },
            OwnershipScope::Adopted { hwnd, owner } => {
                if !self.owns_window(*hwnd, owner.process)? {
                    return Ok(Vec::new());
                }
                let window = WindowInfo::read(*hwnd as HWND, *owner)?.window;
                Ok(self
                    .owns_window(*hwnd, owner.process)?
                    .then_some(window)
                    .into_iter()
                    .collect())
            }
        }
    }

    /// Read the current placement of an exact, visible, uncloaked root window.
    pub fn positioned_window(
        &self,
        handle: usize,
        process: ProcessIdentity,
    ) -> Result<Option<Window>, LaunchError> {
        let hwnd = handle as HWND;
        if !self.owns_window(handle, process)? || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
            return Ok(None);
        }
        let Some(owner) = window_owner(hwnd, None).filter(|owner| owner.process == process) else {
            return Ok(None);
        };
        let window = WindowInfo::read(hwnd, owner)?.window;
        if !window.visible
            || window.minimized
            || window.bounds.left >= window.bounds.right
            || window.bounds.top >= window.bounds.bottom
        {
            return Ok(None);
        }
        let mut client = RECT::default();
        checked(
            unsafe { GetClientRect(hwnd, &mut client) },
            "read window client rectangle",
        )?;
        if client.left >= client.right || client.top >= client.bottom {
            return Ok(None);
        }
        let mut cloaked = 0u32;
        let result = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                (&mut cloaked as *mut u32).cast(),
                size_of::<u32>() as u32,
            )
        };
        if result < 0 {
            return Err(LaunchError::System {
                operation: "read window cloak state",
                source: io::Error::from_raw_os_error(result),
            });
        }
        if cloaked != 0
            || window_owner(hwnd, None) != Some(owner)
            || !self.owns_window(handle, process)?
        {
            return Ok(None);
        }
        Ok(Some(window))
    }

    pub fn owns_process(&self, process: ProcessIdentity) -> Result<bool, LaunchError> {
        if self.lifetime.strong_count() == 0 {
            return Ok(false);
        }
        let owned = match &self.scope {
            OwnershipScope::Job(job) => match job.upgrade() {
                Some(job) => job_process_identity(&job, process.pid)? == Some(process),
                None => false,
            },
            OwnershipScope::Adopted { hwnd, .. } => return self.owns_window(*hwnd, process),
        };
        Ok(owned && self.lifetime.strong_count() != 0)
    }

    pub fn owns_window(&self, hwnd: usize, process: ProcessIdentity) -> Result<bool, LaunchError> {
        if self.lifetime.strong_count() == 0 {
            return Ok(false);
        }
        let owned = match &self.scope {
            OwnershipScope::Job(job) => {
                let Some(job) = job.upgrade() else {
                    return Ok(false);
                };
                window_owner(hwnd as HWND, Some(&job)).is_some_and(|owner| owner.process == process)
            }
            OwnershipScope::Adopted {
                hwnd: adopted,
                owner,
            } => {
                hwnd == *adopted
                    && owner.process == process
                    && unsafe { GetAncestor(hwnd as HWND, GA_ROOT) } == hwnd as HWND
                    && window_owner(hwnd as HWND, None) == Some(*owner)
            }
        };
        Ok(owned && self.lifetime.strong_count() != 0)
    }
}

struct WindowInfo {
    window: Window,
    owner: WindowOwner,
    ex_style: u32,
}

impl WindowInfo {
    fn read(hwnd: HWND, owner: WindowOwner) -> Result<Self, LaunchError> {
        let mut rect = RECT::default();
        checked(
            unsafe { GetWindowRect(hwnd, &mut rect) },
            "read window rectangle",
        )?;
        let visible = unsafe { IsWindowVisible(hwnd) } != 0;
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        let len = unsafe { GetWindowTextLengthW(hwnd) }.clamp(0, 32767);
        let mut title = vec![0; (len + 1) as usize];
        let count = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), len + 1) }.max(0);
        Ok(Self {
            window: Window {
                hwnd: hwnd as usize,
                pid: owner.process.pid,
                birth: owner.process.created_at,
                title: String::from_utf16_lossy(&title[..count as usize]),
                bounds: rect.into(),
                visible,
                minimized: unsafe { IsIconic(hwnd) } != 0,
            },
            owner,
            ex_style,
        })
    }

    fn verify(&self) -> Result<HWND, LaunchError> {
        let hwnd = self.window.hwnd as HWND;
        if window_owner(hwnd, None) != Some(self.owner) {
            return Err(LaunchError::Refused(
                "the window no longer belongs to this process",
            ));
        }
        Ok(hwnd)
    }
}

fn eligible(hwnd: HWND) -> bool {
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0
        || rect.left >= rect.right
        || rect.top >= rect.bottom
    {
        return false;
    }
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    style & WS_CHILD == 0
        && (style & (WS_CAPTION | WS_THICKFRAME | WS_VISIBLE) != 0
            || ex_style & WS_EX_APPWINDOW != 0)
}

fn window_handles() -> Result<Vec<usize>, LaunchError> {
    let mut handles: Vec<usize> = Vec::new();
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
        let handles = unsafe { &mut *(data as *mut Vec<usize>) };
        handles.push(hwnd as usize);
        1
    }
    checked(
        unsafe { EnumWindows(Some(collect), (&mut handles as *mut Vec<usize>) as isize) },
        "enumerate desktop windows",
    )?;
    Ok(handles)
}

/// Filter stale identities and order top-level windows from front to back across apps.
pub fn order_windows(windows: &mut Vec<Window>) -> Result<(), LaunchError> {
    if windows.is_empty() {
        return Ok(());
    }
    let mut candidates: HashSet<_> = windows.iter().map(|window| window.hwnd).collect();
    let mut visited = HashSet::new();
    let mut ranks = HashMap::new();
    let mut hwnd = unsafe { GetTopWindow(null_mut()) };
    while !hwnd.is_null() && !candidates.is_empty() {
        let handle = hwnd as usize;
        if !visited.insert(handle) {
            return Err(LaunchError::Refused(
                "the desktop window order changed during enumeration",
            ));
        }
        if candidates.remove(&handle) {
            ranks.insert(handle, ranks.len());
        }
        hwnd = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
    }

    windows.retain(|window| {
        ranks.contains_key(&window.hwnd)
            && window_owner(window.hwnd as HWND, None).is_some_and(|owner| {
                owner.process.pid == window.pid && owner.process.created_at == window.birth
            })
    });
    windows.sort_by_key(|window| ranks[&window.hwnd]);
    Ok(())
}

fn enumerate(job: &Handle) -> Result<Vec<WindowInfo>, LaunchError> {
    let mut windows = Vec::new();
    for handle in window_handles()? {
        let hwnd = handle as HWND;
        if let Some(owner) = window_owner(hwnd, Some(job))
            && eligible(hwnd)
        {
            match WindowInfo::read(hwnd, owner) {
                Ok(window) if window_owner(hwnd, Some(job)) == Some(owner) => windows.push(window),
                Err(error) if window_owner(hwnd, Some(job)) == Some(owner) => return Err(error),
                _ => {}
            }
        }
    }
    Ok(windows)
}

pub fn job_windows(job: &Handle) -> Result<Vec<Window>, LaunchError> {
    Ok(enumerate(job)?
        .into_iter()
        .filter(|info| info.window.visible)
        .map(|info| info.window)
        .collect())
}

fn require_job_window(job: &Handle, handle: usize) -> Result<HWND, LaunchError> {
    let hwnd = handle as HWND;
    if window_owner(hwnd, Some(job)).is_none()
        || !eligible(hwnd)
        || unsafe { IsWindowVisible(hwnd) } == 0
    {
        return Err(LaunchError::Refused("window is not in this launch job"));
    }
    Ok(hwnd)
}

pub fn close_job_window(job: &Handle, handle: usize) -> Result<(), LaunchError> {
    let hwnd = require_job_window(job, handle)?;
    checked(
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) },
        "request window close",
    )
}

pub fn raise_job_window(job: &Handle, handle: usize) -> Result<(), LaunchError> {
    let hwnd = require_job_window(job, handle)?;
    checked(
        unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER,
            )
        },
        "raise window",
    )
}

pub fn resize_job_window(
    job: &Handle,
    handle: usize,
    width: i32,
    height: i32,
    monitor: Monitor,
) -> Result<(), LaunchError> {
    let hwnd = require_job_window(job, handle)?;
    let owner = window_owner(hwnd, Some(job)).ok_or(LaunchError::Refused(
        "window is no longer in this launch job",
    ))?;
    let info = WindowInfo::read(hwnd, owner)?;
    resize_window(&info, width, height, monitor)
}

fn resize_window(
    info: &WindowInfo,
    width: i32,
    height: i32,
    monitor: Monitor,
) -> Result<(), LaunchError> {
    if width <= 0 || height <= 0 || width > monitor.width() || height > monitor.height() {
        return Err(LaunchError::Invalid(
            "invalid window dimensions for the hidden monitor".into(),
        ));
    }
    let monitor_identity = validate_monitor(monitor, false)?;
    let mut bounds = info.window.bounds;
    bounds.right = bounds.left.saturating_add(width);
    bounds.bottom = bounds.top.saturating_add(height);
    if validate_monitor(monitor, false)? != monitor_identity {
        return Err(LaunchError::Refused(
            "the hidden monitor changed before resizing the window",
        ));
    }
    change_window(info, info.ex_style, fit(bounds, monitor, false), 0)
}

fn write_style(hwnd: HWND, style: u32) -> Result<(), LaunchError> {
    unsafe { SetLastError(0) };
    let old = unsafe { SetWindowLongW(hwnd, GWL_EXSTYLE, style as i32) };
    if old == 0 && unsafe { GetLastError() } != 0 {
        return Err(system("update window styles"));
    }
    Ok(())
}

fn set_style(info: &WindowInfo, style: u32) -> Result<(), LaunchError> {
    let handle = info.window.hwnd;
    let owner = info.owner;
    let previous = info.ex_style;
    let (complete, result) = std::sync::mpsc::sync_channel(0);
    std::thread::Builder::new()
        .name("backstage-window-style".into())
        .spawn(move || {
            let hwnd = handle as HWND;
            let change = (|| {
                if window_owner(hwnd, None) != Some(owner) {
                    return Err(LaunchError::Refused(
                        "the window no longer belongs to this process",
                    ));
                }
                confirm_responsive(hwnd)?;
                write_style(hwnd, style)
            })();
            let wrote = change.is_ok();
            if complete.send(change).is_err() && wrote && window_owner(hwnd, None) == Some(owner) {
                // A stalled GUI can return after the caller lost its deadline. Restore
                // only the exact style this operation wrote to the same window.
                let current = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
                if current == style {
                    let _ = write_style(hwnd, previous);
                }
            }
        })
        .map_err(|source| LaunchError::System {
            operation: "start window style update",
            source,
        })?;
    result
        .recv_timeout(Duration::from_millis(250))
        .map_err(|_| LaunchError::Refused("window did not confirm its new style"))?
}

fn move_window(info: &WindowInfo, bounds: Monitor, extra: u32) -> Result<(), LaunchError> {
    let hwnd = info.verify()?;
    let flags = SWP_ASYNCWINDOWPOS
        | SWP_NOZORDER
        | SWP_NOOWNERZORDER
        | SWP_NOACTIVATE
        | SWP_FRAMECHANGED
        | extra;
    checked(
        unsafe {
            SetWindowPos(
                hwnd,
                null_mut(),
                bounds.left,
                bounds.top,
                bounds.width(),
                bounds.height(),
                flags,
            )
        },
        "queue window placement",
    )?;
    let visible = if extra & SWP_SHOWWINDOW != 0 {
        true
    } else if extra & SWP_HIDEWINDOW != 0 {
        false
    } else {
        info.window.visible
    };
    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        info.verify()?;
        let mut current = RECT::default();
        checked(
            unsafe { GetWindowRect(hwnd, &mut current) },
            "verify window placement",
        )?;
        if Monitor::from(current) == bounds && (unsafe { IsWindowVisible(hwnd) } != 0) == visible {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(LaunchError::Refused(
                "window did not confirm its new position",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn confirm_responsive(hwnd: HWND) -> Result<(), LaunchError> {
    let mut result = 0;
    if unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            0,
            0,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            150,
            &mut result,
        )
    } == 0
    {
        return Err(LaunchError::Refused(
            "window stopped responding before placement",
        ));
    }
    Ok(())
}

fn fit(bounds: Monitor, target: Monitor, reposition: bool) -> Monitor {
    let width = bounds.width().min(target.width());
    let height = bounds.height().min(target.height());
    let left = if reposition {
        target.left
    } else {
        bounds.left.clamp(target.left, target.right - width)
    };
    let top = if reposition {
        target.top
    } else {
        bounds.top.clamp(target.top, target.bottom - height)
    };
    Monitor {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

fn intersects(a: Monitor, b: Monitor) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

fn managed_style(original: u32, taskbar: bool) -> u32 {
    if taskbar {
        original | WS_EX_NOACTIVATE
    } else {
        (original & !WS_EX_APPWINDOW) | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
    }
}

fn change_window(
    info: &WindowInfo,
    style: u32,
    bounds: Monitor,
    flags: u32,
) -> Result<(), LaunchError> {
    if style != info.ex_style {
        set_style(info, style)?;
    }
    if let Err(error) = move_window(info, bounds, flags) {
        let rollback = (|| {
            let current = WindowInfo::read(info.verify()?, info.owner)?;
            if current.ex_style != info.ex_style {
                set_style(&current, info.ex_style)?;
            }
            let visibility = if info.window.visible {
                SWP_SHOWWINDOW
            } else {
                SWP_HIDEWINDOW
            };
            move_window(&current, info.window.bounds, visibility)
        })();
        return Err(match rollback {
            Ok(()) => error,
            Err(rollback) => rollback_error(error, rollback),
        });
    }
    Ok(())
}

pub fn foreground_window() -> Option<usize> {
    let hwnd = unsafe { GetForegroundWindow() };
    (!hwnd.is_null()).then_some(hwnd as usize)
}

pub struct AdoptedWindow {
    original: WindowInfo,
    ownership_lifetime: Arc<()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WindowRestore {
    pub hwnd: usize,
    pub process: ProcessIdentity,
    pub thread: u32,
    pub bounds: Monitor,
    pub ex_style: u32,
}

fn restore_owner_matches(hwnd: HWND, owner: WindowOwner) -> Result<bool, LaunchError> {
    let same_thread = || {
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        thread == owner.thread && thread != 0 && pid == owner.process.pid
    };
    if !same_thread() {
        return Ok(false);
    }
    let process = match query_process(owner.process.pid) {
        Ok(process) => process,
        Err(_) if !same_thread() => return Ok(false),
        Err(failure) => return Err(failure),
    };
    Ok(process_identity(process.raw(), owner.process.pid)? == owner.process && same_thread())
}

impl WindowRestore {
    /// Restore only the window and owner recorded before sending it backstage.
    pub fn restore(self) -> Result<(), LaunchError> {
        let hwnd = self.hwnd as HWND;
        let owner = WindowOwner {
            process: self.process,
            thread: self.thread,
        };
        if window_owner(hwnd, None) != Some(owner) {
            return Err(LaunchError::Refused(
                "the window no longer belongs to this process",
            ));
        }
        let current = WindowInfo::read(hwnd, owner)?;
        let style = (current.ex_style & !EX_STYLE_MASK) | (self.ex_style & EX_STYLE_MASK);
        change_window(&current, style, self.bounds, 0)
    }

    /// Compare each effect independently so a later user edit survives recovery.
    pub fn restore_if_owned(self, written: Self) -> Result<(), LaunchError> {
        let hwnd = self.hwnd as HWND;
        let owner = WindowOwner {
            process: self.process,
            thread: self.thread,
        };
        if !restore_owner_matches(hwnd, owner)? {
            return Ok(());
        }
        let current = WindowInfo::read(hwnd, owner)?;
        let style = if (current.ex_style & EX_STYLE_MASK) == (written.ex_style & EX_STYLE_MASK) {
            (current.ex_style & !EX_STYLE_MASK) | (self.ex_style & EX_STYLE_MASK)
        } else {
            current.ex_style
        };
        let bounds = if current.window.bounds == written.bounds {
            self.bounds
        } else {
            current.window.bounds
        };
        if bounds != current.window.bounds {
            return change_window(&current, style, bounds, 0);
        }
        if style != current.ex_style {
            set_style(&current, style)?;
            let hwnd = current.verify()?;
            checked(
                unsafe {
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        0,
                        0,
                        0,
                        0,
                        SWP_ASYNCWINDOWPOS
                            | SWP_NOZORDER
                            | SWP_NOOWNERZORDER
                            | SWP_NOACTIVATE
                            | SWP_NOMOVE
                            | SWP_NOSIZE
                            | SWP_FRAMECHANGED,
                    )
                },
                "refresh restored window styles",
            )?;
        }
        Ok(())
    }

    pub fn show_if_hidden(self) -> Result<(), LaunchError> {
        let hwnd = self.hwnd as HWND;
        let owner = WindowOwner {
            process: self.process,
            thread: self.thread,
        };
        if restore_owner_matches(hwnd, owner)? && unsafe { IsWindowVisible(hwnd) } == 0 {
            change_visibility(hwnd, owner, true)?;
        }
        Ok(())
    }
}

impl AdoptedWindow {
    pub fn adopt(handle: usize, destination: Monitor, taskbar: bool) -> Result<Self, LaunchError> {
        let window = Self::prepare(handle)?;
        window.send(destination, taskbar)?;
        Ok(window)
    }

    /// Capture restoration data before moving the window so the caller can journal it.
    pub fn prepare(handle: usize) -> Result<Self, LaunchError> {
        let hwnd = handle as HWND;
        let owner =
            window_owner(hwnd, None).ok_or(LaunchError::Refused("window owner is unavailable"))?;
        let original = WindowInfo::read(hwnd, owner)?;
        let process = Handle::new(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, owner.process.pid) },
            "open window owner",
        )?;
        if privileged(process.raw())? {
            return Err(LaunchError::Refused(
                "elevated or UIAccess windows cannot be sent backstage",
            ));
        }
        if !original.window.visible
            || !eligible(hwnd)
            || unsafe { IsIconic(hwnd) | IsZoomed(hwnd) } != 0
        {
            return Err(LaunchError::Refused(
                "send requires a visible, restored top-level window",
            ));
        }
        Ok(Self {
            original,
            ownership_lifetime: Arc::new(()),
        })
    }

    pub fn journal_record(&self) -> WindowRestore {
        WindowRestore {
            hwnd: self.original.window.hwnd,
            process: self.original.owner.process,
            thread: self.original.owner.thread,
            bounds: self.original.window.bounds,
            ex_style: self.original.ex_style,
        }
    }

    pub fn planned_send(&self, destination: Monitor, taskbar: bool) -> WindowRestore {
        let mut record = self.journal_record();
        record.bounds = fit(record.bounds, destination, true);
        record.ex_style = managed_style(record.ex_style, taskbar);
        record
    }

    pub fn current_record(&self) -> Result<WindowRestore, LaunchError> {
        let current = WindowInfo::read(self.original.verify()?, self.original.owner)?;
        Ok(WindowRestore {
            bounds: current.window.bounds,
            ex_style: current.ex_style,
            ..self.journal_record()
        })
    }

    pub fn send(&self, destination: Monitor, taskbar: bool) -> Result<(), LaunchError> {
        let monitor = validate_monitor(destination, false)?;
        let current = WindowInfo::read(self.original.verify()?, self.original.owner)?;
        if current.window.bounds != self.original.window.bounds
            || current.ex_style != self.original.ex_style
            || !current.window.visible
            || unsafe {
                IsIconic(current.window.hwnd as HWND) | IsZoomed(current.window.hwnd as HWND)
            } != 0
        {
            return Err(LaunchError::Refused(
                "the window changed after its placement was recorded",
            ));
        }
        if validate_monitor(destination, false)? != monitor {
            return Err(LaunchError::Refused(
                "the hidden monitor changed before send",
            ));
        }
        change_window(
            &current,
            managed_style(current.ex_style, taskbar),
            fit(current.window.bounds, destination, true),
            0,
        )
    }

    pub fn identity(&self) -> ProcessIdentity {
        self.original.owner.process
    }

    pub fn ownership(&self) -> AppOwnership {
        AppOwnership {
            scope: OwnershipScope::Adopted {
                hwnd: self.original.window.hwnd,
                owner: self.original.owner,
            },
            lifetime: Arc::downgrade(&self.ownership_lifetime),
        }
    }

    pub fn is_live(&self) -> Result<bool, LaunchError> {
        let hwnd = self.original.window.hwnd as HWND;
        let mut pid = 0;
        let owner = self.original.owner;
        if unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } != owner.thread
            || pid != owner.process.pid
        {
            return Ok(false);
        }
        let process = Handle::new(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) },
            "verify user window process",
        )?;
        Ok(process_identity(process.raw(), pid)? == owner.process)
    }

    pub fn window(&self) -> Result<Window, LaunchError> {
        Ok(WindowInfo::read(self.original.verify()?, self.original.owner)?.window)
    }

    pub fn move_to(&self, destination: Monitor) -> Result<(), LaunchError> {
        let monitor = validate_monitor(destination, false)?;
        let current = WindowInfo::read(self.original.verify()?, self.original.owner)?;
        if validate_monitor(destination, false)? != monitor {
            return Err(LaunchError::Refused(
                "the hidden monitor changed before moving the window",
            ));
        }
        change_window(
            &current,
            current.ex_style,
            fit(current.window.bounds, destination, true),
            0,
        )
    }

    pub fn resize(&self, width: i32, height: i32, monitor: Monitor) -> Result<(), LaunchError> {
        let current = WindowInfo::read(self.original.verify()?, self.original.owner)?;
        resize_window(&current, width, height, monitor)
    }

    pub fn restore(&self) -> Result<(), LaunchError> {
        self.journal_record().restore()
    }

    pub fn set_visible(&self, visible: bool) -> Result<(), LaunchError> {
        let hwnd = self.original.verify()?;
        change_visibility(hwnd, self.original.owner, visible)
    }

    pub fn quit(&self) -> Result<(), LaunchError> {
        checked(
            unsafe { PostMessageW(self.original.verify()?, WM_CLOSE, 0, 0) },
            "close user window",
        )
    }
}

fn change_visibility(hwnd: HWND, owner: WindowOwner, visible: bool) -> Result<(), LaunchError> {
    if (unsafe { IsWindowVisible(hwnd) } != 0) == visible {
        return Ok(());
    }
    checked(
        unsafe { ShowWindowAsync(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) },
        "queue window visibility change",
    )?;
    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        if window_owner(hwnd, None) != Some(owner) {
            return Err(LaunchError::Refused(
                "the window no longer belongs to this process",
            ));
        }
        if (unsafe { IsWindowVisible(hwnd) } != 0) == visible {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(LaunchError::Refused(
                "window did not confirm its new visibility",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

thread_local! {
    static WINDOW_EVENT: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "system" fn window_event(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if !hwnd.is_null() && object == OBJID_WINDOW && child == 0 {
        WINDOW_EVENT.set(true);
    }
}

pub struct Tracker {
    state: Arc<Mutex<Tracking>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    deferred_reveal: Arc<OnceLock<Box<DeferredRevealAuthority>>>,
}

type DeferredRevealAuthority = dyn Fn(Monitor) -> bool + Send + Sync;

impl Tracker {
    pub fn start(
        job: Arc<Handle>,
        monitor: Monitor,
        monitor_identity: MonitorIdentity,
        taskbar: bool,
        permit_reveal: Arc<AtomicBool>,
    ) -> Result<Self, LaunchError> {
        let state = Arc::new(Mutex::new(Tracking {
            monitor,
            monitor_identity,
            originals: HashMap::new(),
            hidden: None,
            seen: HashSet::new(),
            active: true,
            has_window: false,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_state = state.clone();
        let thread_stop = stop.clone();
        let deferred_reveal = Arc::new(OnceLock::<Box<DeferredRevealAuthority>>::new());
        let thread_reveal = deferred_reveal.clone();
        let (ready, setup) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("backstage-window-tracker".into())
            .spawn(move || {
                if unsafe {
                    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                }
                .is_null()
                {
                    let _ = ready.send(Err(system("set window tracking DPI context")));
                    return;
                }
                let mut message = MSG::default();
                unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE) };
                let hook = unsafe {
                    SetWinEventHook(
                        EVENT_OBJECT_CREATE,
                        EVENT_OBJECT_LOCATIONCHANGE,
                        null_mut(),
                        Some(window_event),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                    )
                };
                if hook.is_null() {
                    let _ = ready.send(Err(system("install window tracking hook")));
                    return;
                }
                let _ = ready.send(Ok(()));
                let mut next_scan = Instant::now();
                while !thread_stop.load(Ordering::Acquire) {
                    for _ in 0..128 {
                        if unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } == 0 {
                            break;
                        }
                        unsafe { DispatchMessageW(&message) };
                    }
                    if WINDOW_EVENT.replace(false) || Instant::now() >= next_scan {
                        let Ok(mut tracking) = thread_state.lock() else {
                            break;
                        };
                        if tracking.active
                            && permit_reveal.load(Ordering::Acquire)
                            && let Err(error) = tracking.scan(
                                &job,
                                taskbar,
                                Reveal::Deferred(thread_reveal.get().map(Box::as_ref)),
                            )
                        {
                            // The process tree must not continue when even hiding it has failed.
                            tracking.active = false;
                            tracking.has_window = false;
                            unsafe { TerminateJobObject(job.raw(), 1) };
                            eprintln!("backstage window tracking: {error}");
                        }
                        next_scan = Instant::now() + Duration::from_millis(35);
                    }
                    std::thread::park_timeout(Duration::from_millis(8));
                }
                unsafe { UnhookWinEvent(hook) };
            })
            .map_err(|source| LaunchError::System {
                operation: "start window tracking thread",
                source,
            })?;
        let tracker = Self {
            state,
            stop,
            thread: Some(thread),
            deferred_reveal,
        };
        setup
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| LaunchError::Invalid("window tracker stopped during setup".into()))??;
        Ok(tracker)
    }

    pub fn has_window(&self) -> Result<bool, LaunchError> {
        Ok(self.lock()?.has_window)
    }

    pub(super) fn authorize_deferred_reveal(
        &self,
        authority: impl Fn(Monitor) -> bool + Send + Sync + 'static,
    ) {
        let _ = self.deferred_reveal.set(Box::new(authority));
    }

    pub(super) fn place_startup(
        &self,
        job: &Handle,
        taskbar: bool,
        may_reveal: bool,
        verify: &dyn Fn() -> Result<(), LaunchError>,
    ) -> Result<(), LaunchError> {
        let mut tracking = self.lock()?;
        verify()?;
        tracking.scan(job, taskbar, Reveal::Startup { may_reveal, verify })
    }

    pub fn lock(&self) -> Result<MutexGuard<'_, Tracking>, LaunchError> {
        self.state
            .lock()
            .map_err(|_| LaunchError::Invalid("window tracker state is unavailable".into()))
    }

    pub fn stop(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.stop.store(true, Ordering::Release);
            thread.thread().unpark();
            let deadline = Instant::now() + Duration::from_millis(500);
            while !thread.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

impl Drop for Tracker {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct Tracking {
    monitor: Monitor,
    monitor_identity: MonitorIdentity,
    originals: HashMap<usize, StyleWrite>,
    hidden: Option<HashMap<usize, WindowOwner>>,
    seen: HashSet<(u32, u64)>,
    active: bool,
    has_window: bool,
}

struct StyleWrite {
    owner: WindowOwner,
    before: u32,
    written: u32,
    bits: u32,
}

impl StyleWrite {
    fn record(&mut self, before: u32, written: u32) {
        let touched = before ^ written;
        self.before = (self.before & !touched) | (before & touched);
        self.written = (self.written & !touched) | (written & touched);
        self.bits |= touched;
    }

    fn restore(&self, current: u32) -> u32 {
        let owned = self.bits & !(current ^ self.written);
        (current & !owned) | (self.before & owned)
    }
}

enum Reveal<'a> {
    Startup {
        may_reveal: bool,
        verify: &'a dyn Fn() -> Result<(), LaunchError>,
    },
    Deferred(Option<&'a DeferredRevealAuthority>),
}

impl Reveal<'_> {
    fn verify_startup(&self) -> Result<(), LaunchError> {
        if let Self::Startup { verify, .. } = self {
            verify()?;
        }
        Ok(())
    }

    fn allowed(&self, monitor: Monitor) -> Result<bool, LaunchError> {
        match self {
            Self::Startup { may_reveal, verify } => {
                verify()?;
                Ok(*may_reveal)
            }
            Self::Deferred(authority) => Ok(authority.is_some_and(|check| check(monitor))),
        }
    }

    fn may_reveal(
        &self,
        first: bool,
        window: &Window,
        monitor: Monitor,
    ) -> Result<bool, LaunchError> {
        if first && !window.visible && !window.title.is_empty() {
            self.allowed(monitor)
        } else {
            Ok(false)
        }
    }
}

impl Tracking {
    fn scan(
        &mut self,
        job: &Handle,
        taskbar: bool,
        permission: Reveal<'_>,
    ) -> Result<(), LaunchError> {
        let monitor = self.monitor;
        if self.hidden.is_some()
            || validate_monitor(monitor, false).ok() != Some(self.monitor_identity)
        {
            return self.hide(job);
        }
        let windows = enumerate(job)?;
        self.originals.retain(|handle, original| {
            window_owner(*handle as HWND, Some(job)) == Some(original.owner)
        });
        self.has_window = false;
        for info in windows {
            let handle = info.window.hwnd;
            let process = (info.window.pid, info.window.birth);
            let first = !self.seen.contains(&process);
            let reveal = permission.may_reveal(first, &info.window, monitor)?;
            if !info.window.visible && !reveal {
                continue;
            }
            if unsafe { IsIconic(handle as HWND) } != 0 {
                self.has_window = true;
                self.seen.insert(process);
                continue;
            }
            let bounds = fit(
                info.window.bounds,
                monitor,
                !intersects(info.window.bounds, monitor),
            );
            let style = managed_style(info.ex_style, taskbar);
            let placement = (|| {
                permission.verify_startup()?;
                if bounds != info.window.bounds || style != info.ex_style {
                    // Apply the managed position and style while the first window
                    // is still hidden. Revalidate again at the separate reveal.
                    change_window(&info, style, bounds, 0)?;
                }
                Ok::<_, LaunchError>(())
            })();
            if let Err(error) = placement {
                if window_owner(handle as HWND, Some(job)) != Some(info.owner) {
                    continue;
                }
                return Err(error);
            }
            if style != info.ex_style {
                self.originals
                    .entry(handle)
                    .or_insert(StyleWrite {
                        owner: info.owner,
                        before: 0,
                        written: 0,
                        bits: 0,
                    })
                    .record(info.ex_style, style);
            }
            if reveal {
                match self.reveal_window(job, &info, bounds, &permission) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(_) if window_owner(handle as HWND, Some(job)) != Some(info.owner) => {
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            self.has_window = true;
            self.seen.insert(process);
        }
        Ok(())
    }

    fn reveal_window(
        &self,
        job: &Handle,
        window: &WindowInfo,
        bounds: Monitor,
        permission: &Reveal<'_>,
    ) -> Result<bool, LaunchError> {
        let hwnd = window.verify()?;
        let process = window.owner.process;
        if job_process_identity(job, process.pid)? != Some(process)
            || window_owner(hwnd, Some(job)) != Some(window.owner)
        {
            return Ok(false);
        }
        let positioned = WindowInfo::read(hwnd, window.owner)?;
        if positioned.window.bounds != bounds
            || validate_monitor(self.monitor, false)? != self.monitor_identity
        {
            return Err(LaunchError::Refused(
                "the hidden window changed before reveal",
            ));
        }
        if !positioned.window.visible {
            // Recheck the authority after the hidden move and native reads,
            // immediately before asking the window's thread to reveal it.
            if !permission.allowed(self.monitor)? {
                return Ok(false);
            }
            move_window(&positioned, bounds, SWP_SHOWWINDOW)?;
        }
        Ok(true)
    }

    pub fn release(&mut self, job: &Handle, destination: Monitor) -> Result<(), LaunchError> {
        self.place_windows(job, destination, true, true)?;
        self.active = false;
        Ok(())
    }

    pub fn monitor(&self) -> Monitor {
        self.monitor
    }

    pub fn hide(&mut self, job: &Handle) -> Result<(), LaunchError> {
        let mut hidden = self.hidden.take().unwrap_or_default();
        let result = self.change_visibility(job, &mut hidden);
        self.hidden = Some(hidden);
        self.has_window = false;
        result
    }

    fn change_visibility(
        &self,
        job: &Handle,
        hidden: &mut HashMap<usize, WindowOwner>,
    ) -> Result<(), LaunchError> {
        let visible = window_handles()?.into_iter().filter_map(|handle| {
            let hwnd = handle as HWND;
            let owner = window_owner(hwnd, Some(job))?;
            (unsafe { IsWindowVisible(hwnd) } != 0 && eligible(hwnd)).then_some((handle, owner))
        });
        let result = hide_visible_windows(hidden, visible, |handle, owner| {
            let hwnd = handle as HWND;
            if window_owner(hwnd, Some(job)) != Some(owner) {
                return Ok(());
            }
            match change_visibility(hwnd, owner, false) {
                Err(error) if window_owner(hwnd, Some(job)) == Some(owner) => Err(error),
                _ => Ok(()),
            }
        });
        hidden.retain(|handle, owner| window_owner(*handle as HWND, Some(job)) == Some(*owner));
        result
    }

    pub fn paused(&self) -> bool {
        self.hidden.is_some()
    }

    pub fn resume(
        &mut self,
        job: &Handle,
        destination: Monitor,
        identity: MonitorIdentity,
    ) -> Result<(), LaunchError> {
        self.place_windows(job, destination, false, true)?;
        self.monitor = destination;
        self.monitor_identity = identity;
        self.hidden = None;
        Ok(())
    }

    pub fn rehome(
        &mut self,
        job: &Handle,
        destination: Monitor,
        identity: MonitorIdentity,
    ) -> Result<(), LaunchError> {
        self.place_windows(job, destination, false, false)?;
        self.monitor = destination;
        self.monitor_identity = identity;
        Ok(())
    }

    fn place_windows(
        &self,
        job: &Handle,
        destination: Monitor,
        release: bool,
        reveal: bool,
    ) -> Result<(), LaunchError> {
        let mut changed = Vec::<WindowInfo>::new();
        for info in enumerate(job)? {
            let was_hidden = self
                .hidden
                .as_ref()
                .and_then(|hidden| hidden.get(&info.window.hwnd))
                == Some(&info.owner);
            if !info.window.visible && !was_hidden {
                continue;
            }
            let style = if release {
                self.originals
                    .get(&info.window.hwnd)
                    .filter(|saved| saved.owner == info.owner)
                    .map_or(info.ex_style, |saved| saved.restore(info.ex_style))
            } else {
                info.ex_style
            };
            let bounds = fit(
                info.window.bounds,
                destination,
                !intersects(info.window.bounds, destination),
            );
            let flags = if was_hidden && reveal {
                SWP_SHOWWINDOW
            } else {
                0
            };
            if let Err(error) = change_window(&info, style, bounds, flags) {
                if window_owner(info.window.hwnd as HWND, Some(job)) != Some(info.owner) {
                    continue;
                }
                return Err(restore_windows(error, changed));
            }
            changed.push(info);
        }
        Ok(())
    }
}

fn hide_visible_windows(
    hidden: &mut HashMap<usize, WindowOwner>,
    visible: impl Iterator<Item = (usize, WindowOwner)>,
    mut hide: impl FnMut(usize, WindowOwner) -> Result<(), LaunchError>,
) -> Result<(), LaunchError> {
    visible
        .map(|(handle, owner)| {
            // A queued hide can finish after the timeout. Remember its owner for resume.
            hidden.insert(handle, owner);
            hide(handle, owner)
        })
        .fold(Ok(()), Result::and)
}

fn restore_windows(mut error: LaunchError, changed: Vec<WindowInfo>) -> LaunchError {
    for previous in changed.into_iter().rev() {
        let restore = (|| {
            let current = WindowInfo::read(previous.verify()?, previous.owner)?;
            let flags = if previous.window.visible {
                SWP_SHOWWINDOW
            } else {
                SWP_HIDEWINDOW
            };
            change_window(&current, previous.ex_style, previous.window.bounds, flags)
        })();
        if let Err(rollback) = restore {
            error = rollback_error(error, rollback);
        }
    }
    error
}

#[cfg(test)]
#[test]
fn tracker_restores_only_style_bits_it_wrote() {
    let owner = WindowOwner {
        process: ProcessIdentity {
            pid: 5,
            created_at: 7,
        },
        thread: 9,
    };
    let mut style = StyleWrite {
        owner,
        before: 0,
        written: 0,
        bits: 0,
    };
    style.record(WS_EX_NOACTIVATE, WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW);
    let after_hook_release_and_user_edit = WS_EX_TOOLWINDOW | WS_EX_APPWINDOW;
    assert_eq!(
        style.restore(after_hook_release_and_user_edit),
        WS_EX_APPWINDOW
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suspend_keeps_successful_window_hides_when_another_window_fails() {
        let owner = WindowOwner {
            process: ProcessIdentity {
                pid: 1,
                created_at: 2,
            },
            thread: 3,
        };
        let mut hidden = HashMap::new();
        let mut visible = [true; 3];
        let mut attempted = Vec::new();

        let failure = hide_visible_windows(
            &mut hidden,
            [1, 2, 3].into_iter().map(|handle| (handle, owner)),
            |handle, _| {
                attempted.push(handle);
                if handle == 2 {
                    return Err(LaunchError::Refused(
                        "window did not confirm its new visibility",
                    ));
                }
                visible[handle - 1] = false;
                Ok(())
            },
        );
        assert!(failure.is_err());
        assert_eq!(attempted, [1, 2, 3]);
        assert_eq!(visible, [false, true, false]);
        assert!(hidden == HashMap::from([(1, owner), (2, owner), (3, owner)]));

        let remaining = [1, 2, 3]
            .into_iter()
            .filter(|handle| visible[handle - 1])
            .map(|handle| (handle, owner))
            .collect::<Vec<_>>();
        attempted.clear();
        hide_visible_windows(&mut hidden, remaining.into_iter(), |handle, _| {
            attempted.push(handle);
            visible[handle - 1] = false;
            Ok(())
        })
        .unwrap();
        assert_eq!(attempted, [2]);
        assert_eq!(visible, [false; 3]);
        assert_eq!(hidden.len(), 3);
    }
}
