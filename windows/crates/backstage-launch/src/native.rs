mod target;
mod windows;

use super::*;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::Packaging::Appx::GetPackageFullName;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub use target::{classify, resolve};
pub use windows::{AdoptedWindow, AppOwnership, WindowRestore, foreground_window, order_windows};

struct Handle(OwnedHandle);

impl Handle {
    fn new(raw: HANDLE, operation: &'static str) -> Result<Self, LaunchError> {
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            return Err(system(operation));
        }
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(raw) }))
    }

    fn raw(&self) -> HANDLE {
        self.0.as_raw_handle()
    }
}

fn system(operation: &'static str) -> LaunchError {
    LaunchError::System {
        operation,
        source: io::Error::last_os_error(),
    }
}

fn checked(success: i32, operation: &'static str) -> Result<(), LaunchError> {
    if success == 0 {
        Err(system(operation))
    } else {
        Ok(())
    }
}

fn wide(value: &OsStr) -> Result<Vec<u16>, LaunchError> {
    let mut units: Vec<_> = value.encode_wide().collect();
    if units.contains(&0) {
        return Err(LaunchError::Invalid("embedded NUL in launch input".into()));
    }
    units.push(0);
    Ok(units)
}

fn nul_trim(units: &[u16]) -> &[u16] {
    let end = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());
    &units[..end]
}

fn command_line(executable: &Path, options: &LaunchOptions) -> Result<Vec<u16>, LaunchError> {
    let mut output = Vec::new();
    for arg in std::iter::once(executable.as_os_str())
        .chain(options.args.iter().map(OsString::as_os_str))
        .chain(options.open.iter().map(OsString::as_os_str))
    {
        if !output.is_empty() {
            output.push(b' ' as u16);
        }
        quote_argument(nul_trim(&wide(arg)?), &mut output);
    }
    if output.len() >= 32767 {
        return Err(LaunchError::Invalid(
            "the Windows command line exceeds 32767 UTF-16 units".into(),
        ));
    }
    output.push(0);
    Ok(output)
}

fn environment(values: &BTreeMap<OsString, OsString>) -> Result<Vec<u16>, LaunchError> {
    use windows_sys::Win32::Globalization::CompareStringOrdinal;
    let mut ordered = Vec::new();
    for (key, value) in values {
        let key = wide(key)?;
        if key.len() == 1 || key.contains(&(b'=' as u16)) {
            return Err(LaunchError::Invalid(
                "invalid environment variable name".into(),
            ));
        }
        ordered.push((key, wide(value)?));
    }
    fn compare(left: &[u16], right: &[u16]) -> i32 {
        unsafe {
            CompareStringOrdinal(
                left.as_ptr(),
                left.len() as i32,
                right.as_ptr(),
                right.len() as i32,
                1,
            )
        }
    }
    ordered.sort_by(|(left, _), (right, _)| (compare(left, right) - 2).cmp(&0));
    if ordered
        .windows(2)
        .any(|pair| compare(&pair[0].0, &pair[1].0) == 2)
    {
        return Err(LaunchError::Invalid(
            "duplicate Windows environment variable name".into(),
        ));
    }
    let mut output = Vec::new();
    for (mut key, value) in ordered {
        key.pop();
        output.extend(key);
        output.push(b'=' as u16);
        output.extend(value);
    }
    if output.is_empty() {
        output.push(0);
    }
    output.push(0);
    Ok(output)
}

struct StartupAttributes {
    _storage: Vec<usize>,
    raw: LPPROC_THREAD_ATTRIBUTE_LIST,
}

impl StartupAttributes {
    fn new(count: u32) -> Result<Self, LaunchError> {
        let mut size = 0;
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size) };
        let mut storage = vec![0; size.div_ceil(size_of::<usize>())];
        let raw = storage.as_mut_ptr().cast();
        checked(
            unsafe { InitializeProcThreadAttributeList(raw, count, 0, &mut size) },
            "initialize startup attributes",
        )?;
        Ok(Self {
            _storage: storage,
            raw,
        })
    }

    fn set_handles(
        &self,
        attribute: u32,
        handles: &[HANDLE],
        operation: &'static str,
    ) -> Result<(), LaunchError> {
        checked(
            unsafe {
                UpdateProcThreadAttribute(
                    self.raw,
                    0,
                    attribute as usize,
                    handles.as_ptr().cast(),
                    std::mem::size_of_val(handles),
                    null_mut(),
                    null_mut(),
                )
            },
            operation,
        )
    }
}

struct RedirectedIo {
    stdin: Handle,
    log: Handle,
}

impl RedirectedIo {
    fn open(path: &Path) -> Result<Self, LaunchError> {
        if !path.is_absolute() {
            return Err(LaunchError::Invalid(
                "the launch log path must be absolute".into(),
            ));
        }
        let stdin = std::fs::File::open("NUL").map_err(|source| LaunchError::System {
            operation: "open NUL stdin",
            source,
        })?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|source| LaunchError::System {
                operation: "open launch log",
                source,
            })?;
        Ok(Self {
            stdin: inheritable(&stdin)?,
            log: inheritable(&log)?,
        })
    }
}

fn inheritable(file: &std::fs::File) -> Result<Handle, LaunchError> {
    let current = unsafe { GetCurrentProcess() };
    let mut duplicate = null_mut();
    checked(
        unsafe {
            DuplicateHandle(
                current,
                file.as_raw_handle(),
                current,
                &mut duplicate,
                0,
                1,
                DUPLICATE_SAME_ACCESS,
            )
        },
        "duplicate child standard handle",
    )?;
    Handle::new(duplicate, "claim child standard handle")
}

impl Drop for StartupAttributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.raw) };
    }
}

pub fn launch_display(
    target: &Target,
    options: &LaunchOptions,
    monitor: Monitor,
    hook: Option<&dyn Hook>,
) -> Result<ManagedProcess, LaunchError> {
    let Target::Executable(executable) = target else {
        return Err(LaunchError::Refused(
            "only native executables can use display mode",
        ));
    };
    if let Eligibility::IsolatedOnly(reason) = options.eligibility {
        return Err(LaunchError::Refused(reason));
    }
    if !executable.is_absolute() || !options.cwd.is_absolute() {
        return Err(LaunchError::Invalid(
            "display mode requires absolute executable and working directory paths".into(),
        ));
    }

    let executable = executable
        .canonicalize()
        .map_err(|source| LaunchError::System {
            operation: "resolve executable",
            source,
        })?;
    if !executable
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(LaunchError::Refused(
            "only native executables can use display mode",
        ));
    }
    use std::os::windows::fs::OpenOptionsExt;
    let _image_lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&executable)
        .map_err(|source| LaunchError::System {
            operation: "open launch image",
            source,
        })?;
    let eligible = crate::classify(
        &Target::Executable(executable.clone()),
        options.project_root.as_deref(),
        options.eligibility == Eligibility::Hooked,
        hook,
    )?;
    if eligible != options.eligibility {
        return Err(LaunchError::Refused(match eligible {
            Eligibility::IsolatedOnly(reason) => reason,
            _ => "launch eligibility changed",
        }));
    }
    if privileged(unsafe { GetCurrentProcess() })? {
        return Err(LaunchError::Refused(
            "display launches require a non-elevated daemon",
        ));
    }
    let monitor_identity = windows::validate_monitor(monitor, false)?;
    let image = wide(executable.as_os_str())?;
    let cwd = wide(options.cwd.as_os_str())?;
    let mut command = command_line(&executable, options)?;
    let env = environment(&options.env)?;
    let job = Arc::new(Handle::new(
        unsafe { CreateJobObjectW(null(), null()) },
        "create launch job",
    )?);
    kill_on_close(&job, true)?;

    let redirected = options.log.as_deref().map(RedirectedIo::open).transpose()?;
    let handles = redirected.as_ref().map(|io| [io.stdin.raw(), io.log.raw()]);
    let job_handles = [job.raw()];
    let attributes = StartupAttributes::new(1 + u32::from(redirected.is_some()))?;
    attributes.set_handles(
        PROC_THREAD_ATTRIBUTE_JOB_LIST,
        &job_handles,
        "assign launch job at creation",
    )?;
    let mut startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: size_of::<STARTUPINFOEXW>() as u32,
            dwX: monitor.left as u32,
            dwY: monitor.top as u32,
            dwFlags: STARTF_USESHOWWINDOW | STARTF_USEPOSITION | STARTF_UNTRUSTEDSOURCE,
            wShowWindow: SW_HIDE as u16,
            ..Default::default()
        },
        lpAttributeList: attributes.raw,
    };
    if let Some(handles) = &handles {
        attributes.set_handles(
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            handles,
            "limit inherited standard handles",
        )?;
        startup.StartupInfo.dwFlags |= STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = handles[0];
        startup.StartupInfo.hStdOutput = handles[1];
        startup.StartupInfo.hStdError = handles[1];
    }
    let mut information = PROCESS_INFORMATION::default();
    let created = unsafe {
        CreateProcessW(
            image.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            i32::from(redirected.is_some()),
            CREATE_SUSPENDED
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            env.as_ptr().cast(),
            cwd.as_ptr(),
            &startup.StartupInfo,
            &mut information,
        )
    };
    if created == 0 {
        let error = system("create suspended process");
        return match &error {
            LaunchError::System { source, .. }
                if source.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED as i32) =>
            {
                Err(LaunchError::Refused(
                    "elevated applications require isolated mode",
                ))
            }
            _ => Err(error),
        };
    }
    drop(attributes);
    drop(redirected);
    let process = Handle::new(information.hProcess, "claim launch process")?;
    let thread = Handle::new(information.hThread, "claim launch thread")?;
    let identity = process_identity(process.raw(), information.dwProcessId)?;
    if privileged(process.raw())? {
        return Err(LaunchError::Refused(
            "elevated or UIAccess applications require isolated mode",
        ));
    }
    let mut package_size = 0;
    let package = unsafe { GetPackageFullName(process.raw(), &mut package_size, null_mut()) };
    if package != APPMODEL_ERROR_NO_PACKAGE {
        return Err(LaunchError::Refused(
            "packaged or unverified processes require isolated mode",
        ));
    }
    let hooked = if eligible == Eligibility::Hooked {
        let hook = hook.ok_or(LaunchError::Refused("the launch hook is unavailable"))?;
        Some(hook.attach(
            identity,
            process.raw() as usize,
            thread.raw() as usize,
            monitor,
            options,
        )?)
    } else {
        None
    };
    let tracker = windows::Tracker::start(
        job.clone(),
        monitor,
        monitor_identity,
        eligible == Eligibility::BestEffort,
        options.taskbar,
    )?;
    if windows::validate_monitor(monitor, false)? != monitor_identity {
        return Err(LaunchError::Refused(
            "the hidden monitor changed before launch",
        ));
    }
    if unsafe { ResumeThread(thread.raw()) } != 1 {
        return Err(system("resume launch process"));
    }

    // Detect early forwarding while allowing a launcher to leave its real app in the job.
    let deadline = Instant::now() + Duration::from_millis(350);
    while Instant::now() < deadline {
        if !job_is_running(&job)? {
            if target::same_executable_running(&executable, Some(job.raw()))? {
                return Err(LaunchError::Forwarded);
            }
            let mut code = 0;
            checked(
                unsafe { GetExitCodeProcess(process.raw(), &mut code) },
                "read launcher exit code",
            )?;
            return Err(LaunchError::Invalid(format!(
                "launch process exited before creating a window (exit code {code})"
            )));
        }
        if tracker.has_window()? {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(ManagedProcess {
        identity,
        _process: process,
        job: Some(job),
        ownership_lifetime: Some(Arc::new(())),
        tracker,
        hooked,
    })
}

fn privileged(process: HANDLE) -> Result<bool, LaunchError> {
    let mut raw = null_mut();
    checked(
        unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) },
        "open process token",
    )?;
    let token = Handle::new(raw, "open process token")?;
    for kind in [TokenElevation, TokenUIAccess] {
        let mut value = 0u32;
        let mut returned = 0;
        checked(
            unsafe {
                GetTokenInformation(
                    token.raw(),
                    kind,
                    (&mut value as *mut u32).cast(),
                    size_of::<u32>() as u32,
                    &mut returned,
                )
            },
            "inspect process token",
        )?;
        if value != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn process_is_elevated(pid: u32) -> Result<bool, LaunchError> {
    let process = query_process(pid)?;
    privileged(process.raw())
}

pub fn process_image(pid: u32) -> Result<PathBuf, LaunchError> {
    let process = query_process(pid)?;
    process_image_for_handle(&process)
}

fn query_process(pid: u32) -> Result<Handle, LaunchError> {
    Handle::new(
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) },
        "open process",
    )
}

fn process_image_for_handle(process: &Handle) -> Result<PathBuf, LaunchError> {
    let mut path = vec![0u16; 32768];
    let mut size = path.len() as u32;
    checked(
        unsafe { QueryFullProcessImageNameW(process.raw(), 0, path.as_mut_ptr(), &mut size) },
        "query executable image path",
    )?;
    Ok(PathBuf::from(OsString::from_wide(&path[..size as usize])))
}

fn process_identity(process: HANDLE, pid: u32) -> Result<ProcessIdentity, LaunchError> {
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    checked(
        unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) },
        "read process identity",
    )?;
    Ok(ProcessIdentity {
        pid,
        created_at: (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
    })
}

fn job_process_identity(job: &Handle, pid: u32) -> Result<Option<ProcessIdentity>, LaunchError> {
    let process = Handle::new(
        unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        },
        "open launch job process",
    );
    let process = match process {
        Ok(process) => process,
        Err(LaunchError::System { source, .. })
            if source.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let mut member = 0;
    checked(
        unsafe { IsProcessInJob(process.raw(), job.raw(), &mut member) },
        "verify process belongs to launch job",
    )?;
    if member == 0 {
        return Ok(None);
    }
    let identity = process_identity(process.raw(), pid)?;
    match unsafe { WaitForSingleObject(process.raw(), 0) } {
        WAIT_TIMEOUT => Ok(Some(identity)),
        WAIT_OBJECT_0 => Ok(None),
        _ => Err(system("verify launch job process is running")),
    }
}

fn kill_on_close(job: &Handle, enabled: bool) -> Result<(), LaunchError> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    checked(
        unsafe {
            QueryInformationJobObject(
                job.raw(),
                JobObjectExtendedLimitInformation,
                (&mut limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                null_mut(),
            )
        },
        "read launch job limits",
    )?;
    limits.BasicLimitInformation.LimitFlags &= !JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if enabled {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    }
    checked(
        unsafe {
            SetInformationJobObject(
                job.raw(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        },
        "update launch job limits",
    )
}

fn job_is_running(job: &Handle) -> Result<bool, LaunchError> {
    let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    checked(
        unsafe {
            QueryInformationJobObject(
                job.raw(),
                JobObjectBasicAccountingInformation,
                (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                null_mut(),
            )
        },
        "read launch job status",
    )?;
    Ok(accounting.ActiveProcesses != 0)
}

fn job_pids(job: &Handle) -> Result<Vec<u32>, LaunchError> {
    let mut capacity = 16;
    loop {
        let bytes =
            size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() + (capacity - 1) * size_of::<usize>();
        let mut buffer = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let success = unsafe {
            QueryInformationJobObject(
                job.raw(),
                JobObjectBasicProcessIdList,
                buffer.as_mut_ptr().cast(),
                bytes as u32,
                null_mut(),
            )
        };
        let list = buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
        if success != 0 {
            let count = unsafe { (*list).NumberOfProcessIdsInList } as usize;
            if count > capacity {
                return Err(LaunchError::Invalid(
                    "invalid process list returned by the launch job".into(),
                ));
            }
            let start = unsafe { std::ptr::addr_of!((*list).ProcessIdList).cast::<usize>() };
            let pids = unsafe { std::slice::from_raw_parts(start, count) };
            return Ok(pids.iter().map(|&pid| pid as u32).collect());
        }
        let error = system("enumerate launch job processes");
        if !matches!(&error, LaunchError::System { source, .. } if source.raw_os_error() == Some(ERROR_MORE_DATA as i32))
            || capacity >= 1 << 20
        {
            return Err(error);
        }
        capacity *= 2;
    }
}

pub struct ManagedProcess {
    identity: ProcessIdentity,
    _process: Handle,
    job: Option<Arc<Handle>>,
    ownership_lifetime: Option<Arc<()>>,
    tracker: windows::Tracker,
    hooked: Option<Box<dyn HookSession>>,
}

impl Drop for ManagedProcess {
    fn drop(&mut self) {
        self.ownership_lifetime = None;
        if let Some(job) = self.job.as_ref() {
            // Detaching a stalled tracker must not leave its job running.
            unsafe { TerminateJobObject(job.raw(), 1) };
        }
    }
}

impl ManagedProcess {
    pub fn pid(&self) -> u32 {
        self.identity.pid
    }
    pub fn identity(&self) -> ProcessIdentity {
        self.identity
    }
    pub fn birth(&self) -> u64 {
        self.identity.created_at
    }

    pub fn is_running(&self) -> Result<bool, LaunchError> {
        self.job().and_then(job_is_running)
    }

    pub fn windows(&self) -> Result<Vec<Window>, LaunchError> {
        windows::job_windows(self.job()?)
    }

    pub fn pids(&self) -> Result<Vec<u32>, LaunchError> {
        job_pids(self.job()?)
    }

    pub fn ownership(&self) -> AppOwnership {
        AppOwnership::job(
            self.job.as_ref().map_or_else(Weak::new, Arc::downgrade),
            self.ownership_lifetime
                .as_ref()
                .map_or_else(Weak::new, Arc::downgrade),
        )
    }

    pub fn quit(&self) -> Result<(), LaunchError> {
        let job = self.job()?;
        let found = windows::job_windows(job)?;
        if found.is_empty() && job_is_running(job)? {
            return Err(LaunchError::Refused(
                "the app has no window to close gracefully",
            ));
        }
        for window in found {
            windows::close_job_window(job, window.hwnd)?;
        }
        Ok(())
    }

    pub fn focus_window(&self, hwnd: usize) -> Result<(), LaunchError> {
        windows::raise_job_window(self.job()?, hwnd)
    }

    pub fn close_window(&self, hwnd: usize) -> Result<(), LaunchError> {
        windows::close_job_window(self.job()?, hwnd)
    }

    pub fn resize_window(&self, hwnd: usize, width: i32, height: i32) -> Result<(), LaunchError> {
        let tracking = self.tracker.lock()?;
        windows::resize_job_window(self.job()?, hwnd, width, height, tracking.monitor())
    }

    pub fn force(&self) -> Result<(), LaunchError> {
        checked(
            unsafe { TerminateJobObject(self.job()?.raw(), 1) },
            "terminate launch job",
        )
    }

    pub fn move_to(&mut self, destination: Monitor) -> Result<(), LaunchError> {
        self.rehome(destination, false)
    }

    pub fn maintain(&mut self, monitor: Monitor) -> Result<(), LaunchError> {
        self.rehome(monitor, false)
    }

    pub fn hide(&self) -> Result<(), LaunchError> {
        self.tracker.lock()?.hide(self.job()?)
    }

    pub fn resume(&mut self, monitor: Monitor) -> Result<(), LaunchError> {
        self.rehome(monitor, true)
    }

    fn rehome(&mut self, destination: Monitor, resume: bool) -> Result<(), LaunchError> {
        let job = self
            .job
            .as_deref()
            .ok_or(LaunchError::Refused("the app has already been released"))?;
        let mut tracking = self.tracker.lock()?;
        let previous = tracking.monitor();
        let identity = windows::validate_monitor(destination, false)?;
        let changed = previous != destination;
        if changed && let Some(hook) = self.hooked.as_mut() {
            hook.move_to(destination)?;
        }
        let placement = if resume && tracking.paused() {
            tracking.resume(job, destination, identity)
        } else {
            tracking.rehome(job, destination, identity)
        };
        if let Err(error) = placement {
            if changed
                && let Some(hook) = self.hooked.as_mut()
                && let Err(rollback) = hook.move_to(previous)
            {
                return Err(rollback_error(error, rollback));
            }
            return Err(error);
        }
        Ok(())
    }

    pub fn show(
        &mut self,
        destination: Monitor,
        mut effects: Option<&mut dyn ReleaseEffects>,
    ) -> Result<(), LaunchError> {
        windows::validate_monitor(destination, true)?;
        let job = self
            .job
            .as_ref()
            .ok_or(LaunchError::Refused("the app has already been released"))?;
        let mut tracking = self.tracker.lock()?;
        let mut hook_released = false;
        let mut effects_released = false;
        kill_on_close(job, false)?;
        let result = (|| {
            if let Some(hook) = self.hooked.as_mut() {
                hook_released = true;
                hook.release()?;
            }
            if let Some(effects) = effects.as_deref_mut() {
                effects_released = true;
                effects.release()?;
            }
            tracking.release(job, destination)
        })();
        if let Err(original) = result {
            let mut error = original;
            if effects_released
                && let Some(effects) = effects
                && let Err(rollback) = effects.restore()
            {
                error = rollback_error(error, rollback);
            }
            if hook_released
                && let Some(hook) = self.hooked.as_mut()
                && let Err(rollback) = hook.restore()
            {
                error = rollback_error(error, rollback);
            }
            if let Err(rollback) = kill_on_close(job, true) {
                error = rollback_error(error, rollback);
            }
            return Err(error);
        }
        drop(tracking);
        self.ownership_lifetime = None;
        self.tracker.stop();
        self.hooked = None;
        self.job = None;
        Ok(())
    }

    fn job(&self) -> Result<&Handle, LaunchError> {
        self.job
            .as_deref()
            .ok_or(LaunchError::Refused("the app has already been released"))
    }
}

fn rollback_error(original: LaunchError, rollback: LaunchError) -> LaunchError {
    LaunchError::Rollback {
        original: Box::new(original),
        rollback: Box::new(rollback),
    }
}
