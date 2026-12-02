#[cfg(windows)]
fn main() {
    if let Err(error) = shell::run() {
        eprintln!("launch shell probe: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("the launch shell probe requires Windows");
    std::process::exit(2);
}

#[cfg(windows)]
mod shell {
    use std::{env, ffi::OsStr, fs, path::PathBuf};

    use backstage_launch_probes::{CLASS_NAME, FIXTURE_NAME, TITLE_PREFIX, process_birth, set_dpi};
    use serde_json::json;
    use windows::{
        Win32::{
            Foundation::{
                CloseHandle, ERROR_SUCCESS, GetLastError, HANDLE, HWND, RECT, SetLastError,
            },
            System::{
                Com::{
                    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
                    CoInitializeEx, CoUninitialize,
                },
                Threading::{
                    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                    QueryFullProcessImageNameW,
                },
            },
            UI::{
                Shell::{ITaskbarList, TaskbarList},
                WindowsAndMessaging::*,
            },
        },
        core::{Error, PWSTR},
    };

    type ProbeResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    struct Process(HANDLE);
    impl Drop for Process {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    struct Apartment;
    impl Apartment {
        fn new() -> ProbeResult<Self> {
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
            Ok(Self)
        }
    }
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    fn process_image(process: &Process) -> ProbeResult<PathBuf> {
        let mut buffer = vec![0; 32_768];
        let mut size = buffer.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                process.0,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut size,
            )?;
        }
        Ok(PathBuf::from(String::from_utf16(&buffer[..size as usize])?))
    }

    fn check_window(hwnd: HWND, pid: u32, title: &str) -> ProbeResult {
        let mut actual_pid = 0;
        let mut class = [0; 128];
        let mut caption = [0; 128];
        let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut actual_pid)) };
        let class_len = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
        let title_len = unsafe { GetWindowTextW(hwnd, &mut caption) } as usize;
        if thread == 0
            || actual_pid != pid
            || String::from_utf16(&class[..class_len])? != CLASS_NAME
            || String::from_utf16(&caption[..title_len])? != title
        {
            return Err("the selected window is no longer this run's shell fixture".into());
        }
        Ok(())
    }

    fn extended_style(hwnd: HWND) -> ProbeResult<u32> {
        unsafe {
            SetLastError(ERROR_SUCCESS);
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if style == 0 && GetLastError() != ERROR_SUCCESS {
                return Err(Error::from_thread().into());
            }
            Ok(style)
        }
    }

    fn write_style(hwnd: HWND, style: u32) -> ProbeResult {
        unsafe {
            SetLastError(ERROR_SUCCESS);
            let previous = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style as i32 as isize);
            if previous == 0 && GetLastError() != ERROR_SUCCESS {
                return Err(Error::from_thread().into());
            }
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )?;
        }
        Ok(())
    }

    pub fn run() -> ProbeResult {
        let mut args = env::args_os().skip(1);
        if args.next().as_deref() != Some(OsStr::new("--disposable-guest")) {
            return Err("shell probe requires a disposable guest invocation".into());
        }
        let image = PathBuf::from(args.next().ok_or("fixture image is required")?);
        if !image.is_absolute() || image.file_name() != Some(OsStr::new(FIXTURE_NAME)) {
            return Err("use the run's absolute fixture image path".into());
        }
        let mut args = args.map(|value| {
            value
                .into_string()
                .map_err(|_| "invalid shell probe argument")
        });
        let mut next = || {
            args.next()
                .ok_or("missing shell probe argument")
                .and_then(|value| value)
        };
        let pid: u32 = next()?.parse()?;
        let birth: u64 = next()?.parse()?;
        let hwnd = HWND(next()?.parse::<usize>()? as *mut _);
        let token = next()?;
        if token.len() != 12 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid shell fixture token".into());
        }
        let title = format!("{TITLE_PREFIX}{token}");
        let action = next()?;
        let restoration = if action == "restore" {
            Some(next()?.parse::<u32>()?)
        } else {
            None
        };
        if args.next().is_some() {
            return Err("unexpected shell probe arguments".into());
        }

        set_dpi()?;
        let process =
            Process(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)? });
        if process_birth(process.0)? != birth
            || fs::canonicalize(process_image(&process)?)? != fs::canonicalize(image)?
        {
            return Err("the selected process is no longer this run's fixture executable".into());
        }
        check_window(hwnd, pid, &title)?;
        let before = extended_style(hwnd)?;
        match action.as_str() {
            "inspect" => {}
            "delete" | "add" => {
                let _apartment = Apartment::new()?;
                let taskbar: ITaskbarList =
                    unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)? };
                unsafe { taskbar.HrInit()? };
                check_window(hwnd, pid, &title)?;
                unsafe {
                    if action == "delete" {
                        taskbar.DeleteTab(hwnd)?;
                    } else {
                        taskbar.AddTab(hwnd)?;
                    }
                }
            }
            "tool" | "restore" => {
                let mask = WS_EX_TOOLWINDOW.0 | WS_EX_APPWINDOW.0;
                let desired = (before & !mask) | (restoration.unwrap_or(WS_EX_TOOLWINDOW.0) & mask);
                check_window(hwnd, pid, &title)?;
                write_style(hwnd, desired)?;
                if extended_style(hwnd)? & mask != desired & mask {
                    return Err("the fixture did not retain the requested style bits".into());
                }
            }
            _ => return Err("unknown shell probe action".into()),
        }
        check_window(hwnd, pid, &title)?;
        let mut rect = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut rect)? };
        println!(
            "{}",
            json!({
                "action": action, "pid": pid, "birth": birth, "hwnd": hwnd.0 as usize,
                "before": before, "after": extended_style(hwnd)?,
                "rect": [rect.left, rect.top, rect.right, rect.bottom],
                "visible": unsafe { IsWindowVisible(hwnd) }.as_bool(),
            })
        );
        Ok(())
    }
}
