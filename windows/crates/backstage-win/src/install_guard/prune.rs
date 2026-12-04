use super::{
    DAEMON_EXECUTABLE, Failure, MachineLaunchGate, OWNER_LOCK, PRODUCT_DIRECTORY, directory,
    known_folder, process, provision_gate_file, validate,
};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    ERROR_DIR_NOT_EMPTY, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_64KEY, RegCloseKey, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramData, FOLDERID_ProgramFiles};

pub(super) fn empty_install() -> Result<(), Failure> {
    process::require_elevated()?;
    let state = known_folder(&FOLDERID_ProgramData)?.join(PRODUCT_DIRECTORY);
    if !is_present(&state)? {
        return Ok(());
    }
    validate(&state)?;
    let owner = open_gate(&state.join(OWNER_LOCK), Failure::Owner)?;
    let launch = open_gate(&state.join(MachineLaunchGate::FILE_NAME), Failure::InUse)?;

    if app_receipts_exist()? {
        return Err(io::Error::other("Backstage app-file or PATH receipts remain").into());
    }
    for entry in fs::read_dir(&state)? {
        let name = entry?.file_name();
        if name != OWNER_LOCK && name != MachineLaunchGate::FILE_NAME {
            return Err(io::Error::other("the machine state directory contains other data").into());
        }
    }
    let install = known_folder(&FOLDERID_ProgramFiles)?.join(PRODUCT_DIRECTORY);
    if is_present(&install)? {
        validate(&install)?;
        let daemon = fs::canonicalize(&install)?.join(DAEMON_EXECUTABLE);
        if process::daemon_present(&daemon, DAEMON_EXECUTABLE)? {
            return Err(Failure::InUse);
        }
        // Windows refuses to remove nonempty directories. Keep the leases until
        // after this last operation on the install directory.
        remove_empty_directory(&install)?;
    }
    mark_delete_on_close(&launch)?;
    mark_delete_on_close(&owner)?;
    drop(launch);
    drop(owner);
    // A concurrent setup may now repopulate this directory. The nonrecursive
    // deletion fails safely whenever that setup has created a file.
    remove_empty_directory(&state)?;
    Ok(())
}

fn is_present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn open_gate(path: &Path, busy: Failure) -> Result<File, Failure> {
    provision_gate_file(path)?;
    directory::validate_plain(path, false)?;
    let file = OpenOptions::new()
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
        .share_mode(0)
        .open(path)
        .map_err(|error| {
            if error.raw_os_error() == Some(32) {
                busy
            } else {
                error.into()
            }
        })?;
    if file.metadata()?.len() != 0 {
        return Err(io::Error::other("a Backstage guard file contains unexpected data").into());
    }
    Ok(file)
}

fn app_receipts_exist() -> io::Result<bool> {
    let key_path = directory::wide(OsStr::new(r"Software\Backstage\AppFiles"));
    let mut key = null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            key_path.as_ptr(),
            0,
            KEY_QUERY_VALUE | KEY_WOW64_64KEY,
            &mut key,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let values = ["Version", "PathOwner"];
    let result = values.iter().try_fold(false, |found, name| {
        let name = directory::wide(OsStr::new(name));
        let mut size = 0;
        match unsafe {
            RegQueryValueExW(
                key,
                name.as_ptr(),
                null(),
                null_mut(),
                null_mut(),
                &mut size,
            )
        } {
            ERROR_FILE_NOT_FOUND => Ok(found),
            ERROR_SUCCESS => Ok(true),
            status => Err(io::Error::from_raw_os_error(status as i32)),
        }
    });
    unsafe { RegCloseKey(key) };
    result
}

fn mark_delete_on_close(file: &File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn remove_empty_directory(path: &Path) -> io::Result<()> {
    match fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) if error.raw_os_error() == Some(ERROR_DIR_NOT_EMPTY as i32) => Err(
            io::Error::other("Backstage directory contains files and was preserved"),
        ),
        Err(error) => Err(error),
    }
}
