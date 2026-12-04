mod directory;
mod process;
mod prune;

use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use crate::machine_path::{self, Action};
use crate::{MachineLaunchGate, MachineLaunchGateError};
pub use directory::known_folder;
use directory::{provision, validate};
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramData, FOLDERID_ProgramFiles};

const OWNER_LOCK: &str = "installer-owner.lock";
const PRODUCT_DIRECTORY: &str = "Backstage";
const DAEMON_EXECUTABLE: &str = "backstage-tray.exe";

/// Create a fresh installer scratch directory with the machine guard's ACL.
pub fn create_setup_directory(path: &Path) -> io::Result<()> {
    process::require_elevated()?;
    directory::create_new(path)
}

/// Resolves the installation from the kernel's executable path and the system
/// Program Files known folder. An installed daemon must acquire the gate even
/// when its user selects a non-default Backstage home.
pub struct InstalledMachine {
    state: PathBuf,
}

impl InstalledMachine {
    pub fn for_executable(executable: &Path) -> io::Result<Option<Self>> {
        let install = known_folder(&FOLDERID_ProgramFiles)?.join(PRODUCT_DIRECTORY);
        let inside = match fs::canonicalize(&install) {
            Ok(directory) => fs::canonicalize(executable)?.parent() == Some(directory.as_path()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        if !inside {
            return Ok(None);
        }
        validate(&install)?;
        let state = known_folder(&FOLDERID_ProgramData)?.join(PRODUCT_DIRECTORY);
        validate(&state)?;
        Ok(Some(Self { state }))
    }

    pub fn acquire_launch(&self) -> Result<MachineLaunchGate, MachineLaunchGateError> {
        MachineLaunchGate::acquire_launch(&self.state)
    }
}

/// Open the protected, direct installation image and prevent replacement for
/// the lifetime of the returned handle.
pub fn pin_installed_image(executable: &Path, image_name: &str) -> io::Result<File> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_READ,
        READ_CONTROL,
    };

    let program_files = known_folder(&FOLDERID_ProgramFiles)?;
    directory::validate_plain(&program_files, true)?;
    let install = program_files.join(PRODUCT_DIRECTORY);
    validate(&install)?;
    let expected = fs::canonicalize(&install)?.join(image_name);
    if Path::new(image_name).file_name() != Some(OsStr::new(image_name))
        || fs::canonicalize(executable)? != expected
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unexpected Backstage image path",
        ));
    }
    directory::validate_plain(executable, false)?;
    let image = OpenOptions::new()
        .access_mode(FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&expected)?;
    directory::validate_image(&image)?;
    Ok(image)
}

/// Transfer both setup leases to the exact process which invoked this helper.
pub fn acquire_install_guard() -> Result<[usize; 2], (u8, String)> {
    transfer_install_leases().map_err(report_failure)
}

/// Apply reversible PATH registration as a separate, elevated operation.
pub fn update_machine_path(action: Action) -> Result<(), (u8, String)> {
    with_setup_leases(|install, _, _| apply_path(action, install)).map_err(report_failure)
}

/// Change PATH while the elevated installer holds the transferred leases.
pub fn update_machine_path_under_install_guard(
    action: Action,
    owner: usize,
    gate: usize,
) -> Result<(), (u8, String)> {
    let run = || {
        process::require_elevated()?;
        let parent = process::open_exact_parent()?;
        let state = known_folder(&FOLDERID_ProgramData)?.join(PRODUCT_DIRECTORY);
        validate(&state)?;
        let state = fs::canonicalize(state)?;
        let owner_path = state.join(OWNER_LOCK);
        let gate_path = state.join(MachineLaunchGate::FILE_NAME);
        directory::validate_plain(&owner_path, false)?;
        directory::validate_plain(&gate_path, false)?;
        let _owner = parent.duplicate_lease(owner, &owner_path)?;
        let _gate = parent.duplicate_lease(gate, &gate_path)?;
        let install = known_folder(&FOLDERID_ProgramFiles)?.join(PRODUCT_DIRECTORY);
        validate(&install)?;
        apply_path(action, &install)
    };
    run().map_err(report_failure)
}

/// Retire empty guard-only installation state after Inno has exited.
pub fn prune_empty_install() -> Result<(), (u8, String)> {
    prune::empty_install().map_err(report_failure)
}

fn apply_path(action: Action, install: &Path) -> Result<(), Failure> {
    if matches!(action, Action::Register) && !install.join("backstage.exe").is_file() {
        return Err(
            io::Error::new(io::ErrorKind::NotFound, "Backstage app files are missing").into(),
        );
    }
    if machine_path::update(action, install)? {
        notify_environment_change();
    }
    Ok(())
}

fn notify_environment_change() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
    };
    let topic: Vec<u16> = "Environment".encode_utf16().chain([0]).collect();
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            topic.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            500,
            std::ptr::null_mut(),
        );
    }
}

fn report_failure(failure: Failure) -> (u8, String) {
    match failure {
        Failure::Io(error) => (1, error.to_string()),
        Failure::InUse => (
            20,
            "Close Backstage in every signed-in session and retry setup.".into(),
        ),
        Failure::Owner => (23, "Another Backstage setup is running.".into()),
    }
}

enum Failure {
    Io(io::Error),
    InUse,
    Owner,
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn transfer_install_leases() -> Result<[usize; 2], Failure> {
    process::require_elevated()?;
    let parent = process::open_exact_parent()?;
    with_setup_leases(|_, owner, gate| Ok(parent.transfer([owner, gate])?))
}

fn with_setup_leases<T>(
    run: impl FnOnce(&Path, &File, &File) -> Result<T, Failure>,
) -> Result<T, Failure> {
    process::require_elevated()?;
    let state = known_folder(&FOLDERID_ProgramData)?.join(PRODUCT_DIRECTORY);
    provision(&state)?;
    let owner_path = state.join(OWNER_LOCK);
    provision_gate_file(&owner_path)?;
    let owner = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(owner_path)
        .map_err(|error| {
            if error.raw_os_error() == Some(32) {
                Failure::Owner
            } else {
                error.into()
            }
        })?;
    provision_gate_file(&state.join(MachineLaunchGate::FILE_NAME))?;
    let gate = MachineLaunchGate::acquire_setup(&state).map_err(|error| match error {
        MachineLaunchGateError::Busy => Failure::InUse,
        MachineLaunchGateError::Io(error) => error.into(),
    })?;

    let install = known_folder(&FOLDERID_ProgramFiles)?.join(PRODUCT_DIRECTORY);
    provision(&install)?;
    let daemon = fs::canonicalize(&install)?.join(DAEMON_EXECUTABLE);
    if process::daemon_present(&daemon, DAEMON_EXECUTABLE)? {
        return Err(Failure::InUse);
    }
    run(&install, &owner, &gate.file)
}

fn provision_gate_file(path: &Path) -> io::Result<()> {
    match File::create_new(path) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            directory::validate_plain(path, false)
        }
        Err(error) => Err(error),
    }
}
