use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, IsValidSid,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenElevation, TokenIntegrityLevel,
};
use windows_sys::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSGetActiveConsoleSessionId,
};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_READOBJECTS, GetProcessWindowStation, GetThreadDesktop,
    GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
};
use windows_sys::Win32::System::SystemServices::SECURITY_MANDATORY_MEDIUM_RID;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, OpenProcessToken,
};

pub fn checked(result: i32) -> io::Result<()> {
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn require_interactive_user() -> io::Result<()> {
    require_active_desktop()?;
    let mut token = null_mut();
    checked(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut elevation = 0_u32;
    let mut length = 0;
    checked(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of_val(&elevation) as u32,
            &mut length,
        )
    })?;
    if elevation != 0 || integrity(token.as_raw_handle())? != SECURITY_MANDATORY_MEDIUM_RID as u32 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "E8 requires an unelevated medium-integrity process",
        ));
    }
    Ok(())
}

fn integrity(token: HANDLE) -> io::Result<u32> {
    let mut length = 0;
    unsafe { GetTokenInformation(token, TokenIntegrityLevel, null_mut(), 0, &mut length) };
    if length < size_of::<TOKEN_MANDATORY_LABEL>() as u32 {
        return Err(io::Error::other("missing token integrity label"));
    }
    let mut buffer = vec![0_usize; (length as usize).div_ceil(size_of::<usize>())];
    checked(unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buffer.as_mut_ptr().cast(),
            size_of_val(buffer.as_slice()) as u32,
            &mut length,
        )
    })?;
    let label = unsafe { &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>() };
    let sid = label.Label.Sid;
    checked(unsafe { IsValidSid(sid) })?;
    let count = unsafe { *GetSidSubAuthorityCount(sid) };
    if count == 0 {
        return Err(io::Error::other("empty token integrity label SID"));
    }
    Ok(unsafe { *GetSidSubAuthority(sid, u32::from(count - 1)) })
}

fn has_name(object: HANDLE, expected: &str) -> io::Result<bool> {
    if object.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = [0_u16; 256];
    let mut length = 0;
    checked(unsafe {
        GetUserObjectInformationW(
            object,
            UOI_NAME,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut length,
        )
    })?;
    let text = buffer.split(|&unit| unit == 0).next().unwrap_or_default();
    Ok(text.iter().copied().eq(expected.encode_utf16()))
}

pub fn require_active_desktop() -> io::Result<()> {
    let mut session = 0;
    checked(unsafe { ProcessIdToSessionId(std::process::id(), &mut session) })?;
    if session == 0
        || session != unsafe { WTSGetActiveConsoleSessionId() }
        || !has_name(unsafe { GetProcessWindowStation() }, "WinSta0")?
        || !has_name(unsafe { GetThreadDesktop(GetCurrentThreadId()) }, "Default")?
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "E8 requires the active console's interactive default desktop",
        ));
    }
    let input = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    let is_default = has_name(input, "Default");
    if !input.is_null() {
        checked(unsafe { CloseDesktop(input) })?;
    }
    if !is_default? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "E8 requires Default to be the current input desktop",
        ));
    }
    Ok(())
}
