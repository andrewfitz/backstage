use std::fmt;
use std::io;

#[cfg(windows)]
use std::{
    fs::{File, OpenOptions},
    os::windows::fs::OpenOptionsExt,
    path::Path,
};

const ERROR_SHARING_VIOLATION: i32 = 32;

#[derive(Debug)]
pub enum MachineLaunchGateError {
    /// Another handle is already open with incompatible sharing.
    Busy,
    /// Opening the provisioned gate failed.
    Io(io::Error),
}

impl MachineLaunchGateError {
    fn from_open(error: io::Error) -> Self {
        if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) {
            Self::Busy
        } else {
            Self::Io(error)
        }
    }
}

impl fmt::Display for MachineLaunchGateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => formatter.write_str("the machine launch gate is busy"),
            Self::Io(error) => write!(formatter, "could not open the machine launch gate: {error}"),
        }
    }
}

impl std::error::Error for MachineLaunchGateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Busy => None,
            Self::Io(error) => Some(error),
        }
    }
}

/// A machine-wide launch or setup lease held by an open Windows file handle.
///
/// The installer provisions the same empty gate file for every session under
/// the protected machine directory. Ordinary users need read access and
/// must be unable to replace the file. Both methods expect it to exist.
/// Keep the file in place for the lifetime of the installation. Closing the
/// lease, including on process exit, releases the Windows share reservation.
#[cfg(windows)]
#[must_use = "the gate only excludes competing operations while the lease is held"]
pub struct MachineLaunchGate {
    _file: File,
}

#[cfg(windows)]
impl MachineLaunchGate {
    pub const FILE_NAME: &str = "launch-gate.lock";

    /// Acquire a shared lease before creating the app process. Hold the lease
    /// until publishing its managed state or until launch rollback finishes.
    pub fn acquire_launch(machine_directory: &Path) -> Result<Self, MachineLaunchGateError> {
        const FILE_SHARE_READ: u32 = 1;
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(machine_directory.join(Self::FILE_NAME))
            .map(|file| Self { _file: file })
            .map_err(MachineLaunchGateError::from_open)
    }

    /// Acquire the exclusive lease before inspecting or quiescing every
    /// session. Hold it through the last machine setup change. A busy result
    /// can mean either an in-flight launch or another exclusive opener.
    pub fn acquire_setup(machine_directory: &Path) -> Result<Self, MachineLaunchGateError> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(machine_directory.join(Self::FILE_NAME))
            .map(|file| Self { _file: file })
            .map_err(MachineLaunchGateError::from_open)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_share_conflict_from_provisioning_and_access_errors() {
        assert!(matches!(
            MachineLaunchGateError::from_open(io::Error::from_raw_os_error(32)),
            MachineLaunchGateError::Busy
        ));
        for code in [2, 3, 5, 33] {
            let error = MachineLaunchGateError::from_open(io::Error::from_raw_os_error(code));
            assert!(matches!(
                error,
                MachineLaunchGateError::Io(source) if source.raw_os_error() == Some(code)
            ));
        }
    }

    #[cfg(windows)]
    #[test]
    fn gate_sharing_holds_across_processes() {
        use std::{
            fs,
            process::Command,
            time::{SystemTime, UNIX_EPOCH},
        };

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "backstage-launch-gate-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        let _cleanup = CleanDirectory(&directory);

        assert!(matches!(
            MachineLaunchGate::acquire_launch(&directory),
            Err(MachineLaunchGateError::Io(error)) if error.kind() == io::ErrorKind::NotFound
        ));
        assert!(matches!(
            MachineLaunchGate::acquire_setup(&directory),
            Err(MachineLaunchGateError::Io(error)) if error.kind() == io::ErrorKind::NotFound
        ));

        let path = directory.join(MachineLaunchGate::FILE_NAME);
        File::create(&path).unwrap();
        let probe = |expected| {
            let result = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "machine_launch_gate::tests::probe_gate_sharing",
                    "--include-ignored",
                    "--format",
                    "pretty",
                ])
                .env("BACKSTAGE_TEST_GATE_DIRECTORY", &directory)
                .env("BACKSTAGE_TEST_GATE_PARENT_LEASE", expected)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && stdout.contains("1 passed;"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&result.stderr)
            );
        };

        let launch = MachineLaunchGate::acquire_launch(&directory).unwrap();
        probe("launch");
        drop(launch);

        let setup = MachineLaunchGate::acquire_setup(&directory).unwrap();
        probe("setup");
        drop(setup);

        probe("none");
        assert!(path.is_file());
    }

    #[cfg(windows)]
    struct CleanDirectory<'a>(&'a Path);

    #[cfg(windows)]
    impl Drop for CleanDirectory<'_> {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0.join(MachineLaunchGate::FILE_NAME));
            let _ = std::fs::remove_dir(self.0);
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "subprocess of gate_sharing_holds_across_processes"]
    fn probe_gate_sharing() {
        let Some(directory) = std::env::var_os("BACKSTAGE_TEST_GATE_DIRECTORY") else {
            return;
        };
        let expected = std::env::var("BACKSTAGE_TEST_GATE_PARENT_LEASE").unwrap();
        let path = Path::new(&directory);
        let launch = MachineLaunchGate::acquire_launch(path);
        if expected == "setup" {
            assert!(matches!(launch, Err(MachineLaunchGateError::Busy)));
        } else {
            assert!(launch.is_ok());
            drop(launch);
        }
        let setup = MachineLaunchGate::acquire_setup(path);
        if expected == "none" {
            assert!(setup.is_ok());
        } else {
            assert!(matches!(setup, Err(MachineLaunchGateError::Busy)));
        }
    }
}
