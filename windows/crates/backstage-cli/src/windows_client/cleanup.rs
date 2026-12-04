use crate::{CliResult, write_json};
use backstage_ipc::{current_user_sid, daemon_task_name, process_is_elevated};
use backstage_win::{InstalledMachine, known_folder, set_start_at_login};
use serde_json::json;
use std::{
    env, fs, io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process,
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
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND},
    Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT},
    System::RemoteDesktop::ProcessIdToSessionId,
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
    let run_entry_removed = set_start_at_login(&tray, false)?;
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
