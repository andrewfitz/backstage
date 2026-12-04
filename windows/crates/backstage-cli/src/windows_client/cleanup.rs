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
    Foundation::{
        CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_KEY_DELETED, ERROR_MORE_DATA,
        ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, ERROR_TRANSACTION_ALREADY_ABORTED,
        ERROR_TRANSACTION_NOT_ACTIVE, ERROR_TRANSACTIONAL_CONFLICT, HANDLE, INVALID_HANDLE_VALUE,
    },
    Storage::FileSystem::{
        CommitTransaction, CreateTransaction, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_OPEN_REPARSE_POINT,
    },
    System::{
        Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey,
            RegDeleteValueW, RegOpenKeyExW, RegOpenKeyTransactedW, RegQueryValueExW,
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

struct RunTransaction(HANDLE);

impl Drop for RunTransaction {
    fn drop(&mut self) {
        // Closing an uncommitted transaction rolls back the staged deletion.
        unsafe { CloseHandle(self.0) };
    }
}

fn remove_owned_run_entry(tray: &Path) -> io::Result<bool> {
    let path: Vec<_> = r"Software\Microsoft\Windows\CurrentVersion\Run"
        .encode_utf16()
        .chain([0])
        .collect();
    let name: Vec<_> = "Backstage".encode_utf16().chain([0]).collect();
    let expected: Vec<_> = [u16::from(b'"')]
        .into_iter()
        .chain(tray.as_os_str().encode_wide())
        .chain([u16::from(b'"'), 0])
        .collect();
    compare_delete_run_entry(&path, &name, &expected)
}

fn compare_delete_run_entry(path: &[u16], name: &[u16], expected: &[u16]) -> io::Result<bool> {
    let mut key = null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        )
    };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Ok(false);
    }
    run_registry_status(status)?;
    let key = RunKey(key);
    let Some(original) = read_owned_run_entry(&key, name, expected)? else {
        return Ok(false);
    };
    delete_run_entry_if_unchanged(&key, path, name, &original)?;
    Ok(true)
}

fn delete_run_entry_if_unchanged(
    key: &RunKey,
    path: &[u16],
    name: &[u16],
    original: &[u16],
) -> io::Result<()> {
    let handle = unsafe { CreateTransaction(null_mut(), null_mut(), 0, 0, 0, 5_000, null()) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(run_transaction_error(io::Error::last_os_error()));
    }
    let transaction = RunTransaction(handle);
    let mut write_key = null_mut();
    let status = unsafe {
        RegOpenKeyTransactedW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut write_key,
            transaction.0,
            null(),
        )
    };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Err(run_entry_conflict());
    }
    run_registry_status(status)?;
    let write_key = RunKey(write_key);
    let status = unsafe { RegDeleteValueW(write_key.0, name.as_ptr()) };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Err(run_entry_conflict());
    }
    run_registry_status(status)?;

    // TxR is read-committed. Validate the original bytes through the ordinary
    // handle after staging the deletion, while the staged write is still
    // private and a competing write would conflict with the transaction.
    if read_owned_run_entry(key, name, original)?.as_deref() != Some(original) {
        return Err(run_entry_conflict());
    }

    drop(write_key);
    if unsafe { CommitTransaction(transaction.0) } == 0 {
        let error = io::Error::last_os_error();
        return Err(run_transaction_error(error));
    }
    Ok(())
}

fn run_entry_conflict() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "the invoking user's Backstage Run entry changed during cleanup. Retry profile cleanup",
    )
}

fn run_registry_status(status: u32) -> io::Result<()> {
    match status {
        ERROR_SUCCESS => Ok(()),
        code => Err(run_transaction_error(io::Error::from_raw_os_error(
            code as i32,
        ))),
    }
}

fn run_transaction_error(error: io::Error) -> io::Error {
    match error.raw_os_error().map(|code| code as u32) {
        Some(
            ERROR_TRANSACTIONAL_CONFLICT
            | ERROR_TRANSACTION_ALREADY_ABORTED
            | ERROR_TRANSACTION_NOT_ACTIVE
            | ERROR_KEY_DELETED,
        ) => io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("Backstage Run entry transaction failed. Retry profile cleanup ({error})"),
        ),
        _ => error,
    }
}

fn read_owned_run_entry(
    key: &RunKey,
    name: &[u16],
    expected: &[u16],
) -> io::Result<Option<Vec<u16>>> {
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
        return Ok(None);
    }
    run_registry_status(status)?;
    Ok(matches_run_entry(kind, length as usize, &actual, expected).then_some(actual))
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
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows_sys::Win32::System::Registry::{
        REG_CREATED_NEW_KEY, REG_OPTION_NON_VOLATILE, RegCreateKeyExW, RegDeleteKeyW,
        RegSetValueExW,
    };

    struct TestRunKey {
        key: RunKey,
        path: Vec<u16>,
    }

    impl TestRunKey {
        fn create() -> io::Result<Self> {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path: Vec<_> = format!(
                r"Software\BackstageRunCleanupTest-{}-{stamp}",
                process::id()
            )
            .encode_utf16()
            .chain([0])
            .collect();
            let mut key = null_mut();
            let mut disposition = 0;
            run_registry_status(unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    path.as_ptr(),
                    0,
                    null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_QUERY_VALUE | KEY_SET_VALUE,
                    null(),
                    &mut key,
                    &mut disposition,
                )
            })?;
            let key = RunKey(key);
            assert_eq!(disposition, REG_CREATED_NEW_KEY);
            Ok(Self { key, path })
        }

        fn write(&self, name: &[u16], data: &[u16]) -> io::Result<()> {
            run_registry_status(unsafe {
                RegSetValueExW(
                    self.key.0,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    data.as_ptr().cast(),
                    size_of_val(data) as u32,
                )
            })
        }
    }

    impl Drop for TestRunKey {
        fn drop(&mut self) {
            unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, self.path.as_ptr()) };
        }
    }

    #[test]
    fn run_entry_delete_preserves_an_intervening_edit() -> io::Result<()> {
        let fixture = TestRunKey::create()?;
        let name: Vec<_> = "Backstage\0".encode_utf16().collect();
        let expected: Vec<_> = "\"C:\\Backstage\\backstage-tray.exe\"\0"
            .encode_utf16()
            .collect();
        let replacement: Vec<_> = "\"C:\\Backstage\\user-replace00.exe\"\0"
            .encode_utf16()
            .collect();

        fixture.write(&name, &expected)?;
        let original = read_owned_run_entry(&fixture.key, &name, &expected)?.unwrap();
        fixture.write(&name, &replacement)?;
        let error = delete_run_entry_if_unchanged(&fixture.key, &fixture.path, &name, &original)
            .expect_err("cleanup must refuse a stale Run entry");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(
            read_owned_run_entry(&fixture.key, &name, &replacement)?,
            Some(replacement),
        );
        assert!(!compare_delete_run_entry(&fixture.path, &name, &expected)?);

        fixture.write(&name, &expected)?;
        assert!(compare_delete_run_entry(&fixture.path, &name, &expected)?);
        assert!(!compare_delete_run_entry(&fixture.path, &name, &expected)?);
        Ok(())
    }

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
