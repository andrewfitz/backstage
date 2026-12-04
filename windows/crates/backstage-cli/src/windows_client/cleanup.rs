use crate::{CliResult, write_json};
use backstage_ipc::{current_user_sid, daemon_task_name, process_is_elevated};
use backstage_win::{InstalledMachine, known_folder};
use serde_json::json;
use std::{
    env, fs, io,
    mem::size_of_val,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
    process,
    ptr::{null, null_mut},
};
use windows::{
    Win32::System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        TaskScheduler::{
            IExecAction, ITaskService, TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_LUA,
            TASK_STATE_DISABLED, TASK_STATE_READY, TaskScheduler,
        },
        Variant::VARIANT,
    },
    core::{BSTR, HRESULT, Interface},
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS},
    Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT},
    System::{
        Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey,
            RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        },
        RemoteDesktop::ProcessIdToSessionId,
    },
    UI::Shell::{FOLDERID_LocalAppData, FOLDERID_Profile},
};

pub fn cleanup_user() -> CliResult<i32> {
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(process::id(), &mut session) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if session == 0 || process_is_elevated()? {
        return Err(
            "Backstage profile cleanup requires the invoking user's unelevated Windows session"
                .into(),
        );
    }
    let executable = env::current_exe()?;
    if InstalledMachine::for_executable(&executable)?.is_none() {
        return Err("Backstage profile cleanup requires the installed CLI".into());
    }
    let tray = executable.with_file_name("backstage-tray.exe");
    let profile = known_folder(&FOLDERID_Profile)?;
    let home = known_folder(&FOLDERID_LocalAppData)?.join("Backstage");
    let _offline = idle_home(&home)?;
    let task_name = daemon_task_name(&home, true)?;
    let sid = current_user_sid()?;
    let task_removed = remove_owned_task(&task_name, &sid, &tray)?;
    let run_entry_removed = remove_owned_run_entry(&tray)?;
    let integrations = backstage_agents::uninstall(&profile, &home, &[])?;
    write_json(&json!({
        "ok": true,
        "scheduledTaskRemoved": task_removed,
        "runEntryRemoved": run_entry_removed,
        "uninstalled": integrations["uninstalled"],
    }))?;
    Ok(0)
}

fn idle_home(home: &Path) -> io::Result<Option<fs::File>> {
    let metadata = match fs::symlink_metadata(home) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("the default Backstage home is redirected"));
    }
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(home.join("daemon.lock"))
        .map_err(|error| {
            if matches!(error.raw_os_error(), Some(32)) {
                io::Error::other("stop the invoking user's Backstage daemon before profile cleanup")
            } else {
                error
            }
        })?;
    let metadata = lock.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other(
            "the default Backstage daemon lock is redirected",
        ));
    }
    Ok(Some(lock))
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn remove_owned_task(name: &str, sid: &str, tray: &Path) -> CliResult<bool> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
    let _apartment = Apartment;
    let service: ITaskService =
        unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)? };
    let empty = VARIANT::default();
    unsafe { service.Connect(&empty, &empty, &empty, &empty)? };
    let folder = unsafe { service.GetFolder(&BSTR::from("\\"))? };
    let name = BSTR::from(name);
    let task = match unsafe { folder.GetTask(&name) } {
        Ok(task) => task,
        Err(error)
            if [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
                .into_iter()
                .any(|code| error.code() == HRESULT::from_win32(code)) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error.into()),
    };
    let definition = unsafe { task.Definition()? };
    let principal = unsafe { definition.Principal()? };
    let mut actual_sid = BSTR::new();
    let mut logon = Default::default();
    let mut level = Default::default();
    unsafe {
        principal.UserId(&mut actual_sid)?;
        principal.LogonType(&mut logon)?;
        principal.RunLevel(&mut level)?;
    }
    if actual_sid.to_string() != sid
        || logon != TASK_LOGON_INTERACTIVE_TOKEN
        || level != TASK_RUNLEVEL_LUA
    {
        return Ok(false);
    }
    let actions = unsafe { definition.Actions()? };
    let triggers = unsafe { definition.Triggers()? };
    let mut action_count = 0;
    let mut trigger_count = 0;
    unsafe {
        actions.Count(&mut action_count)?;
        triggers.Count(&mut trigger_count)?;
    }
    if action_count != 1 || trigger_count != 0 {
        return Ok(false);
    }
    let action = unsafe { actions.get_Item(1)? };
    let Ok(action) = action.cast::<IExecAction>() else {
        return Ok(false);
    };
    let mut path = BSTR::new();
    let mut arguments = BSTR::new();
    let mut directory = BSTR::new();
    unsafe {
        action.Path(&mut path)?;
        action.Arguments(&mut arguments)?;
        action.WorkingDirectory(&mut directory)?;
    }
    if !tray
        .to_str()
        .is_some_and(|expected| path.to_string().eq_ignore_ascii_case(expected))
        || arguments.to_string() != "--scheduled"
        || !directory.is_empty()
    {
        return Ok(false);
    }
    let state = unsafe { task.State()? };
    let instances = unsafe { task.GetInstances(0)?.Count()? };
    if !matches!(state, TASK_STATE_READY | TASK_STATE_DISABLED) || instances != 0 {
        return Err("the invoking user's Backstage task is still active".into());
    }
    unsafe { folder.DeleteTask(&name, 0)? };
    Ok(true)
}

struct RunKey(HKEY);

impl Drop for RunKey {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

fn remove_owned_run_entry(tray: &Path) -> CliResult<bool> {
    let path: Vec<_> = r"Software\Microsoft\Windows\CurrentVersion\Run"
        .encode_utf16()
        .chain([0])
        .collect();
    let name: Vec<_> = "Backstage".encode_utf16().chain([0]).collect();
    let mut key = null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            0,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            &mut key,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32).into());
    }
    let key = RunKey(key);
    let expected: Vec<_> = [u16::from(b'"')]
        .into_iter()
        .chain(tray.as_os_str().encode_wide())
        .chain([u16::from(b'"'), 0])
        .collect();
    let mut actual = vec![0u16; expected.len()];
    let mut length = size_of_val(actual.as_slice()) as u32;
    let mut kind = 0;
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            name.as_ptr(),
            null(),
            &mut kind,
            actual.as_mut_ptr().cast(),
            &mut length,
        )
    };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_MORE_DATA) {
        return Ok(false);
    }
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32).into());
    }
    if !matches_run_entry(kind, length as usize, &actual, &expected) {
        return Ok(false);
    }
    let status = unsafe { RegDeleteValueW(key.0, name.as_ptr()) };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32).into());
    }
    Ok(true)
}

fn matches_run_entry(kind: u32, length: usize, actual: &[u16], expected: &[u16]) -> bool {
    kind == REG_SZ
        && length == size_of_val(expected)
        && String::from_utf16(actual).is_ok_and(|actual| {
            String::from_utf16(expected)
                .is_ok_and(|expected| actual.eq_ignore_ascii_case(&expected))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_the_exact_owned_reg_sz() {
        let expected: Vec<_> = "\"C:\\Program Files\\Backstage\\backstage-tray.exe\"\0"
            .encode_utf16()
            .collect();
        let case: Vec<_> = "\"c:\\program files\\backstage\\BACKSTAGE-TRAY.exe\"\0"
            .encode_utf16()
            .collect();
        let extra: Vec<_> =
            "\"C:\\Program Files\\Backstage\\backstage-tray.exe\" --home elsewhere\0"
                .encode_utf16()
                .collect();
        assert!(matches_run_entry(
            REG_SZ,
            size_of_val(case.as_slice()),
            &case,
            &expected
        ));
        assert!(!matches_run_entry(
            REG_SZ,
            size_of_val(extra.as_slice()),
            &extra,
            &expected
        ));
        assert!(!matches_run_entry(
            REG_SZ,
            size_of_val(case.as_slice()) - 2,
            &case,
            &expected
        ));
        assert!(!matches_run_entry(
            2,
            size_of_val(case.as_slice()),
            &case,
            &expected
        ));
        assert!(!matches_run_entry(
            REG_SZ,
            size_of_val(case.as_slice()),
            &[0xd800],
            &expected
        ));
    }
}
