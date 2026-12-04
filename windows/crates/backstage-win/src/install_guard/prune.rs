use super::{
    DAEMON_EXECUTABLE, Failure, MachineLaunchGate, OWNER_LOCK, PRODUCT_DIRECTORY, directory,
    known_folder, process, validate,
};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{
    ERROR_DIR_NOT_EMPTY, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FileDispositionInfo,
    GetFileInformationByHandle, SetFileInformationByHandle,
};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_64KEY, RegCloseKey, RegOpenKeyExW,
};
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramData, FOLDERID_ProgramFiles};

const APP_FILES_KEY: &str = r"Software\Backstage\AppFiles";
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{9C2C288C-AF1D-4D09-9C7F-44409CFDA606}_is1";

pub(super) fn empty_install() -> Result<(), Failure> {
    process::require_elevated()?;
    let state = known_folder(&FOLDERID_ProgramData)?.join(PRODUCT_DIRECTORY);
    let install = known_folder(&FOLDERID_ProgramFiles)?.join(PRODUCT_DIRECTORY);
    if !is_present(&state)? {
        if is_present(&install)?
            || registry_key_exists(APP_FILES_KEY)?
            || registry_key_exists(UNINSTALL_KEY)?
        {
            return Err(io::Error::other(
                "Backstage installation state remains but the machine leases are missing",
            )
            .into());
        }
        return Ok(());
    }
    validate(&state)?;
    let owner = open_gate(&state.join(OWNER_LOCK), Failure::Owner)?;
    let launch = open_gate(&state.join(MachineLaunchGate::FILE_NAME), Failure::InUse)?;

    if registry_key_exists(APP_FILES_KEY)? || registry_key_exists(UNINSTALL_KEY)? {
        return Err(
            io::Error::other("Backstage app-file, PATH, or uninstall receipts remain").into(),
        );
    }
    for entry in fs::read_dir(&state)? {
        let name = entry?.file_name();
        if name != OWNER_LOCK && name != MachineLaunchGate::FILE_NAME {
            return Err(io::Error::other("the machine state directory contains other data").into());
        }
    }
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
    set_delete_on_close(&launch, true)?;
    if let Err(error) = set_delete_on_close(&owner, true) {
        if let Err(restore) = set_delete_on_close(&launch, false) {
            return Err(io::Error::other(format!(
                "could not retire the Backstage owner gate ({error}) or preserve the launch gate ({restore})"
            )).into());
        }
        return Err(error.into());
    }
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
    // Pruning incomplete or unrelated state must never provision a new gate.
    let file = OpenOptions::new()
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| {
            if error.raw_os_error() == Some(32) {
                busy
            } else {
                error.into()
            }
        })?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || info.nNumberOfLinks != 1
        || info.nFileSizeHigh != 0
        || info.nFileSizeLow != 0
    {
        return Err(io::Error::other(format!(
            "Backstage gate is not an exact empty plain file: {}",
            path.display()
        ))
        .into());
    }
    Ok(file)
}

fn registry_key_exists(path: &str) -> io::Result<bool> {
    let key_path = directory::wide(OsStr::new(path));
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
    unsafe { RegCloseKey(key) };
    Ok(true)
}

fn set_delete_on_close(file: &File, delete: bool) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: delete };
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
