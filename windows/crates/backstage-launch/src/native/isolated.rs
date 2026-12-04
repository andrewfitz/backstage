use super::*;
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSGetActiveConsoleSessionId,
};

/// A native launch owned by one stage job. Dropping the stage closes its jobs.
pub struct IsolatedProcess {
    identity: ProcessIdentity,
    _process: Handle,
    job: Arc<Handle>,
    lifetime: Arc<()>,
}

impl IsolatedProcess {
    pub const TERMINATION_TIMEOUT: Duration = Duration::from_secs(3);

    pub fn identity(&self) -> ProcessIdentity {
        self.identity
    }

    pub fn is_running(&self) -> Result<bool, LaunchError> {
        job_is_running(&self.job)
    }

    pub fn windows(&self) -> Result<Vec<Window>, LaunchError> {
        windows::job_windows(&self.job)
    }

    pub fn ownership(&self) -> AppOwnership {
        AppOwnership::job(Arc::downgrade(&self.job), Arc::downgrade(&self.lifetime))
    }

    pub fn quit(
        &self,
        force: bool,
        verify: &dyn Fn() -> Result<(), LaunchError>,
    ) -> Result<(), LaunchError> {
        if force {
            return self.terminate_until(Instant::now() + Self::TERMINATION_TIMEOUT, verify);
        }
        let windows = self.windows()?;
        if windows.is_empty() && self.is_running()? {
            return Err(LaunchError::Refused(
                "the app has no window to close gracefully",
            ));
        }
        for window in windows {
            verify()?;
            windows::close_job_window(&self.job, window.hwnd)?;
        }
        Ok(())
    }

    /// Terminate the owned job and confirm that all of its processes exited.
    /// Keep the job handle if either termination or verification fails.
    pub fn terminate_until(
        &self,
        deadline: Instant,
        verify: &dyn Fn() -> Result<(), LaunchError>,
    ) -> Result<(), LaunchError> {
        if !self.is_running()? {
            return Ok(());
        }
        verify()?;
        checked(
            unsafe { TerminateJobObject(self.job.raw(), 1) },
            "terminate isolated launch job",
        )?;
        while self.is_running()? {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(LaunchError::System {
                    operation: "wait for isolated launch job to empty",
                    source: io::Error::new(
                        io::ErrorKind::TimedOut,
                        "job still has active processes",
                    ),
                });
            }
            std::thread::sleep(Duration::from_millis(10).min(remaining));
        }
        Ok(())
    }
}

impl Drop for IsolatedProcess {
    fn drop(&mut self) {
        // On lost custody or unwind, request termination immediately. The
        // job's kill-on-close limit also applies when its last handle closes.
        let _ = unsafe { TerminateJobObject(self.job.raw(), 1) };
    }
}

/// The stage supplies the live authenticated child check. Native startup also
/// rejects the console, session zero and privileged tokens.
pub fn launch_isolated_guarded(
    target: &Target,
    options: &LaunchOptions,
    verify_child: &dyn Fn() -> Result<(), LaunchError>,
) -> Result<IsolatedProcess, LaunchError> {
    let verify = || {
        let mut session = 0;
        checked(
            unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) },
            "read stage process session",
        )?;
        if session == 0
            || session == unsafe { WTSGetActiveConsoleSessionId() }
            || privileged(unsafe { GetCurrentProcess() })?
        {
            return Err(LaunchError::Refused(
                "managed isolated launch requires the non-elevated child session",
            ));
        }
        verify_child()
    };
    verify()?;
    let Target::Executable(path) = target else {
        return Err(LaunchError::Refused(
            "isolated stage currently requires a native executable",
        ));
    };
    if !path.is_absolute() || !options.cwd.is_absolute() {
        return Err(LaunchError::Invalid(
            "isolated launch requires absolute executable and working directory paths".into(),
        ));
    }
    let executable = path.canonicalize().map_err(|source| LaunchError::System {
        operation: "resolve isolated executable",
        source,
    })?;
    if !executable
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(LaunchError::Refused(
            "isolated stage currently requires a native executable",
        ));
    }
    use std::os::windows::fs::OpenOptionsExt;
    let _image_lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&executable)
        .map_err(|source| LaunchError::System {
            operation: "open isolated executable",
            source,
        })?;
    target::preflight(&executable)?;
    if target::same_executable_running(&executable, None)? {
        return Err(LaunchError::Forwarded);
    }

    let SuspendedProcess {
        identity,
        process,
        thread,
        job,
    } = create_managed_suspended(&executable, options, None, None, &verify)?;
    resume_after_verification(&verify, || {
        if unsafe { ResumeThread(thread.raw()) } != 1 {
            return Err(system("resume isolated process"));
        }
        Ok(())
    })?;

    let deadline = Instant::now() + Duration::from_millis(350);
    while Instant::now() < deadline {
        verify()?;
        if !job_is_running(&job)? {
            if target::same_executable_running(&executable, Some(job.raw()))? {
                return Err(LaunchError::Forwarded);
            }
            return Err(LaunchError::Refused(
                "isolated launch exited before it could be registered",
            ));
        }
        if !windows::job_windows(&job)?.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    verify()?;
    Ok(IsolatedProcess {
        identity,
        _process: process,
        job,
        lifetime: Arc::new(()),
    })
}

/// Start with the user's normal environment. The transport process's environment
/// can contain connection details, so it must never be inherited.
pub fn user_environment(
    overrides: impl IntoIterator<Item = (OsString, OsString)>,
) -> Result<BTreeMap<OsString, OsString>, LaunchError> {
    let mut token = null_mut();
    checked(
        unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY | TOKEN_DUPLICATE,
                &mut token,
            )
        },
        "open user environment token",
    )?;
    let token = Handle::new(token, "claim user environment token")?;
    let mut block = null_mut();
    checked(
        unsafe { CreateEnvironmentBlock(&mut block, token.raw(), 0) },
        "create user environment",
    )?;
    struct Environment(*mut std::ffi::c_void);
    impl Drop for Environment {
        fn drop(&mut self) {
            unsafe { DestroyEnvironmentBlock(self.0) };
        }
    }
    let block = Environment(block);
    let mut values = BTreeMap::new();
    let mut entry = block.0.cast::<u16>();
    while unsafe { *entry != 0 } {
        let length = (0..).find(|&i| unsafe { *entry.add(i) == 0 }).unwrap();
        let units = unsafe { std::slice::from_raw_parts(entry, length) };
        if let Some(eq) = units
            .iter()
            .position(|&unit| unit == u16::from(b'='))
            .filter(|&eq| eq > 0)
        {
            values.insert(
                OsString::from_wide(&units[..eq]),
                OsString::from_wide(&units[eq + 1..]),
            );
        }
        entry = unsafe { entry.add(length + 1) };
    }
    for (key, value) in overrides {
        if let Some(previous) = values
            .keys()
            .find(|entry| entry.eq_ignore_ascii_case(&key))
            .cloned()
        {
            values.remove(&previous);
        }
        values.insert(key, value);
    }
    Ok(values)
}
