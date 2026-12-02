mod native;

use crate::offline::Home;
use native::spawn_detached;
use serde::Deserialize;
use std::{
    ffi::{OsStr, OsString, c_void},
    fs::{self, File},
    io::{self, Read},
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    process, ptr,
    time::SystemTime,
};
use windows_sys::Win32::{
    Foundation::{HANDLE, MAX_PATH, WAIT_OBJECT_0},
    Security::{IsTokenRestricted, TOKEN_DUPLICATE, TOKEN_QUERY},
    System::{
        Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
        RemoteDesktop::ProcessIdToSessionId,
        SystemInformation::GetSystemDirectoryW,
        Threading::{
            GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken, WaitForSingleObject,
        },
    },
};

pub fn activate(home: &Home, exe: &Path) -> io::Result<StartupAttempt> {
    if !exe.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "backstage-tray.exe is missing from the installation",
        ));
    }
    let token = current_token()?;
    // SAFETY: token is a valid query handle for the current process.
    if unsafe { IsTokenRestricted(token.as_raw_handle()) } != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "restricted callers cannot start the Backstage daemon",
        ));
    }
    let mut session = 0;
    // SAFETY: session is writable and PID refers to this process.
    if unsafe { ProcessIdToSessionId(process::id(), &mut session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let environment = UserEnvironment::new(token.as_raw_handle())?.filtered_block();
    let attempt = StartupAttempt::new(&home.path);
    if session == 0 || backstage_ipc::process_is_elevated()? {
        activate_task(home, &environment)?;
        return Ok(attempt);
    }

    let args = if home.is_default {
        &[][..]
    } else {
        &[OsStr::new("--home"), home.path.as_os_str()][..]
    };
    spawn_detached(
        exe,
        exe.parent().expect("installed executable has a parent"),
        args,
        &environment,
    )?;
    Ok(attempt)
}

pub struct StartupAttempt {
    marker: PathBuf,
    started: Option<SystemTime>,
}

#[derive(Deserialize)]
struct StartupFailure {
    ok: bool,
    code: String,
}

impl StartupAttempt {
    fn new(home: &Path) -> Self {
        let marker = home.join("startup-error.json");
        let cleared = match fs::remove_file(&marker) {
            Ok(()) => true,
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        };
        Self {
            marker,
            started: cleared.then(SystemTime::now),
        }
    }

    pub fn diagnostic(self) -> Option<io::Error> {
        // Consult the marker only after connection timeout. Its fixed code is a hint
        // and cannot authenticate the endpoint or supply arbitrary output.
        let started = self.started?;
        let file = File::open(&self.marker).ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.modified().ok()? < started {
            return None;
        }
        let mut data = Vec::new();
        const MARKER_LIMIT: u64 = 4096;
        file.take(MARKER_LIMIT + 1).read_to_end(&mut data).ok()?;
        if data.len() as u64 > MARKER_LIMIT {
            return None;
        }
        let failure: StartupFailure = serde_json::from_slice(&data).ok()?;
        let message = match (failure.ok, failure.code.as_str()) {
            (false, "elevated-task") => {
                "the Backstage daemon task received an elevated token. Sign in to an unelevated Windows desktop and start Backstage there."
            }
            (false, "no-interactive-desktop") => {
                "the Backstage daemon task could not reach an interactive desktop. Sign in to the same Windows account and start Backstage there."
            }
            _ => return None,
        };
        Some(io::Error::new(io::ErrorKind::PermissionDenied, message))
    }
}

fn current_token() -> io::Result<OwnedHandle> {
    let mut token = ptr::null_mut();
    // SAFETY: GetCurrentProcess is a usable pseudo-handle and token is writable.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_DUPLICATE,
            &mut token,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful call returned an owned token handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

fn activate_task(home: &Home, environment: &[u16]) -> io::Result<()> {
    let system = system_directory()?;
    let scheduler = system.join("schtasks.exe");
    let name = backstage_ipc::daemon_task_name(&home.path, home.is_default)?;
    let task = spawn_detached(
        &scheduler,
        &system,
        &[OsStr::new("/Run"), OsStr::new("/TN"), OsStr::new(&name)],
        environment,
    )?;
    // The owned process handle remains valid through the wait and exit query.
    if unsafe { WaitForSingleObject(task.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    let mut code = 0;
    if unsafe { GetExitCodeProcess(task.as_raw_handle(), &mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if code != 0 {
        return Err(io::Error::other(
            "could not run the Backstage daemon task. Start Backstage once from the same user's interactive, unelevated desktop.",
        ));
    }
    Ok(())
}

fn system_directory() -> io::Result<PathBuf> {
    let mut buffer = [0; MAX_PATH as usize];
    // SAFETY: buffer points to MAX_PATH writable UTF-16 code units.
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    if length >= buffer.len() {
        return Err(io::Error::other(
            "Windows system directory path is too long",
        ));
    }
    Ok(PathBuf::from(OsString::from_wide(&buffer[..length])))
}

struct UserEnvironment(*mut c_void);

impl UserEnvironment {
    fn new(token: HANDLE) -> io::Result<Self> {
        let mut environment = ptr::null_mut();
        // SAFETY: environment is writable and token refers to the current process user.
        // A false inherit argument builds the baseline without invoking-shell variables.
        if unsafe { CreateEnvironmentBlock(&mut environment, token, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(environment))
    }

    fn filtered_block(&self) -> Vec<u16> {
        let mut block = Vec::new();
        let mut start = self.0.cast::<u16>();
        // CreateEnvironmentBlock provides the user's UTF-16 entries in Windows
        // environment order. Keep that order, dropping the same variables as
        // the previous Command path did.
        unsafe {
            while *start != 0 {
                let mut length = 0;
                while *start.add(length) != 0 {
                    length += 1;
                }
                let entry = std::slice::from_raw_parts(start, length);
                if let Some(delimiter) = entry.iter().position(|&unit| unit == u16::from(b'=')) {
                    let key = OsString::from_wide(&entry[..delimiter]);
                    if delimiter > 0
                        && !key
                            .to_string_lossy()
                            .to_ascii_uppercase()
                            .starts_with("BACKSTAGE_")
                    {
                        block.extend_from_slice(entry);
                        block.push(0);
                    }
                }
                start = start.add(length + 1);
            }
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        block
    }
}

impl Drop for UserEnvironment {
    fn drop(&mut self) {
        // SAFETY: self owns the block returned by CreateEnvironmentBlock.
        unsafe { DestroyEnvironmentBlock(self.0) };
    }
}
