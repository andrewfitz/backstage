use std::ffi::{OsString, c_void};
use std::io;
use std::mem::size_of_val;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, FILETIME, HANDLE, LocalFree, WAIT_TIMEOUT};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, IsTokenRestricted, OWNER_SECURITY_INFORMATION, PSID, RevertToSelf,
    TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenIsAppContainer, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Pipes::{
    GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, ImpersonateNamedPipeClient,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessTimes, OpenProcess, OpenProcessToken,
    OpenThreadToken, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    WaitForSingleObject,
};

use super::{DaemonState, check, denied, owned, wide};

pub fn current_user_sid() -> io::Result<String> {
    let token = process_token(unsafe { GetCurrentProcess() })?;
    user_sid(&token)
}

pub fn process_is_elevated() -> io::Result<bool> {
    let token = process_token(unsafe { GetCurrentProcess() })?;
    Ok(token_u32(&token, TokenElevation)? != 0)
}

pub(super) fn current_start_time() -> io::Result<u64> {
    start_time(unsafe { GetCurrentProcess() })
}

pub(super) fn process_token(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    check(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })?;
    owned(token)
}

pub(super) fn start_time(process: HANDLE) -> io::Result<u64> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    check(unsafe { GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user) })?;
    Ok(u64::from(creation.dwHighDateTime) << 32 | u64::from(creation.dwLowDateTime))
}

pub(super) fn token_u32(
    token: &OwnedHandle,
    class: windows_sys::Win32::Security::TOKEN_INFORMATION_CLASS,
) -> io::Result<u32> {
    let mut value = 0u32;
    let mut written = 0;
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            (&mut value as *mut u32).cast(),
            size_of_val(&value) as u32,
            &mut written,
        )
    })?;
    Ok(value)
}

pub(super) fn user_sid(token: &OwnedHandle) -> io::Result<String> {
    // Word alignment accommodates TOKEN_USER. The buffer also holds its variable-length SID.
    let mut data = [0usize; 32];
    let mut written = 0;
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            data.as_mut_ptr().cast(),
            size_of_val(&data) as u32,
            &mut written,
        )
    })?;
    let user = unsafe { &*data.as_ptr().cast::<TOKEN_USER>() };
    sid_string(user.User.Sid)
}

pub(super) fn sid_string(sid: PSID) -> io::Result<String> {
    if sid.is_null() {
        return Err(denied("missing user SID"));
    }
    let mut text = null_mut();
    check(unsafe { ConvertSidToStringSidW(sid, &mut text) })?;
    let allocation = LocalAllocation(text.cast());
    let length = (0..)
        .find(|&offset| unsafe { *text.add(offset) == 0 })
        .expect("Windows returned a null-terminated SID");
    let result = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) });
    drop(allocation);
    Ok(result)
}

/// Owns an allocation returned by a Win32 API documented to use LocalFree.
pub(super) struct LocalAllocation(pub(super) *mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { LocalFree(self.0) };
        }
    }
}

pub(super) fn pipe_descriptor(sid: &str) -> io::Result<LocalAllocation> {
    let sddl = wide(&format!("O:{sid}D:P(A;;GA;;;{sid})"));
    let mut data = null_mut();
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut data,
            null_mut(),
        )
    })?;
    Ok(LocalAllocation(data))
}

pub(super) fn authenticate_client(
    pipe: &OwnedHandle,
    sid: &str,
    requested_pid: u32,
) -> io::Result<()> {
    let mut pid = 0;
    check(unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid) })?;
    if requested_pid != pid {
        return Err(denied(
            "Backstage request PID does not match its connection",
        ));
    }

    // The pipe token describes the sender of the most recent read. The CLI permits
    // identification, so it can be inspected without taking on its privileges.
    check(unsafe { ImpersonateNamedPipeClient(pipe.as_raw_handle()) })?;
    let token = {
        let mut token = null_mut();
        let result =
            check(unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) });
        // Revert even when OpenThreadToken failed.
        if unsafe { RevertToSelf() } == 0 {
            std::process::abort();
        }
        result?;
        owned(token)?
    };
    if user_sid(&token)? != sid
        || unsafe { IsTokenRestricted(token.as_raw_handle()) } != 0
        || token_u32(&token, TokenIsAppContainer)? != 0
    {
        return Err(denied(
            "Backstage requires an unrestricted same-user client",
        ));
    }
    Ok(())
}

pub(super) fn authenticate_server(
    pipe: &OwnedHandle,
    sid: &str,
    state: &DaemonState,
    installed_daemon: &Path,
) -> io::Result<()> {
    let mut owner = null_mut();
    let mut descriptor = null_mut();
    let status = unsafe {
        GetSecurityInfo(
            pipe.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    let _descriptor = LocalAllocation(descriptor);
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    if sid_string(owner)? != sid {
        return Err(denied("Backstage pipe belongs to a different user"));
    }

    let mut pid = 0;
    check(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) })?;
    if pid == 0 || pid != state.pid {
        return Err(denied(
            "Backstage pipe server PID does not match daemon.json",
        ));
    }
    let process =
        owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) })?;
    if start_time(process.as_raw_handle())? != state.started_at {
        return Err(denied(
            "Backstage daemon start time does not match daemon.json",
        ));
    }
    let installed_path = installed_daemon.canonicalize().map_err(|error| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("cannot verify installed Backstage daemon path: {error}"),
        )
    })?;
    if process_image(&process)?.canonicalize()?.as_os_str() != installed_path.as_os_str() {
        return Err(denied("Backstage pipe server is not the installed daemon"));
    }
    let token = process_token(process.as_raw_handle())?;
    if user_sid(&token)? != sid || token_u32(&token, TokenElevation)? != 0 {
        return Err(denied(
            "Backstage pipe server must run as the same unelevated user",
        ));
    }
    // Keep the process handle alive through all checks, and fail if it has exited.
    if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } != WAIT_TIMEOUT {
        return Err(denied("Backstage pipe server exited during authentication"));
    }
    Ok(())
}

pub(super) fn process_image(process: &OwnedHandle) -> io::Result<PathBuf> {
    let mut image = vec![0u16; 32_768];
    let mut length = image.len() as u32;
    check(unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, image.as_mut_ptr(), &mut length)
    })?;
    Ok(OsString::from_wide(&image[..length as usize]).into())
}
