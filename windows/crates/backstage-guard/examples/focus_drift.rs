//! Opt-in native regression. Run as an ordinary interactive Windows process.
//! A normal launch must make this fixture foreground for the check to proceed.
//! With `--interactive`, the fixture waits for voluntary selection of its window.

#[cfg(not(windows))]
fn main() {
    eprintln!("This fixture requires an ordinary interactive Windows desktop.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    let mut args = std::env::args_os().skip(1);
    let interactive = match (args.next(), args.next()) {
        (None, None) => false,
        (Some(arg), None) if arg == "--interactive" => true,
        _ => {
            eprintln!("Usage: focus_drift.exe [--interactive]");
            std::process::exit(2);
        }
    };
    if let Err(reason) = native::run(interactive) {
        eprintln!("Focus drift fixture refused: {reason}");
        std::process::exit(1);
    }
    println!("Focus drift fixture passed");
}

#[cfg(windows)]
mod native {
    use std::{
        ptr::null_mut,
        thread,
        time::{Duration, Instant},
    };

    use backstage_guard::{Guard, GuardDecision, PauseReason};
    use windows_sys::{
        Win32::{
            Foundation::{HWND, POINT, RECT},
            Graphics::Gdi::{COLOR_WINDOW, ClientToScreen},
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                Input::KeyboardAndMouse::{GetFocus, SetFocus},
                WindowsAndMessaging::{
                    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
                    DispatchMessageW, GetClientRect, GetForegroundWindow, IDC_ARROW, IsWindow,
                    LoadCursorW, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOWNOACTIVATE,
                    ShowWindow, WNDCLASSW, WS_BORDER, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
                    WindowFromPoint,
                },
            },
        },
        core::w,
    };

    struct Fixture(HWND);

    impl Drop for Fixture {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.0) };
        }
    }

    impl Fixture {
        fn focus(&self, child: HWND) -> bool {
            if unsafe { GetForegroundWindow() } != self.0 {
                return false;
            }
            // Both controls are created by this thread as children of the fixture.
            unsafe { SetFocus(child) };
            self.has_focus(child)
        }

        fn has_focus(&self, child: HWND) -> bool {
            unsafe { GetForegroundWindow() == self.0 && GetFocus() == child }
        }
    }

    fn wait_for_selection(hwnd: HWND) -> Result<(), &'static str> {
        unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        let mut client = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut client) } != 0
            && client.right > 10
            && client.bottom > 10
        {
            // This strip is inside the window and left of both edit controls.
            let mut point = POINT {
                x: 10,
                y: client.bottom / 2,
            };
            if unsafe { ClientToScreen(hwnd, &mut point) } != 0
                && unsafe { WindowFromPoint(point) } == hwnd
            {
                println!(
                    "Focus drift hit test: owned client at {},{}",
                    point.x, point.y
                );
            }
        }
        println!("Focus drift ready: select this test window within 30 seconds");
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if unsafe { IsWindow(hwnd) } == 0 {
                return Err("the fixture window was closed before selection");
            }
            if unsafe { GetForegroundWindow() } == hwnd {
                return Ok(());
            }
            let mut message = MSG::default();
            if unsafe { PeekMessageW(&mut message, hwnd, 0, 0, PM_REMOVE) } != 0 {
                unsafe { DispatchMessageW(&message) };
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
        println!("Focus drift timeout: the fixture window did not become foreground");
        Err("the fixture window was not selected before the deadline")
    }

    pub fn run(interactive: bool) -> Result<(), &'static str> {
        let class_name = w!("BackstageGuardFocusDriftFixture");
        let instance = unsafe { GetModuleHandleW(null_mut()) };
        if instance.is_null() {
            return Err("could not identify the fixture module");
        }
        let class = WNDCLASSW {
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: instance,
            hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
            hbrBackground: (COLOR_WINDOW + 1) as usize as _,
            lpszClassName: class_name,
            ..WNDCLASSW::default()
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err("could not register the fixture window class");
        }
        let (title, style) = if interactive {
            (
                w!("Select this test window to check focus"),
                WS_OVERLAPPEDWINDOW,
            )
        } else {
            (
                w!("Backstage guard focus fixture"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            )
        };
        // WS_VISIBLE with default placement uses normal process startup show state.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name,
                title,
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                360,
                160,
                null_mut(),
                null_mut(),
                instance,
                null_mut(),
            )
        };
        if hwnd.is_null() {
            return Err("could not create the fixture window");
        }
        let fixture = Fixture(hwnd);
        if !interactive && unsafe { GetForegroundWindow() } != hwnd {
            return Err("normal startup did not give the fixture foreground");
        }
        let control = |y| unsafe {
            CreateWindowExW(
                0,
                w!("EDIT"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WS_BORDER,
                20,
                y,
                240,
                25,
                hwnd,
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        let first = control(20);
        let second = control(55);
        if first.is_null() || second.is_null() {
            return Err("could not create the fixture controls");
        }
        if interactive {
            wait_for_selection(hwnd)?;
        }
        let mut guard = Guard::default();
        // Confirm this is an ordinary desktop and the foreground is unprivileged
        // before explicitly changing focus, even within our own foreground window.
        if guard.check(&[], &[], || unsafe { GetForegroundWindow() == hwnd })
            != GuardDecision::Allow
        {
            return Err("ordinary foreground authority could not be verified");
        }
        if interactive {
            println!("Focus drift acquired: the fixture owns foreground on the ordinary desktop");
        }
        if !fixture.focus(first)
            || guard.check(&[], &[], || fixture.has_focus(first)) != GuardDecision::Allow
        {
            return Err("the first control could not establish steady focus");
        }
        let changed = guard.check(&[], &[], || {
            fixture.has_focus(first) && fixture.focus(second)
        });
        if interactive {
            println!("Focus drift comparison: {changed:?} (expected Pause(ForegroundChanged))");
        }
        if changed != GuardDecision::Pause(PauseReason::ForegroundChanged) {
            return Err("the guard did not report the change between its observations");
        }
        if !fixture.has_focus(second)
            || !fixture.focus(first)
            || guard.check(&[], &[], || fixture.has_focus(first)) != GuardDecision::Allow
        {
            return Err("the guard did not clear after restoring steady focus");
        }
        Ok(())
    }
}
