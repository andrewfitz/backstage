#![cfg(all(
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

use backstage_fixture_hook::wire::{
    Bounds, FLAG_TASKBAR, Machine, Phase, RESPONSE_LEN, Request, Response,
};
use backstage_fixture_hook::{CHANNEL_ENV, RELEASE};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, FILETIME, HANDLE, HANDLE_FLAG_INHERIT, HWND, LPARAM, RECT,
    SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFO,
    MonitorFromWindow,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Performance::QueryPerformanceCounter;
use windows_sys::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetCurrentProcessId, GetProcessTimes,
    InitializeProcThreadAttributeList, IsWow64Process2, LPPROC_THREAD_ATTRIBUTE_LIST,
    OpenProcessToken, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
    QueryFullProcessImageNameW, ResumeThread, STARTUPINFOEXW, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GWL_EXSTYLE, GetAncestor, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
    IsWindowVisible, MONITORINFOF_PRIMARY, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

const OBSERVATION_ENV: &str = "BACKSTAGE_FIXTURE_OBSERVATION";
const POLICY_STYLE: u32 = WS_EX_APPWINDOW | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
const WAIT: Duration = Duration::from_secs(5);

fn checked(result: i32) -> io::Result<()> {
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn handle(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn pipe(parent_reads: bool) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        bInheritHandle: 1,
        ..Default::default()
    };
    let mut reader = null_mut();
    let mut writer = null_mut();
    checked(unsafe { CreatePipe(&mut reader, &mut writer, &attributes, 0) })?;
    let reader = handle(reader)?;
    let writer = handle(writer)?;
    let (parent, child) = if parent_reads {
        (reader, writer)
    } else {
        (writer, reader)
    };
    checked(unsafe { SetHandleInformation(parent.as_raw_handle(), HANDLE_FLAG_INHERIT, 0) })?;
    Ok((parent, child))
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new(inherited: &[HANDLE]) -> io::Result<Self> {
        let mut bytes = 0;
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut words = vec![0; bytes.div_ceil(size_of::<usize>())];
        checked(unsafe {
            InitializeProcThreadAttributeList(words.as_mut_ptr().cast(), 1, 0, &mut bytes)
        })?;
        let mut attributes = Self(words);
        checked(unsafe {
            UpdateProcThreadAttribute(
                attributes.as_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                inherited.as_ptr().cast(),
                size_of_val(inherited),
                null_mut(),
                null(),
            )
        })?;
        Ok(attributes)
    }

    fn as_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
    }
}

fn environment(
    channel: Option<(&OwnedHandle, &OwnedHandle)>,
    observation: &OwnedHandle,
) -> io::Result<Vec<u16>> {
    let system_root = std::env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::other("SystemRoot is required for the fixture environment"))?;
    let mut variables = vec![("SystemRoot", system_root)];
    if let Some((reader, writer)) = channel {
        let value = format!(
            "{:x}:{:x}",
            reader.as_raw_handle() as usize,
            writer.as_raw_handle() as usize
        );
        variables.push((CHANNEL_ENV, value.into()));
    }
    let value = format!("{:x}", observation.as_raw_handle() as usize);
    variables.push((OBSERVATION_ENV, value.into()));
    variables.sort_unstable_by_key(|(key, _)| key.to_ascii_uppercase());
    let mut block = Vec::new();
    for (key, value) in variables {
        block.extend(key.encode_utf16());
        block.push(b'=' as u16);
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

struct Child {
    job: OwnedHandle,
    process: OwnedHandle,
    thread: OwnedHandle,
    pid: u32,
    request: File,
    reply: File,
    observation: File,
    observation_buffer: Vec<u8>,
}

impl Child {
    fn launch(fixture: &Path, with_channel: bool, stall: bool) -> io::Result<Self> {
        let (request, request_reader) = pipe(false)?;
        let (reply, reply_writer) = pipe(true)?;
        let (observation, observation_writer) = pipe(true)?;
        let mut inherited = vec![observation_writer.as_raw_handle()];
        if with_channel {
            inherited.extend([request_reader.as_raw_handle(), reply_writer.as_raw_handle()]);
        }
        let mut attributes = Attributes::new(&inherited)?;
        let environment = environment(
            with_channel.then_some((&request_reader, &reply_writer)),
            &observation_writer,
        )?;
        let startup = STARTUPINFOEXW {
            StartupInfo: windows_sys::Win32::System::Threading::STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                ..Default::default()
            },
            lpAttributeList: attributes.as_ptr(),
        };
        let app = wide(fixture.as_os_str());
        let mut command = wide(OsStr::new(if stall {
            "fixture.exe --stall"
        } else {
            "fixture.exe"
        }));
        let job = handle(unsafe { CreateJobObjectW(null(), null()) })?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        checked(unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        })?;
        let mut info = PROCESS_INFORMATION::default();
        checked(unsafe {
            CreateProcessW(
                app.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                1,
                CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                environment.as_ptr().cast(),
                null(),
                &startup.StartupInfo,
                &mut info,
            )
        })?;
        let process = handle(info.hProcess)?;
        let thread = handle(info.hThread)?;
        if let Err(error) = checked(unsafe {
            AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle())
        }) {
            // The child is still suspended and the job cannot own it after assignment failed.
            unsafe { TerminateProcess(process.as_raw_handle(), 1) };
            return Err(error);
        }
        let mut image = vec![0_u16; 32_768];
        let mut length = image.len() as u32;
        checked(unsafe {
            QueryFullProcessImageNameW(process.as_raw_handle(), 0, image.as_mut_ptr(), &mut length)
        })?;
        let child_image = OsString::from_wide(&image[..length as usize]);
        if std::fs::canonicalize(&child_image)? != std::fs::canonicalize(fixture)?
            || machine_for(process.as_raw_handle())? != machine_for(unsafe { GetCurrentProcess() })?
        {
            return Err(io::Error::other("unexpected fixture image or architecture"));
        }
        #[cfg(feature = "abi-fixture-matrix")]
        backstage_fixture_hook::verify_fixture_exe(
            &mut File::open(child_image)?,
            machine_for(process.as_raw_handle())?,
        )?;
        Ok(Self {
            job,
            process,
            thread,
            pid: info.dwProcessId,
            request: request.into(),
            reply: reply.into(),
            observation: observation.into(),
            observation_buffer: Vec::new(),
        })
    }

    fn resume(&self) -> io::Result<()> {
        if unsafe { ResumeThread(self.thread.as_raw_handle()) } != 1 {
            return Err(io::Error::other("expected a suspended fixture thread"));
        }
        Ok(())
    }

    fn stop(self) -> io::Result<()> {
        drop(self.job);
        let state = unsafe { WaitForSingleObject(self.process.as_raw_handle(), 5_000) };
        if state == WAIT_OBJECT_0 {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "job member did not exit: {state:#x}"
        )))
    }

    fn request(&self, machine: Machine, bounds: Bounds) -> io::Result<Request> {
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        checked(unsafe {
            GetProcessTimes(
                self.process.as_raw_handle(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        })?;
        let birth = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        let mut capability = [0; 16];
        let status = unsafe {
            BCryptGenRandom(
                null_mut(),
                capability.as_mut_ptr(),
                capability.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            return Err(io::Error::other(format!(
                "fixture capability generation failed: {status:#x}"
            )));
        }
        Ok(Request {
            capability,
            pid: self.pid,
            machine,
            flags: 0,
            birth,
            bounds,
        })
    }

    fn phase(&mut self, timeout: Duration) -> io::Result<Response> {
        let mut record = [0; RESPONSE_LEN];
        let deadline = Instant::now() + timeout;
        while available(&self.reply)? < RESPONSE_LEN {
            pause_until(deadline)?;
        }
        self.reply.read_exact(&mut record)?;
        Response::decode(&record).map_err(io::Error::other)
    }

    fn line(&mut self) -> io::Result<String> {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(newline) = self
                .observation_buffer
                .iter()
                .position(|byte| *byte == b'\n')
            {
                let bytes: Vec<_> = self.observation_buffer.drain(..=newline).collect();
                let line = String::from_utf8(bytes).map_err(io::Error::other)?;
                return Ok(line.trim_end().to_owned());
            }
            let count = available(&self.observation)?;
            if count != 0 {
                let start = self.observation_buffer.len();
                self.observation_buffer.resize(start + count, 0);
                self.observation
                    .read_exact(&mut self.observation_buffer[start..])?;
            } else {
                pause_until(deadline)?;
            }
        }
    }
}

fn available(pipe: &File) -> io::Result<usize> {
    let mut count = 0;
    checked(unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut count,
            null_mut(),
        )
    })?;
    Ok(count as usize)
}

fn pause_until(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "fixture response deadline",
        ));
    }
    thread::sleep(Duration::from_millis(5));
    Ok(())
}

fn qpc() -> io::Result<u64> {
    let mut counter = 0;
    checked(unsafe { QueryPerformanceCounter(&mut counter) })?;
    u64::try_from(counter).map_err(io::Error::other)
}

fn machine_for(handle: HANDLE) -> io::Result<Machine> {
    let mut process = 0;
    let mut native = 0;
    checked(unsafe { IsWow64Process2(handle, &mut process, &mut native) })?;
    #[cfg(not(feature = "abi-fixture-matrix"))]
    return Machine::from_windows_machines(process, native).map_err(io::Error::other);
    #[cfg(feature = "abi-fixture-matrix")]
    Machine::compiled_fixture()
        .filter(|machine| machine.fixture_abi_matches(process, native))
        .ok_or_else(|| io::Error::other("fixture execution ABI differs"))
}

fn require_interactive_user() -> io::Result<()> {
    let mut session = 0;
    checked(unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) })?;
    let mut token = null_mut();
    checked(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
    let token = handle(token)?;
    let mut elevation = 0_u32;
    let mut len = 0;
    checked(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of_val(&elevation) as u32,
            &mut len,
        )
    })?;
    if session == 0 || elevation != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "run the fixture from the unelevated interactive desktop",
        ));
    }
    Ok(())
}

unsafe extern "system" fn collect_monitor(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> i32 {
    let monitors = unsafe { &mut *(data as *mut Vec<(HMONITOR, MONITORINFO)>) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return 0;
    }
    monitors.push((monitor, info));
    1
}

fn monitors() -> io::Result<Vec<(HMONITOR, MONITORINFO)>> {
    let mut monitors = Vec::new();
    checked(unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(collect_monitor),
            &raw mut monitors as LPARAM,
        )
    })?;
    Ok(monitors)
}

fn window_observation(child: &mut Child) -> io::Result<(HWND, u64, u64)> {
    let line = child.line()?;
    let parts: Vec<_> = line.split_whitespace().collect();
    let ["window", raw_window, before, after] = parts.as_slice() else {
        return Err(io::Error::other(format!(
            "expected a window observation, got {line}"
        )));
    };
    Ok((
        usize::from_str_radix(raw_window, 16).map_err(io::Error::other)? as HWND,
        before.parse().map_err(io::Error::other)?,
        after.parse().map_err(io::Error::other)?,
    ))
}

fn check_window(window: HWND, child: &Child, thread: u32, monitor: HMONITOR) -> io::Result<RECT> {
    let mut pid = 0;
    assert_eq!(
        unsafe { GetWindowThreadProcessId(window, &mut pid) },
        thread
    );
    assert_eq!(pid, child.pid);
    assert_eq!(unsafe { GetAncestor(window, GA_ROOT) }, window);
    assert_eq!(unsafe { IsWindowVisible(window) }, 0);
    assert_eq!(
        unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONULL) },
        monitor
    );
    let mut rect = RECT::default();
    checked(unsafe { GetWindowRect(window, &mut rect) })?;
    Ok(rect)
}

fn window_policy_style(window: HWND) -> u32 {
    (unsafe { GetWindowLongW(window, GWL_EXSTYLE) } as u32) & POLICY_STYLE
}

fn thread_observation(child: &mut Child) -> io::Result<u32> {
    let line = child.line()?;
    let Some(thread) = line.strip_prefix("start ") else {
        return Err(io::Error::other(format!(
            "expected a startup observation, got {line}"
        )));
    };
    thread.parse().map_err(io::Error::other)
}

fn staged_fixture() -> io::Result<std::path::PathBuf> {
    // Only the sibling Cargo-built example may be launched. The caller supplies no paths.
    let test = std::env::current_exe()?;
    let fixture = test
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("examples")
        .join("fixture.exe");
    assert!(
        fixture.is_file(),
        "build the fixture example first: {fixture:?}"
    );
    assert_eq!(
        std::fs::symlink_metadata(&fixture)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT,
        0,
        "fixture executable is a reparse point",
    );
    assert!(
        fixture
            .with_file_name("backstage_fixture_hook.dll")
            .is_file(),
        "stage the built DLL beside the example"
    );
    Ok(fixture)
}

fn bounds(monitor: RECT) -> Bounds {
    Bounds {
        left: monitor.left,
        top: monitor.top,
        right: monitor.right,
        bottom: monitor.bottom,
    }
}

#[test]
#[ignore = "requires the unelevated console of a disposable Windows guest with only its primary"]
fn cooperative_refuses_primary_only() -> Result<(), Box<dyn std::error::Error>> {
    require_interactive_user()?;
    checked(unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })?;
    let machine = machine_for(unsafe { GetCurrentProcess() })?;
    let monitors = monitors()?;
    let [(primary, info)] = monitors.as_slice() else {
        return Err(io::Error::other("expected exactly one primary test monitor").into());
    };
    assert_ne!(info.dwFlags & MONITORINFOF_PRIMARY, 0);
    let fixture = staged_fixture()?;
    let mut baseline = Child::launch(&fixture, false, false)?;
    baseline.resume()?;
    let gui_thread = thread_observation(&mut baseline)?;
    assert_eq!(baseline.line()?, "inactive");
    let (window, _, _) = window_observation(&mut baseline)?;
    check_window(window, &baseline, gui_thread, *primary)?;
    baseline.stop()?;

    let mut opted_in = Child::launch(&fixture, true, false)?;
    let request = opted_in.request(machine, bounds(info.rcMonitor))?;
    opted_in.request.write_all(&request.encode()?)?;
    opted_in.resume()?;
    thread_observation(&mut opted_in)?;
    assert_eq!(
        opted_in.line()?,
        "rejected",
        "an exact primary request must fail startup"
    );
    assert_eq!(
        opted_in.phase(WAIT).unwrap_err().raw_os_error(),
        Some(ERROR_BROKEN_PIPE as i32)
    );
    opted_in.stop()?;
    println!(
        "{machine:?}: hidden primary baseline observed; exact primary request rejected without Ready"
    );
    Ok(())
}

#[test]
#[ignore = "requires a native disposable Windows guest with a nonprimary monitor"]
fn cooperative_startup() -> Result<(), Box<dyn std::error::Error>> {
    require_interactive_user()?;
    checked(unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })?;
    let machine = machine_for(unsafe { GetCurrentProcess() })?;
    let monitors = monitors()?;
    let (primary, _) = monitors
        .iter()
        .find(|(_, info)| info.dwFlags & MONITORINFOF_PRIMARY != 0)
        .expect("primary monitor");
    let (secondary, info) = monitors
        .iter()
        .find(|(_, info)| info.dwFlags & MONITORINFOF_PRIMARY == 0)
        .expect("disposable guest requires a nonprimary monitor");
    let bounds = bounds(info.rcMonitor);
    let fixture = staged_fixture()?;

    let mut baseline = Child::launch(&fixture, false, false)?;
    baseline.resume()?;
    let gui_thread = thread_observation(&mut baseline)?;
    assert_eq!(baseline.line()?, "inactive");
    let (window, _, _) = window_observation(&mut baseline)?;
    let baseline_rect = check_window(window, &baseline, gui_thread, *primary)?;
    let baseline_style = window_policy_style(window);
    baseline.stop()?;

    for (flags, taskbar_style) in [(0, WS_EX_TOOLWINDOW), (FLAG_TASKBAR, WS_EX_APPWINDOW)] {
        let expected_style = taskbar_style | WS_EX_NOACTIVATE;
        let mut opted_in = Child::launch(&fixture, true, false)?;
        let mut request = opted_in.request(machine, bounds)?;
        request.flags = flags;
        opted_in.request.write_all(&request.encode()?)?;
        opted_in.resume()?;
        let gui_thread = thread_observation(&mut opted_in)?;
        let ready = opted_in.phase(WAIT)?;
        ready.correlate(&request, Phase::Ready)?;
        assert_eq!(opted_in.line()?, "active");
        let (window, before, after) = window_observation(&mut opted_in)?;
        assert!(ready.qpc <= before && before <= after);
        let rect = check_window(window, &opted_in, gui_thread, *secondary)?;
        assert!(rect.left >= bounds.left && rect.top >= bounds.top);
        assert!(rect.right <= bounds.right && rect.bottom <= bounds.bottom);
        assert_eq!(
            rect.right - rect.left,
            baseline_rect.right - baseline_rect.left
        );
        assert_eq!(
            rect.bottom - rect.top,
            baseline_rect.bottom - baseline_rect.top
        );
        assert_eq!(
            available(&opted_in.reply)?,
            0,
            "unsolicited release response"
        );
        assert_eq!(window_policy_style(window), expected_style);
        let sent = qpc()?;
        opted_in.request.write_all(&[RELEASE])?;
        let released = opted_in.phase(WAIT)?;
        released.correlate(&request, Phase::Released)?;
        let line = opted_in.line()?;
        let polled: u64 = line
            .strip_prefix("polled ")
            .expect("GUI thread acknowledged release")
            .parse()?;
        assert!(after <= sent && sent <= released.qpc && released.qpc <= polled);
        check_window(window, &opted_in, gui_thread, *secondary)?;
        assert_eq!(window_policy_style(window), baseline_style);
        println!(
            "{machine:?} pid={} flags={flags:#x} monitor={bounds:?} first=[{},{},{},{}] QPC ready={} window={before}..{after} sent={sent} released={} polled={polled}",
            request.pid, rect.left, rect.top, rect.right, rect.bottom, ready.qpc, released.qpc
        );
        opted_in.stop()?;
    }

    for invalid in ["version", "pid", "birth", "machine", "bounds"] {
        let mut child = Child::launch(&fixture, true, false)?;
        let mut request = child.request(machine, bounds)?;
        match invalid {
            "pid" => request.pid ^= 0x8000_0000,
            "birth" => request.birth ^= 1,
            "machine" => {
                request.machine = match machine {
                    Machine::X64 => Machine::Arm64,
                    Machine::Arm64 => Machine::X64,
                    #[cfg(feature = "abi-fixture-matrix")]
                    Machine::X86 | Machine::Arm64Ec => Machine::Arm64,
                };
            }
            "bounds" => request.bounds.left += 1,
            _ => {}
        }
        let mut record = request.encode()?;
        if invalid == "version" {
            record[4] ^= 0x7f;
        }
        child.request.write_all(&record)?;
        child.resume()?;
        thread_observation(&mut child)?;
        assert_eq!(child.line()?, "rejected", "{invalid} must fail startup");
        assert_eq!(
            child.phase(WAIT).unwrap_err().raw_os_error(),
            Some(ERROR_BROKEN_PIPE as i32)
        );
        child.stop()?;
        println!("Rejected {invalid} without Ready");
    }

    let mut stalled = Child::launch(&fixture, true, true)?;
    let request = stalled.request(machine, bounds)?;
    stalled.request.write_all(&request.encode()?)?;
    stalled.resume()?;
    thread_observation(&mut stalled)?;
    assert_eq!(
        stalled
            .phase(Duration::from_millis(250))
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut
    );
    assert_eq!(
        unsafe { WaitForSingleObject(stalled.process.as_raw_handle(), 0) },
        WAIT_TIMEOUT
    );
    stalled.stop()?;
    println!("The job terminated its fixture after the readiness deadline");
    Ok(())
}
