use std::{
    ffi::{OsStr, OsString},
    io,
    mem::{size_of, size_of_val},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};

use backstage_backend::{BackendError, BackendResult};
use backstage_core::settings::AutoSendTarget;
use backstage_launch::{Target, resolve};
use backstage_win::{InstalledMachine, MachineLaunchGateError};
use windows_sys::{
    Wdk::System::SystemServices::RtlGetVersion,
    Win32::{
        Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        Security::{
            GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
            TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel, TokenUIAccess,
        },
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
                RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegSetValueExW,
            },
            RemoteDesktop::ProcessIdToSessionId,
            StationsAndDesktops::{
                GetProcessWindowStation, GetUserObjectInformationW, UOI_FLAGS, USEROBJECTFLAGS,
            },
            SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW, OSVERSIONINFOW},
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
        UI::{
            Shell::ShellExecuteW,
            WindowsAndMessaging::{SW_SHOWNORMAL, WSF_VISIBLE},
        },
    },
};

use crate::{
    Platform, error,
    parity::{AppFacts, send_caution, send_refusal},
};

pub(super) struct WindowsPlatform {
    executable: PathBuf,
    installed: Option<InstalledMachine>,
}

impl WindowsPlatform {
    pub(super) fn new(executable: PathBuf, installed: Option<InstalledMachine>) -> Self {
        Self {
            executable,
            installed,
        }
    }

    fn setup(&self) -> PathBuf {
        self.executable.with_file_name("backstage-setup.exe")
    }
}

impl Platform for WindowsPlatform {
    fn build(&self) -> Option<u32> {
        build()
    }

    fn launch_lease(&self) -> BackendResult<Option<Box<dyn Send>>> {
        let Some(installed) = &self.installed else {
            return Ok(None);
        };
        let lease = installed
            .acquire_launch()
            .map_err(|failure| match failure {
                MachineLaunchGateError::Busy => {
                    let mut error = BackendError::new("Backstage setup is running");
                    error
                        .details
                        .insert("code".into(), serde_json::json!("setup-busy"));
                    error
                }
                MachineLaunchGateError::Io(failure) => error(failure),
            })?;
        Ok(Some(Box::new(lease)))
    }

    fn open_visible(&self, target: &str, cwd: &Path) -> BackendResult<()> {
        shell_execute("open", OsStr::new(target), None, Some(cwd)).map_err(error)
    }

    fn set_start_at_login(&self, enabled: bool) -> BackendResult<()> {
        set_run_entry(&self.executable, enabled).map_err(error)
    }

    fn install_driver(&self) -> BackendResult<()> {
        let setup = self.setup();
        if !setup.is_file() {
            return Err(BackendError::new("Backstage setup is unavailable"));
        }
        shell_execute(
            "runas",
            setup.as_os_str(),
            Some("install-driver"),
            setup.parent(),
        )
        .map_err(error)
    }

    fn can_install_driver(&self) -> bool {
        self.setup().is_file()
    }

    fn auto_send_target(
        &self,
        input: &str,
        cwd: &Path,
        confirmed: bool,
    ) -> BackendResult<AutoSendTarget> {
        match resolve(OsStr::new(input), cwd, None).map_err(error)? {
            Target::Packaged(aumid) => {
                Ok(AutoSendTarget::Aumid(aumid.to_string_lossy().into_owned()))
            }
            Target::Executable(exe) => {
                let windows_directory = windows_directory()
                    .map_err(error)?
                    .canonicalize()
                    .map_err(error)?;
                let facts = AppFacts {
                    exe: &exe,
                    aumid: None,
                    windows_directory: &windows_directory,
                    shell_host: false,
                    backstage_process: exe == self.executable,
                    elevated: false,
                    responsible_for_backstage: false,
                };
                if let Some(reason) = send_refusal(&facts) {
                    return Err(BackendError::new(format!(
                        "this app cannot be sent backstage ({reason:?})"
                    )));
                }
                if !confirmed && send_caution(&facts).is_some() {
                    return Err(BackendError::new(
                        "this app is a terminal, agent, or remote control host. Use --confirm to enable auto-send",
                    ));
                }
                Ok(AutoSendTarget::Exe(exe))
            }
            Target::Association(_) => Err(BackendError::new(
                "auto-send needs an executable path or AppUserModelID",
            )),
        }
    }
}

pub(super) fn interactive() -> io::Result<bool> {
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if session == 0 {
        return Ok(false);
    }
    let station = unsafe { GetProcessWindowStation() };
    if station.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut flags = USEROBJECTFLAGS::default();
    let success = unsafe {
        GetUserObjectInformationW(
            station,
            UOI_FLAGS,
            (&mut flags as *mut USEROBJECTFLAGS).cast(),
            size_of_val(&flags) as u32,
            null_mut(),
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(flags.dwFlags & WSF_VISIBLE as u32 != 0)
}

pub(super) fn medium_integrity() -> io::Result<bool> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let result = (|| {
        let mut label = [0usize; 32];
        let mut needed = 0;
        let success = unsafe {
            GetTokenInformation(
                token,
                TokenIntegrityLevel,
                label.as_mut_ptr().cast(),
                size_of_val(&label) as u32,
                &mut needed,
            )
        };
        if success == 0 {
            return Err(io::Error::last_os_error());
        }
        let sid = unsafe { (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid };
        if sid.is_null() {
            return Ok(false);
        }
        let count = unsafe { *GetSidSubAuthorityCount(sid) };
        if count == 0 {
            return Ok(false);
        }
        let rid = unsafe { *GetSidSubAuthority(sid, u32::from(count - 1)) };
        let mut ui_access = 0u32;
        let success = unsafe {
            GetTokenInformation(
                token,
                TokenUIAccess,
                (&mut ui_access as *mut u32).cast(),
                size_of::<u32>() as u32,
                &mut needed,
            )
        };
        if success == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((0x2000..0x3000).contains(&rid) && ui_access == 0)
    })();
    unsafe { CloseHandle(token) };
    result
}

pub(super) fn build() -> Option<u32> {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    (unsafe { RtlGetVersion(&mut version) } == 0).then_some(version.dwBuildNumber)
}

pub(super) fn system_directory() -> io::Result<PathBuf> {
    known_directory(GetSystemDirectoryW)
}

pub(super) fn windows_directory() -> io::Result<PathBuf> {
    known_directory(GetWindowsDirectoryW)
}

fn known_directory(query: unsafe extern "system" fn(*mut u16, u32) -> u32) -> io::Result<PathBuf> {
    let mut buffer = vec![0; 32_768];
    let length = unsafe { query(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(OsString::from_wide(&buffer[..length])))
}

fn set_run_entry(executable: &Path, enabled: bool) -> io::Result<()> {
    let path = wide(OsStr::new(r"Software\Microsoft\Windows\CurrentVersion\Run"));
    let name = wide(OsStr::new("Backstage"));
    let mut key: HKEY = null_mut();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let result = if enabled {
        let mut command = OsString::from("\"");
        command.push(executable);
        command.push("\"");
        let words = wide(&command);
        unsafe {
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                words.as_ptr().cast(),
                size_of_val(words.as_slice()) as u32,
            )
        }
    } else {
        unsafe { RegDeleteValueW(key, name.as_ptr()) }
    };
    unsafe { RegCloseKey(key) };
    if result == ERROR_SUCCESS || (!enabled && result == ERROR_FILE_NOT_FOUND) {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32))
    }
}

fn shell_execute(
    verb: &str,
    file: &OsStr,
    args: Option<&str>,
    cwd: Option<&Path>,
) -> io::Result<()> {
    let verb = wide(OsStr::new(verb));
    let file = wide(file);
    let args = args.map(|args| wide(OsStr::new(args)));
    let cwd = cwd.map(|path| wide(path.as_os_str()));
    let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            args.as_ref().map_or(null(), |args| args.as_ptr()),
            cwd.as_ref().map_or(null(), |directory| directory.as_ptr()),
            SW_SHOWNORMAL,
        )
    } as isize;
    if hr >= 0 {
        unsafe { CoUninitialize() };
    }
    if result > 32 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32))
    }
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}
