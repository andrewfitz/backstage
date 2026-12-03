use crate::desktop::{checked, require_interactive_user};
use crate::protocol::{Mode, config};
use backstage_fixture_hook::CHANNEL_ENV;
use backstage_fixture_hook::wire::{Bounds, Machine, Phase, RESPONSE_LEN, Request, Response};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, FILETIME, HANDLE, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, POINT, SetHandleInformation, WAIT_OBJECT_0,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_TYPE_PIPE, GetFileType,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetExitCodeProcess, GetProcessTimes, INFINITE, InitializeProcThreadAttributeList,
    IsWow64Process2, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
    QueryFullProcessImageNameW, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

// Keep the controller's launch mechanics aligned with the WS5 native fixture test.
fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn pipe(parent_reads: bool) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        bInheritHandle: 1,
        ..Default::default()
    };
    let (mut reader, mut writer) = (null_mut(), null_mut());
    checked(unsafe { CreatePipe(&mut reader, &mut writer, &attributes, 0) })?;
    let (reader, writer) = (owned(reader)?, owned(writer)?);
    let (parent, child) = if parent_reads {
        (reader, writer)
    } else {
        (writer, reader)
    };
    checked(unsafe { SetHandleInformation(parent.as_raw_handle(), HANDLE_FLAG_INHERIT, 0) })?;
    Ok((parent, child))
}

fn standard_pipe(which: u32) -> io::Result<OwnedHandle> {
    let original = unsafe { GetStdHandle(which) };
    if original.is_null()
        || original == INVALID_HANDLE_VALUE
        || unsafe { GetFileType(original) } != FILE_TYPE_PIPE
    {
        return Err(io::Error::other(
            "launch with redirected stdin, stdout, and stderr pipes",
        ));
    }
    let process = unsafe { GetCurrentProcess() };
    let mut duplicate = null_mut();
    checked(unsafe {
        DuplicateHandle(
            process,
            original,
            process,
            &mut duplicate,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    })?;
    owned(duplicate)
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new(handles: &[HANDLE]) -> io::Result<Self> {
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
                attributes.0.as_mut_ptr().cast(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                size_of_val(handles),
                null_mut(),
                null(),
            )
        })?;
        Ok(attributes)
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
    }
}

fn environment(hook: Option<(&OwnedHandle, &OwnedHandle)>) -> io::Result<Vec<u16>> {
    let system_root = std::env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::other("SystemRoot is required for the fixture environment"))?;
    let mut block = Vec::new();
    if let Some((command, reply)) = hook {
        block.extend(
            format!(
                "{CHANNEL_ENV}={:x}:{:x}",
                command.as_raw_handle() as usize,
                reply.as_raw_handle() as usize
            )
            .encode_utf16(),
        );
        block.push(0);
    }
    block.extend("SystemRoot=".encode_utf16());
    block.extend(system_root.encode_wide());
    block.extend([0, 0]);
    Ok(block)
}

fn machine(process: HANDLE) -> io::Result<Machine> {
    let (mut process_machine, mut native_machine) = (0, 0);
    checked(unsafe { IsWow64Process2(process, &mut process_machine, &mut native_machine) })?;
    if process_machine != 0 {
        return Err(io::Error::other(
            "E8 requires matching native Windows binaries",
        ));
    }
    Machine::try_from(native_machine).map_err(io::Error::other)
}

fn test_output(x: i32, y: i32) -> io::Result<Bounds> {
    let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if monitor.is_null()
        || unsafe { GetMonitorInfoW(monitor, &mut info) } == 0
        || info.dwFlags & MONITORINFOF_PRIMARY != 0
    {
        return Err(io::Error::other(
            "select a point on the existing non-primary test output",
        ));
    }
    let rect = info.rcMonitor;
    Ok(Bounds {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    })
}

fn job() -> io::Result<OwnedHandle> {
    let job = owned(unsafe { CreateJobObjectW(null(), null()) })?;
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
    Ok(job)
}

fn handshake(
    child: HANDLE,
    pid: u32,
    bounds: Bounds,
    command: OwnedHandle,
    reply: OwnedHandle,
) -> io::Result<(File, File)> {
    let (mut created, mut exited, mut kernel, mut user) = Default::default();
    checked(unsafe { GetProcessTimes(child, &mut created, &mut exited, &mut kernel, &mut user) })?;
    let FILETIME {
        dwHighDateTime,
        dwLowDateTime,
    } = created;
    let mut capability = [0; 16];
    let rng = unsafe {
        BCryptGenRandom(
            null_mut(),
            capability.as_mut_ptr(),
            16,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if rng < 0 {
        return Err(io::Error::other(format!(
            "fixture capability generation failed: {rng:#x}"
        )));
    }
    let request = Request {
        capability,
        birth: (u64::from(dwHighDateTime) << 32) | u64::from(dwLowDateTime),
        pid,
        machine: machine(child)?,
        flags: 0,
        bounds,
    };
    let mut command = File::from(command);
    command.write_all(&request.encode().map_err(io::Error::other)?)?;
    let mut reply = File::from(reply);
    let mut record = [0; RESPONSE_LEN];
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut count = 0;
        checked(unsafe {
            PeekNamedPipe(
                reply.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut count,
                null_mut(),
            )
        })?;
        if count >= RESPONSE_LEN as u32 {
            if count != RESPONSE_LEN as u32 {
                return Err(io::Error::other(
                    "unexpected fixture hook acknowledgment length",
                ));
            }
            break;
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "fixture hook did not acknowledge startup",
            ));
        }
        thread::sleep(Duration::from_millis(5));
    }
    reply.read_exact(&mut record)?;
    Response::decode(&record)
        .and_then(|reply| reply.correlate(&request, Phase::Ready))
        .map_err(io::Error::other)?;
    // The command endpoint remains open while the hook is active; no release
    // is sent during measurement.
    Ok((command, reply))
}

pub fn run() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let config = config(&args)?;
    require_interactive_user()?;
    checked(unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })?;
    let bounds = test_output(config.x, config.y)?;
    let expected_machine = machine(unsafe { GetCurrentProcess() })?;
    let fixture = std::env::current_exe()?.with_file_name("e8-fixture.exe");
    let metadata = std::fs::symlink_metadata(&fixture)?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other(
            "expected a regular sibling e8-fixture.exe",
        ));
    }

    let stdin = standard_pipe(STD_INPUT_HANDLE)?;
    let stdout = standard_pipe(STD_OUTPUT_HANDLE)?;
    let stderr = standard_pipe(STD_ERROR_HANDLE)?;
    let mut inherited = vec![
        stdin.as_raw_handle(),
        stdout.as_raw_handle(),
        stderr.as_raw_handle(),
    ];
    let hook = config
        .mode
        .cooperative()
        .then(|| -> io::Result<_> { Ok((pipe(false)?, pipe(true)?)) })
        .transpose()?;
    let child_hook = hook
        .as_ref()
        .map(|((_, command), (_, reply))| (command, reply));
    if let Some((command, reply)) = child_hook {
        inherited.extend([command.as_raw_handle(), reply.as_raw_handle()]);
    }
    let environment = environment(child_hook)?;
    let mut attributes = Attributes::new(&inherited)?;
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = stdin.as_raw_handle();
    startup.StartupInfo.hStdOutput = stdout.as_raw_handle();
    startup.StartupInfo.hStdError = stderr.as_raw_handle();
    startup.lpAttributeList = attributes.0.as_mut_ptr().cast();

    let app: Vec<u16> = fixture.as_os_str().encode_wide().chain([0]).collect();
    // All variable arguments have already been validated by config().
    let command_line = format!(
        "e8-fixture.exe --run-nonce {} --mode {} --x {} --y {}",
        config.nonce,
        config.mode.name(),
        config.x,
        config.y
    );
    let mut command_line: Vec<u16> = OsStr::new(&command_line).encode_wide().chain([0]).collect();
    let job = job()?;
    let mut info = PROCESS_INFORMATION::default();
    checked(unsafe {
        CreateProcessW(
            app.as_ptr(),
            command_line.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_NO_WINDOW
                | CREATE_SUSPENDED
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            environment.as_ptr().cast(),
            null(),
            &startup.StartupInfo,
            &mut info,
        )
    })?;
    drop((stdin, stdout, stderr));
    let process = owned(info.hProcess)?;
    let thread = owned(info.hThread)?;
    if let Err(error) =
        checked(unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) })
    {
        unsafe { TerminateProcess(process.as_raw_handle(), 1) };
        return Err(error);
    }
    let mut image = vec![0_u16; 32_768];
    let mut length = image.len() as u32;
    checked(unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, image.as_mut_ptr(), &mut length)
    })?;
    let child_image = OsString::from_wide(&image[..length as usize]);
    if std::fs::canonicalize(child_image)? != std::fs::canonicalize(fixture)?
        || machine(process.as_raw_handle())? != expected_machine
    {
        return Err(io::Error::other("unexpected fixture image or architecture"));
    }
    let previous_suspend_count = unsafe { ResumeThread(thread.as_raw_handle()) };
    if previous_suspend_count != 1 {
        return Err(io::Error::other("expected a suspended fixture thread"));
    }
    if config.mode == Mode::PreShow {
        let mut stdout = io::stdout().lock();
        writeln!(
            stdout,
            "{}",
            serde_json::json!({
                "event":"launcher-resumed", "run_nonce":config.nonce,
                "fixture_pid":info.dwProcessId,"previous_suspend_count":previous_suspend_count,
                "private_job":true,
            })
        )?;
        stdout.flush()?;
    }
    let _channel = if let Some(((command, child_command), (reply, child_reply))) = hook {
        drop((child_command, child_reply));
        Some(handshake(
            process.as_raw_handle(),
            info.dwProcessId,
            bounds,
            command,
            reply,
        )?)
    } else {
        None
    };
    if unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    let mut exit = 0;
    checked(unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut exit) })?;
    if exit != 0 {
        return Err(io::Error::other(format!(
            "E8 fixture exited with code {exit}"
        )));
    }
    Ok(())
}
