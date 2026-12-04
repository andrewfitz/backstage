//! Cooperative test fixture. The native controller supplies a private observation pipe.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(all(
    windows,
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(
            feature = "abi-fixture-matrix",
            any(target_arch = "x86", target_arch = "arm64ec")
        )
    )
))]
mod native {
    use backstage_fixture_hook::FixtureHook;
    use std::ffi::OsString;
    use std::fs::File;
    use std::io::{self, Write};
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::FromRawHandle;
    use std::ptr::null_mut;
    use std::thread;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    use windows_sys::Win32::System::Performance::QueryPerformanceCounter;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        RegisterClassW, TranslateMessage, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    const DLL: *const u16 = windows_sys::w!("backstage_fixture_hook.dll");

    unsafe extern "system" fn window_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    fn qpc() -> io::Result<i64> {
        let mut counter = 0;
        if unsafe { QueryPerformanceCounter(&mut counter) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(counter)
    }

    fn verify_sibling_module() -> io::Result<()> {
        let module = unsafe { GetModuleHandleW(DLL) };
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut path = vec![0; 32_768];
        let length = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) };
        if length == 0 || length as usize == path.len() {
            return Err(io::Error::last_os_error());
        }
        let loaded = OsString::from_wide(&path[..length as usize]);
        let sibling = std::env::current_exe()?.with_file_name("backstage_fixture_hook.dll");
        if std::fs::canonicalize(loaded)? != std::fs::canonicalize(sibling)? {
            return Err(io::Error::other(
                "loaded module differs from the fixture sibling",
            ));
        }
        Ok(())
    }

    fn exercise(output: &mut impl Write) -> io::Result<()> {
        if unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        writeln!(output, "start {}", unsafe { GetCurrentThreadId() })?;
        if std::env::args().nth(1).as_deref() == Some("--stall") {
            // Simulate a fixture that never reaches its startup code.
            loop {
                thread::park();
            }
        }
        let mut hook = match FixtureHook::from_inherited_channel() {
            Ok(hook) => hook,
            Err(error) => {
                writeln!(output, "rejected")?;
                return Err(error);
            }
        };
        if hook.is_some() {
            verify_sibling_module()?;
            writeln!(output, "active")?;
        } else {
            if !unsafe { GetModuleHandleW(DLL) }.is_null() {
                return Err(io::Error::other("fixture DLL loaded without a channel"));
            }
            writeln!(output, "inactive")?;
        }

        let class = windows_sys::w!("BackstageDisposableFixture");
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
        let before = qpc()?;
        let window = unsafe {
            CreateWindowExW(
                0,
                class,
                class,
                WS_OVERLAPPEDWINDOW,
                80,
                80,
                320,
                220,
                null_mut(),
                null_mut(),
                instance,
                std::ptr::null(),
            )
        };
        if window.is_null() {
            return Err(io::Error::last_os_error());
        }
        writeln!(output, "window {:x} {before} {}", window as usize, qpc()?)?;

        let mut released = false;
        loop {
            let mut message = MSG::default();
            while unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0 {
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            if let Some(hook) = &mut hook
                && !released
                && hook.poll_release()?
            {
                released = true;
                writeln!(output, "polled {}", qpc()?)?;
            }
            // The controller's kill-on-close job owns the lifetime of this hidden window.
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn run() -> io::Result<()> {
        let output = match std::env::var("BACKSTAGE_FIXTURE_OBSERVATION") {
            Ok(output) => output,
            Err(std::env::VarError::NotPresent) => return exercise(&mut io::stdout().lock()),
            Err(error) => return Err(io::Error::other(error)),
        };
        let handle = usize::from_str_radix(&output, 16).map_err(io::Error::other)?;
        if handle == 0 || handle == usize::MAX {
            return Err(io::Error::other("invalid observation handle"));
        }
        let mut output = unsafe { File::from_raw_handle(handle as _) };
        let result = exercise(&mut output);
        if let Err(error) = &result {
            let _ = writeln!(output, "failure {error}");
        }
        result
    }
}

#[cfg(all(
    windows,
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(
            feature = "abi-fixture-matrix",
            any(target_arch = "x86", target_arch = "arm64ec")
        )
    )
))]
fn main() -> std::io::Result<()> {
    native::run()
}

#[cfg(not(all(
    windows,
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(
            feature = "abi-fixture-matrix",
            any(target_arch = "x86", target_arch = "arm64ec")
        )
    )
)))]
fn main() {
    eprintln!("The fixture requires native Win32 x64 or ARM64.");
}
