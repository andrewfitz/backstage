use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::mem::size_of;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{
    GetLastError, HWND, LPARAM, LRESULT, RECT, SetLastError, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromRect,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Shell::{
    DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CBT_CREATEWNDW, CW_USEDEFAULT, CallNextHookEx, GWL_EXSTYLE, GetWindowLongW, GetWindowRect,
    HCBT_ACTIVATE, HCBT_CREATEWND, HHOOK, HWND_MESSAGE, IsIconic, MONITORINFOF_PRIMARY,
    STYLESTRUCT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowLongW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_CBT, WINDOWPOS, WM_NCCREATE, WM_NCDESTROY, WM_STYLECHANGED,
    WM_WINDOWPOSCHANGING, WS_CHILD, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

use crate::wire::Bounds;

const SUBCLASS_ID: usize = 1;
const POLICY_STYLE_BITS: u32 = WS_EX_NOACTIVATE | WS_EX_APPWINDOW | WS_EX_TOOLWINDOW;

struct State {
    hook: HHOOK,
    rect: RECT,
    show_in_taskbar: bool,
    windows: HashMap<HWND, StyleChange>,
}

#[derive(Clone, Copy, Default)]
struct StyleChange {
    original: u32,
    applied: u32,
    owned_bits: u32,
    expecting_write: bool,
    unattributed_write: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    // Reject lifecycle calls made synchronously from a window procedure while we
    // are creating, dispatching, or releasing one of its windows.
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

struct BusyGuard(bool);

impl BusyGuard {
    fn enter() -> Self {
        Self(BUSY.replace(true))
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.set(self.0);
    }
}

pub(crate) fn start(bounds: Bounds, show_in_taskbar: bool) -> Result<(), ()> {
    if BUSY.get() || STATE.with(|state| state.borrow().is_some()) {
        return Err(());
    }
    let _busy = BusyGuard::enter();
    let rect = RECT {
        left: bounds.left,
        top: bounds.top,
        right: bounds.right,
        bottom: bounds.bottom,
    };
    if !is_exact_secondary_monitor(&rect) {
        return Err(());
    }

    // Current thread, current process. No module is required for this hook.
    let hook =
        unsafe { SetWindowsHookExW(WH_CBT, Some(cbt_hook), null_mut(), GetCurrentThreadId()) };
    if hook.is_null() {
        return Err(());
    }
    STATE.replace(Some(State {
        hook,
        rect,
        show_in_taskbar,
        windows: HashMap::new(),
    }));
    Ok(())
}

pub(crate) fn release() -> Result<(), ()> {
    if BUSY.get() {
        return Err(());
    }
    let _busy = BusyGuard::enter();
    let mut state = STATE.take().ok_or(())?;
    if !state.hook.is_null() && unsafe { UnhookWindowsHookEx(state.hook) } == 0 {
        STATE.set(Some(state));
        return Err(());
    }
    state.hook = null_mut();

    let mut failed = false;
    state.windows.retain(|&hwnd, change| {
        if !has_subclass(hwnd) {
            return false;
        }
        // Remove the subclass before restoring styles, so cleanup messages
        // cannot reapply policy or overwrite application-owned changes.
        if unsafe { RemoveWindowSubclass(hwnd, Some(window_proc), SUBCLASS_ID) } == 0 {
            failed = true;
            return true;
        }
        failed |= restore_style(hwnd, *change).is_err();
        false
    });
    if !state.windows.is_empty() {
        STATE.set(Some(state));
    }
    if failed { Err(()) } else { Ok(()) }
}

fn is_exact_secondary_monitor(rect: &RECT) -> bool {
    if rect
        .right
        .checked_sub(rect.left)
        .is_none_or(|width| width <= 0)
        || rect
            .bottom
            .checked_sub(rect.top)
            .is_none_or(|height| height <= 0)
    {
        return false;
    }
    let monitor = unsafe { MonitorFromRect(rect, MONITOR_DEFAULTTONULL) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    !monitor.is_null()
        && unsafe { GetMonitorInfoW(monitor, &mut info) } != 0
        && info.dwFlags & MONITORINFOF_PRIMARY == 0
        && rect.left == info.rcMonitor.left
        && rect.top == info.rcMonitor.top
        && rect.right == info.rcMonitor.right
        && rect.bottom == info.rcMonitor.bottom
}

unsafe extern "system" fn cbt_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _busy = BusyGuard::enter();
    let result = unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) };
    if result != 0 || code < 0 {
        return result;
    }
    let hwnd = wparam as HWND;
    match code as u32 {
        HCBT_CREATEWND => unsafe { prepare_window(hwnd, lparam) },
        HCBT_ACTIVATE => {
            STATE.with(|state| {
                isize::from(state.borrow().as_ref().is_some_and(|state| {
                    !state.hook.is_null() && state.windows.contains_key(&hwnd)
                }))
            })
        }
        _ => 0,
    }
}

unsafe fn prepare_window(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    let Some(cbt) = (unsafe { (lparam as *const CBT_CREATEWNDW).as_ref() }) else {
        return 0;
    };
    let Some(create) = (unsafe { cbt.lpcs.as_ref() }) else {
        return 0;
    };
    // Copy before installing the subclass. A call into User32 may dispatch
    // messages, so no Rust borrow of its CREATESTRUCT survives that call.
    let (style, parent, x, y, cx, cy) = (
        create.style as u32,
        create.hwndParent,
        create.x,
        create.y,
        create.cx,
        create.cy,
    );
    if style & WS_CHILD != 0 || parent == HWND_MESSAGE {
        return 0;
    }

    let rect = STATE.with(|state| {
        let mut state = state.borrow_mut();
        let Some(state) = state.as_mut().filter(|state| !state.hook.is_null()) else {
            return Ok(None);
        };
        state.windows.try_reserve(1).map_err(|_| ())?;
        state.windows.insert(hwnd, StyleChange::default());
        Ok(Some(state.rect))
    });
    let rect = match rect {
        Ok(Some(rect)) => rect,
        Ok(None) => return 0,
        Err(()) => return 1,
    };
    if !is_exact_secondary_monitor(&rect) {
        forget_window(hwnd);
        return 1;
    }

    let (x, cx) = fit_axis(x, cx, rect.left, rect.right, 800);
    let (y, cy) = fit_axis(y, cy, rect.top, rect.bottom, 600);
    unsafe {
        (*cbt.lpcs).x = x;
        (*cbt.lpcs).y = y;
        (*cbt.lpcs).cx = cx;
        (*cbt.lpcs).cy = cy;
    }
    if unsafe { SetWindowSubclass(hwnd, Some(window_proc), SUBCLASS_ID, 0) } == 0 {
        forget_window(hwnd);
        return 1;
    }
    0
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    let _busy = BusyGuard::enter();
    match message {
        WM_NCCREATE => {
            if apply_style(hwnd).is_err() {
                return 0;
            }
        }
        WM_STYLECHANGED if wparam as i32 == GWL_EXSTYLE => {
            if let Some(style) = unsafe { (lparam as *const STYLESTRUCT).as_ref() } {
                with_style_change(hwnd, |change| {
                    if change.expecting_write
                        && style.styleOld == change.original
                        && style.styleNew & POLICY_STYLE_BITS == change.applied & POLICY_STYLE_BITS
                    {
                        change.expecting_write = false;
                    } else {
                        change.owned_bits &= !(style.styleOld ^ style.styleNew);
                    }
                });
            }
        }
        WM_NCDESTROY => {
            unsafe { RemoveWindowSubclass(hwnd, Some(window_proc), SUBCLASS_ID) };
            forget_window(hwnd);
        }
        _ => {}
    }
    let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    if message == WM_WINDOWPOSCHANGING
        && let Some(position) = unsafe { (lparam as *mut WINDOWPOS).as_mut() }
    {
        clamp_position(hwnd, position);
    }
    result
}

fn has_subclass(hwnd: HWND) -> bool {
    let mut data = 0;
    (unsafe { GetWindowSubclass(hwnd, Some(window_proc), SUBCLASS_ID, &mut data) }) != 0
}

fn forget_window(hwnd: HWND) {
    STATE.with(|state| {
        if let Some(state) = state.borrow_mut().as_mut() {
            state.windows.remove(&hwnd);
        }
    });
}

fn with_style_change(hwnd: HWND, update: impl FnOnce(&mut StyleChange)) {
    STATE.with(|state| {
        if let Some(change) = state
            .borrow_mut()
            .as_mut()
            .and_then(|state| state.windows.get_mut(&hwnd))
        {
            update(change);
        }
    });
}

fn apply_style(hwnd: HWND) -> Result<(), ()> {
    let Some(show_in_taskbar) = STATE.with(|state| {
        state
            .borrow()
            .as_ref()
            .filter(|state| !state.hook.is_null())
            .map(|state| state.show_in_taskbar)
    }) else {
        return Ok(());
    };
    let original = read_style(hwnd)?;
    let taskbar_style = if show_in_taskbar {
        WS_EX_APPWINDOW
    } else {
        WS_EX_TOOLWINDOW
    };
    let applied = (original & !POLICY_STYLE_BITS) | WS_EX_NOACTIVATE | taskbar_style;
    let owned_bits = original ^ applied;
    if owned_bits == 0 {
        return Ok(());
    }
    with_style_change(hwnd, |change| {
        *change = StyleChange {
            original,
            applied,
            owned_bits,
            expecting_write: true,
            unattributed_write: false,
        };
    });
    let result = write_style(hwnd, applied);
    with_style_change(hwnd, |change| {
        if result.is_err() || change.expecting_write {
            // Without our own STYLECHANGED transition we cannot attribute the bits.
            change.owned_bits = 0;
            change.unattributed_write = result.is_ok();
        }
        change.expecting_write = false;
    });
    result?;
    if (read_style(hwnd)? ^ applied) & POLICY_STYLE_BITS != 0 {
        return Err(());
    }
    Ok(())
}

fn restore_style(hwnd: HWND, change: StyleChange) -> Result<(), ()> {
    if change.unattributed_write {
        return Err(());
    }
    if change.owned_bits == 0 {
        return Ok(());
    }
    let current = read_style(hwnd)?;
    // Preserve unrelated bits and any bits the application subsequently changed.
    let unchanged = change.owned_bits & !(current ^ change.applied);
    let restored = (current & !unchanged) | (change.original & unchanged);
    if restored != current {
        write_style(hwnd, restored)?;
        if (read_style(hwnd)? ^ restored) & unchanged != 0 {
            return Err(());
        }
    }
    Ok(())
}

fn read_style(hwnd: HWND) -> Result<u32, ()> {
    unsafe {
        SetLastError(0);
        let value = GetWindowLongW(hwnd, GWL_EXSTYLE);
        if value == 0 && GetLastError() != 0 {
            return Err(());
        }
        Ok(value as u32)
    }
}

fn write_style(hwnd: HWND, style: u32) -> Result<(), ()> {
    unsafe {
        SetLastError(0);
        let previous = SetWindowLongW(hwnd, GWL_EXSTYLE, style as i32);
        if previous == 0 && GetLastError() != 0 {
            return Err(());
        }
    }
    Ok(())
}

fn clamp_position(hwnd: HWND, position: &mut WINDOWPOS) {
    let rect = STATE.with(|state| {
        state
            .borrow()
            .as_ref()
            .filter(|state| !state.hook.is_null() && state.windows.contains_key(&hwnd))
            .map(|state| state.rect)
    });
    let Some(rect) = rect else {
        return;
    };
    position.flags |= SWP_NOACTIVATE;
    if unsafe { IsIconic(hwnd) } != 0 {
        return;
    }

    let mut current = RECT::default();
    if (position.flags & (SWP_NOMOVE | SWP_NOSIZE)) != 0
        && unsafe { GetWindowRect(hwnd, &mut current) } == 0
    {
        return;
    }
    let (x, y) = if position.flags & SWP_NOMOVE == 0 {
        (position.x, position.y)
    } else {
        (current.left, current.top)
    };
    let (cx, cy) = if position.flags & SWP_NOSIZE == 0 {
        (position.cx, position.cy)
    } else {
        (
            current.right.saturating_sub(current.left),
            current.bottom.saturating_sub(current.top),
        )
    };
    let (fitted_x, fitted_cx) = fit_axis(x, cx, rect.left, rect.right, 800);
    let (fitted_y, fitted_cy) = fit_axis(y, cy, rect.top, rect.bottom, 600);
    if (x, y) != (fitted_x, fitted_y) {
        position.flags &= !SWP_NOMOVE;
        position.x = fitted_x;
        position.y = fitted_y;
    }
    if (cx, cy) != (fitted_cx, fitted_cy) {
        position.flags &= !SWP_NOSIZE;
        position.cx = fitted_cx;
        position.cy = fitted_cy;
    }
}

fn fit_axis(origin: i32, size: i32, min: i32, max: i32, default_size: i32) -> (i32, i32) {
    let size = if size <= 0 { default_size } else { size }.min(max - min);
    let origin = if origin == CW_USEDEFAULT { min } else { origin };
    (origin.clamp(min, max - size), size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_defaults_and_oversized_windows() {
        assert_eq!(
            fit_axis(CW_USEDEFAULT, CW_USEDEFAULT, -1920, 0, 800),
            (-1920, 800)
        );
        assert_eq!(fit_axis(i32::MAX, 800, -1920, 0, 800), (-800, 800));
        assert_eq!(fit_axis(0, i32::MAX, -1920, 0, 800), (-1920, 1920));
        assert_eq!(fit_axis(-50, 0, 1080, 1560, 600), (1080, 480));
        assert_eq!(fit_axis(1150, 300, 1080, 1560, 600), (1150, 300));
    }
}
