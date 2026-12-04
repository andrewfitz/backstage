use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    os::windows::{ffi::OsStringExt, io::AsRawHandle},
    path::{Path, PathBuf},
    ptr::null_mut,
};

use windows_sys::Win32::{
    Foundation::{
        CloseHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle,
        ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, FILETIME, HANDLE, INVALID_HANDLE_VALUE,
    },
    Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
    Storage::FileSystem::GetFinalPathNameByHandleW,
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{
            GetCurrentProcess, GetCurrentProcessId, GetProcessTimes, OpenProcess, OpenProcessToken,
            PROCESS_DUP_HANDLE, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    },
};

pub(super) struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

pub(super) fn require_elevated() -> io::Result<()> {
    require_elevated_process(unsafe { GetCurrentProcess() })
}

fn require_elevated_process(process: HANDLE) -> io::Result<()> {
    let mut raw = null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Handle(raw);
    let mut elevation = TOKEN_ELEVATION::default();
    let mut length = 0;
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if elevation.TokenIsElevated == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Backstage setup must be elevated",
        ));
    }
    Ok(())
}

fn visit_processes<T>(
    mut visit: impl FnMut(&PROCESSENTRY32W) -> io::Result<Option<T>>,
) -> io::Result<Option<T>> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = Handle(snapshot);
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    while found != 0 {
        if let Some(result) = visit(&entry)? {
            return Ok(Some(result));
        }
        found = unsafe { Process32NextW(snapshot.0, &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
        Ok(None)
    } else {
        Err(error)
    }
}

fn started_at(process: HANDLE) -> io::Result<u64> {
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

pub(super) fn open_exact_parent() -> io::Result<Handle> {
    let current = unsafe { GetCurrentProcessId() };
    let id = visit_processes(|entry| {
        Ok((entry.th32ProcessID == current).then_some(entry.th32ParentProcessID))
    })?
    .ok_or_else(|| io::Error::other("could not identify the setup helper's parent process"))?;
    let process = unsafe {
        OpenProcess(
            PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            id,
        )
    };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    let parent = Handle(process);
    if started_at(parent.0)? >= started_at(unsafe { GetCurrentProcess() })? {
        return Err(io::Error::other("the setup helper's parent process exited"));
    }
    require_elevated_process(parent.0)?;
    Ok(parent)
}

impl Handle {
    pub(super) fn transfer(&self, files: [&File; 2]) -> io::Result<[usize; 2]> {
        let current = unsafe { GetCurrentProcess() };
        let mut remote = [null_mut(); 2];
        for (index, file) in files.into_iter().enumerate() {
            if unsafe {
                DuplicateHandle(
                    current,
                    file.as_raw_handle(),
                    self.0,
                    &mut remote[index],
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            } == 0
            {
                let error = io::Error::last_os_error();
                for &handle in &remote[..index] {
                    // The first lease may already have been installed in the parent.
                    unsafe {
                        DuplicateHandle(
                            self.0,
                            handle,
                            null_mut(),
                            null_mut(),
                            0,
                            0,
                            DUPLICATE_CLOSE_SOURCE,
                        )
                    };
                }
                return Err(error);
            }
        }
        Ok(remote.map(|handle| handle as usize))
    }

    pub(super) fn duplicate_lease(&self, raw: usize, expected: &Path) -> io::Result<Self> {
        let mut local = null_mut();
        if unsafe {
            DuplicateHandle(
                self.0,
                raw as HANDLE,
                GetCurrentProcess(),
                &mut local,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let lease = Self(local);
        let mut name = vec![0u16; 32_768];
        let length =
            unsafe { GetFinalPathNameByHandleW(lease.0, name.as_mut_ptr(), name.len() as u32, 0) };
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if length as usize >= name.len() {
            return Err(io::Error::other(
                "setup lease path exceeds the native path limit",
            ));
        }
        let actual = PathBuf::from(OsString::from_wide(&name[..length as usize]));
        if actual != expected {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "setup lease has the wrong file identity",
            ));
        }
        let share_probe = File::open(expected);
        if !matches!(share_probe, Err(error) if error.raw_os_error() == Some(32)) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "setup lease must exclude other opens",
            ));
        }
        Ok(lease)
    }
}

fn image(process: HANDLE) -> io::Result<PathBuf> {
    let mut path = vec![0u16; 32768];
    let mut length = path.len() as u32;
    if unsafe {
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut length)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(OsString::from_wide(&path[..length as usize])))
}

pub(super) fn daemon_present(expected: &Path, name: &str) -> io::Result<bool> {
    let found = visit_processes(|entry| {
        let length = entry
            .szExeFile
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(entry.szExeFile.len());
        if !String::from_utf16_lossy(&entry.szExeFile[..length]).eq_ignore_ascii_case(name) {
            return Ok(None);
        }
        let process =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID) };
        if process.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let process = Handle(process);
        let path = fs::canonicalize(image(process.0)?)?;
        let name_matches = path
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|actual| actual.eq_ignore_ascii_case(name));
        Ok((name_matches && path.parent() == expected.parent()).then_some(()))
    })?;
    Ok(found.is_some())
}
