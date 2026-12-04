mod directory;
mod process;

use std::{
    fs::{self, File, OpenOptions},
    io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use crate::{MachineLaunchGate, MachineLaunchGateError};
pub use directory::known_folder;
use directory::{provision, validate};
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramData, FOLDERID_ProgramFiles};

const OWNER_LOCK: &str = "installer-owner.lock";
const PRODUCT_DIRECTORY: &str = "Backstage";
const DAEMON_EXECUTABLE: &str = "backstage-tray.exe";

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

/// Transfer both setup leases to the exact process which invoked this helper.
pub fn acquire_install_guard() -> Result<(), (u8, String)> {
    acquire().map_err(|failure| match failure {
        Failure::Io(error) => (1, error.to_string()),
        Failure::InUse => (
            20,
            "Close Backstage in every signed-in session and retry setup.".into(),
        ),
        Failure::Owner => (23, "Another Backstage setup is running.".into()),
    })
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

fn acquire() -> Result<(), Failure> {
    process::require_elevated()?;
    let parent = process::open_exact_parent()?;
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
    parent.transfer([&owner, &gate.file])?;
    Ok(())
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
