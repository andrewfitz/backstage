//! Opt-in native regression. Run as an ordinary interactive Windows process.
//! A normal launch must make this fixture foreground for the check to proceed.

#[cfg(not(windows))]
fn main() {
    eprintln!("This fixture requires an ordinary interactive Windows desktop.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    if let Err(reason) = native::run() {
        eprintln!("Focus drift fixture refused: {reason}");
        std::process::exit(1);
    }
    println!("Focus drift fixture passed");
}

#[cfg(windows)]
mod native {
    use std::ptr::null_mut;

    use backstage_guard::{Guard, GuardDecision, PauseReason};
    use windows_sys::{
        Win32::{
            Foundation::HWND,
            UI::{
                Input::KeyboardAndMouse::{GetFocus, SetFocus},
                WindowsAndMessaging::{
                    CW_USEDEFAULT, CreateWindowExW, DestroyWindow, GetForegroundWindow, WS_BORDER,
                    WS_CHILD, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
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

    pub fn run() -> Result<(), &'static str> {
        // WS_VISIBLE with default placement uses normal process startup show state.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                w!("Backstage guard focus fixture"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                360,
                160,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        if hwnd.is_null() {
            return Err("could not create the fixture window");
        }
        let fixture = Fixture(hwnd);
        if unsafe { GetForegroundWindow() } != hwnd {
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
        let mut guard = Guard::default();
        // Confirm this is an ordinary desktop and the foreground is unprivileged
        // before explicitly changing focus, even within our own foreground window.
        if guard.check(&[], &[], || unsafe { GetForegroundWindow() == hwnd })
            != GuardDecision::Allow
            || !fixture.focus(first)
            || guard.check(&[], &[], || fixture.has_focus(first)) != GuardDecision::Allow
        {
            return Err("the first control could not establish steady focus");
        }
        let changed = guard.check(&[], &[], || {
            fixture.has_focus(first) && fixture.focus(second)
        });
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
