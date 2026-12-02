#![windows_subsystem = "windows"]

#[cfg(windows)]
fn main() {
    if let Err(error) = fixture::run() {
        eprintln!("launch fixture: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("the launch fixture requires Windows");
    std::process::exit(2);
}

#[cfg(windows)]
mod fixture {
    use std::{
        env, fs,
        io::Write,
        path::{Path, PathBuf},
        process::Command,
        thread,
        time::{Duration, Instant},
    };

    use backstage_launch_probes::{CLASS_NAME, TITLE_PREFIX, process_birth, qpc, set_dpi, wide};
    use serde_json::json;
    use windows::{
        Win32::{
            Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
            Graphics::Gdi::{
                BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, GetMonitorInfoW,
                MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow, PAINTSTRUCT, UpdateWindow,
            },
            System::{
                LibraryLoader::GetModuleHandleW, SystemInformation::GetTickCount64,
                Threading::GetCurrentProcess,
            },
            UI::WindowsAndMessaging::*,
        },
        core::{Error, PCWSTR},
    };

    type ProbeResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
    const MARKER: COLORREF = COLORREF(0x00B934EA);
    const NEUTRAL: COLORREF = COLORREF(0x00614D2C);

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_NCCREATE {
            let creation = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, creation.lpCreateParams as isize) };
        }
        if message == WM_PAINT {
            unsafe {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                let pixel = if GetWindowLongPtrW(hwnd, GWLP_USERDATA) != 0 {
                    MARKER
                } else {
                    NEUTRAL
                };
                let brush = CreateSolidBrush(pixel);
                FillRect(dc, &paint.rcPaint, brush);
                let _ = DeleteObject(brush.into());
                let _ = EndPaint(hwnd, &paint);
            }
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    fn dispatch() {
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    fn wait_until(mut ready: impl FnMut() -> bool) -> ProbeResult {
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            dispatch();
            if ready() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("fixture gate timed out".into());
            }
            thread::sleep(Duration::from_millis(4));
        }
    }

    struct Fixture {
        output: PathBuf,
        module: HINSTANCE,
        birth: u64,
    }

    impl Fixture {
        fn new(output: PathBuf) -> ProbeResult<Self> {
            set_dpi()?;
            let module: HINSTANCE = unsafe { GetModuleHandleW(None)? }.into();
            let class = wide(CLASS_NAME);
            let description = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: module,
                lpszClassName: PCWSTR(class.as_ptr()),
                ..Default::default()
            };
            if unsafe { RegisterClassW(&description) } == 0 {
                return Err(Error::from_thread().into());
            }
            Ok(Self {
                output,
                module,
                birth: process_birth(unsafe { GetCurrentProcess() })?,
            })
        }

        fn report(&self, role: &str, event: &str, hwnd: Option<HWND>) -> ProbeResult {
            self.report_with(role, event, hwnd, |_| Ok(()))
        }

        fn report_with(
            &self,
            role: &str,
            event: &str,
            hwnd: Option<HWND>,
            enrich: impl FnOnce(&mut serde_json::Value) -> ProbeResult,
        ) -> ProbeResult {
            let mut record = json!({
                "role": role, "event": event, "pid": std::process::id(), "birth": self.birth,
                "qpc": qpc()?, "tick64_ms": unsafe { GetTickCount64() },
            });
            if let Some(hwnd) = hwnd {
                let mut rect = RECT::default();
                unsafe { GetWindowRect(hwnd, &mut rect)? };
                record["hwnd"] = json!(hwnd.0 as usize);
                record["rect"] = json!([rect.left, rect.top, rect.right, rect.bottom]);
                record["visible"] = json!(unsafe { IsWindowVisible(hwnd) }.as_bool());
            }
            enrich(&mut record)?;
            let base = format!("{role}-{event}");
            let temporary = self.output.join(format!("{base}.tmp"));
            fs::write(&temporary, serde_json::to_vec(&record)?)?;
            fs::rename(temporary, self.output.join(format!("{base}.json")))?;
            Ok(())
        }

        fn gate(&self, name: &str) -> ProbeResult {
            wait_until(|| self.output.join(name).is_file())
        }

        fn create(
            &self,
            title: &str,
            point: (i32, i32),
            style: WINDOW_STYLE,
            owner: Option<HWND>,
            marker: bool,
        ) -> ProbeResult<HWND> {
            let class = wide(CLASS_NAME);
            let caption = wide(title);
            let ex_style = if owner.is_some() {
                WINDOW_EX_STYLE(0)
            } else {
                WS_EX_APPWINDOW
            };
            unsafe {
                let hwnd = CreateWindowExW(
                    ex_style,
                    PCWSTR(class.as_ptr()),
                    PCWSTR(caption.as_ptr()),
                    style,
                    point.0,
                    point.1,
                    340,
                    185,
                    owner,
                    None,
                    Some(self.module),
                    marker.then(std::ptr::dangling),
                )?;
                Ok(hwnd)
            }
        }

        fn exercise(&self, role: &str, point: (i32, i32), owner: Option<HWND>) -> ProbeResult {
            self.report(role, "ready", None)?;
            self.gate(&format!("{role}-start"))?;
            self.report(role, "before", None)?;
            let style = match role {
                "late" => WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                "owned" => WS_POPUPWINDOW | WS_CAPTION | WS_VISIBLE,
                _ => WS_OVERLAPPEDWINDOW,
            };
            let hwnd = self.create(&format!("Backstage E9 {role}"), point, style, owner, true)?;
            if role == "control" {
                unsafe {
                    SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                    )?;
                }
            } else if !style.contains(WS_VISIBLE) {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
            }
            unsafe {
                let _ = UpdateWindow(hwnd);
            }
            self.report(role, "shown", Some(hwnd))?;
            self.gate(&format!("{role}-stop"))?;
            self.report(role, "settled", Some(hwnd))?;
            unsafe { DestroyWindow(hwnd)? };
            self.report(role, "ended", None)
        }

        fn persistent(&self, role: &str, title: &str, point: (i32, i32)) -> ProbeResult {
            let hwnd = self.create(title, point, WS_OVERLAPPEDWINDOW, None, false)?;
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            self.report(role, "shown", Some(hwnd))?;
            wait_until(|| {
                self.output.join("stop").is_file() || !unsafe { IsWindow(Some(hwnd)) }.as_bool()
            })?;
            if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                unsafe { DestroyWindow(hwnd)? };
            }
            Ok(())
        }

        fn phase2_document(&self) -> ProbeResult {
            const ROLE: &str = "phase2";
            const ORIGINAL: &str = "original fixture document";
            const UNSAVED: &str = "unsaved fixture edit";
            self.report_with(ROLE, "entry", None, |row| {
                row["callerSecretPresent"] =
                    json!(env::var_os("PHASE2_DISPOSABLE_API_KEY").is_some());
                row["explicitEnvPresent"] = json!(
                    env::var_os("BACKSTAGE_PHASE2_CONTROL").as_deref() == Some("control".as_ref())
                );
                Ok(())
            })?;
            let document = self.output.join("document.txt");
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&document)?
                .write_all(ORIGINAL.as_bytes())?;

            // Let the product tracker position and reveal this initially hidden window.
            let hwnd = self.create(
                "Backstage Phase 2 document",
                (CW_USEDEFAULT, CW_USEDEFAULT),
                WS_OVERLAPPEDWINDOW,
                None,
                false,
            )?;
            let edit_class = wide("EDIT");
            let initial_text = wide(ORIGINAL);
            let edit = unsafe {
                CreateWindowExW(
                    WS_EX_CLIENTEDGE,
                    PCWSTR(edit_class.as_ptr()),
                    PCWSTR(initial_text.as_ptr()),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                    12,
                    12,
                    260,
                    32,
                    Some(hwnd),
                    None,
                    Some(self.module),
                    None,
                )?
            };
            let edit_text = wide(UNSAVED);
            unsafe { SetWindowTextW(edit, PCWSTR(edit_text.as_ptr()))? };

            for event in ["before-handoff", "after-handoff", "after-crash"] {
                wait_until(|| {
                    self.output.join(event).is_file()
                        || self.output.join("stop").is_file()
                        || !unsafe { IsWindow(Some(hwnd)) }.as_bool()
                })?;
                if self.output.join("stop").is_file() || !unsafe { IsWindow(Some(hwnd)) }.as_bool()
                {
                    break;
                }
                self.report_with(ROLE, event, Some(hwnd), |row| {
                    let mut actual_text = [0; 64];
                    let len = unsafe { GetWindowTextW(edit, &mut actual_text) } as usize;
                    row["unsavedEditPresent"] =
                        json!(actual_text[..len] == edit_text[..edit_text.len() - 1]);
                    row["diskDocumentUnchanged"] =
                        json!(fs::read(&document)? == ORIGINAL.as_bytes());
                    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
                    let mut info = MONITORINFO {
                        cbSize: size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
                        let rect = info.rcMonitor;
                        row["monitor"] = json!([rect.left, rect.top, rect.right, rect.bottom]);
                        row["primary"] = json!(info.dwFlags & MONITORINFOF_PRIMARY != 0);
                    }
                    Ok(())
                })?;
            }
            wait_until(|| {
                self.output.join("stop").is_file() || !unsafe { IsWindow(Some(hwnd)) }.as_bool()
            })?;
            if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                unsafe { DestroyWindow(hwnd)? };
            }
            Ok(())
        }

        fn races(&self, point: (i32, i32), anchor: (i32, i32), child_image: &Path) -> ProbeResult {
            self.exercise("splash", point, None)?;
            let owner = self.create(
                "Backstage E9 owner",
                anchor,
                WS_OVERLAPPEDWINDOW,
                None,
                false,
            )?;
            unsafe {
                let _ = ShowWindow(owner, SW_SHOWNOACTIVATE);
            }
            self.exercise("late", point, None)?;
            self.exercise("owned", point, Some(owner))?;
            self.gate("child-spawn")?;
            let current_image = fs::canonicalize(env::current_exe()?)?;
            let child_image = fs::canonicalize(child_image)?;
            if child_image.file_name() != Some(backstage_launch_probes::FIXTURE_NAME.as_ref())
                || child_image.parent().and_then(Path::parent)
                    != current_image.parent().and_then(Path::parent)
            {
                return Err("use the sibling child fixture image generated for this run".into());
            }
            let mut child = Command::new(child_image)
                .arg("--disposable-guest")
                .arg("child")
                .arg(&self.output)
                .args([point.0.to_string(), point.1.to_string()])
                .spawn()?;
            let wait_result = self.gate("stop");
            if child.try_wait()?.is_none() {
                child.kill()?;
            }
            child.wait()?;
            wait_result
        }
    }

    pub fn run() -> ProbeResult {
        let mut args = env::args_os().skip(1);
        if args.next().as_deref() != Some("--disposable-guest".as_ref()) {
            return Err("fixture requires a disposable guest invocation".into());
        }
        let role = args.next().ok_or("fixture role is required")?;
        let output = PathBuf::from(args.next().ok_or("fixture output is required")?);
        if !output.is_absolute() || !output.is_dir() {
            return Err("use an existing absolute fixture output directory".into());
        }
        let fixture = Fixture::new(output)?;
        match role.to_str() {
            Some("phase2") if args.next().is_none() => fixture.phase2_document(),
            Some("idle") => fixture.persistent("idle", "Backstage E9 neutral", (0, 0)),
            Some("shell") => {
                let token = args.next().ok_or("shell fixture token is required")?;
                let token = token
                    .to_str()
                    .filter(|token| {
                        token.len() == 12 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
                    .ok_or("invalid shell fixture token")?;
                fixture.persistent("shell", &format!("{TITLE_PREFIX}{token}"), (120, 120))
            }
            Some("races" | "child" | "control") => {
                let point = |value: Option<std::ffi::OsString>| -> ProbeResult<i32> {
                    Ok(value
                        .ok_or("window coordinate is required")?
                        .to_str()
                        .ok_or("invalid window coordinate")?
                        .parse()?)
                };
                let position = (point(args.next())?, point(args.next())?);
                match role.to_str() {
                    Some("races") => fixture.races(
                        position,
                        (point(args.next())?, point(args.next())?),
                        &PathBuf::from(args.next().ok_or("child fixture image is required")?),
                    ),
                    Some("child") => fixture.exercise("child", position, None),
                    _ => fixture.exercise("control", position, None),
                }
            }
            _ => Err("invalid fixture role".into()),
        }
    }
}
