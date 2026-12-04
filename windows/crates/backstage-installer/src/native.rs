use crate::protocol::{Action, action, installation_exit};
use backstage_win::{
    InstalledMachine, MINIMUM_WINDOWS_BUILD, create_setup_directory, known_folder,
};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    mem::size_of,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
};
use windows_sys::{
    Wdk::System::SystemServices::RtlGetVersion,
    Win32::{
        Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_READ, FILE_SHARE_WRITE,
        },
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoCreateGuid, CoInitializeEx, CoUninitialize},
            SystemInformation::{
                IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, OSVERSIONINFOW,
            },
            Threading::{
                GetCurrentProcess, GetExitCodeProcess, INFINITE, IsWow64Process2, OpenProcessToken,
                WaitForSingleObject,
            },
        },
        UI::{
            Shell::{
                FOLDERID_ProgramFiles, FOLDERID_System, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC,
                SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
            },
            WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW, SW_SHOWNORMAL},
        },
    },
    core::GUID,
};

const INNER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/installer.exe"));
const LOG_LIMIT: u64 = 8 * 1024 * 1024;
const QUALIFY: &str = "/APPFILES=1";
const SILENT: &str = "/VERYSILENT";
const MACHINE_PATH: &str = "/MACHINEPATH=1";
const SCRATCH_CLEANUP_FAILED: u8 = 25;

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

struct Apartment;

impl Apartment {
    fn enter() -> io::Result<Self> {
        let result = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        if result < 0 {
            return Err(io::Error::other(format!(
                "Windows COM initialization failed: {result:#x}"
            )));
        }
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn is_elevated() -> io::Result<bool> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Handle(token);
    let mut elevation = TOKEN_ELEVATION::default();
    let mut written = 0;
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut written,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(elevation.TokenIsElevated != 0)
}

fn compatible() -> io::Result<bool> {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    let result = unsafe { RtlGetVersion(&mut version) };
    if result != 0 {
        return Err(io::Error::other(format!(
            "Windows version check failed: {result:#x}"
        )));
    }
    let mut process_machine = 0;
    let mut native_machine = 0;
    if unsafe {
        IsWow64Process2(
            GetCurrentProcess(),
            &mut process_machine,
            &mut native_machine,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let expected = if cfg!(target_arch = "aarch64") {
        IMAGE_FILE_MACHINE_ARM64
    } else {
        IMAGE_FILE_MACHINE_AMD64
    };
    Ok(version.dwBuildNumber >= MINIMUM_WINDOWS_BUILD
        && process_machine == 0
        && native_machine == expected)
}

pub fn run() -> u8 {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let parsed = action(&args.iter().map(OsString::as_os_str).collect::<Vec<_>>());
    let silent = args.iter().any(|arg| arg == SILENT);
    let child = matches!(parsed, Some(Action::Install { elevated: true, .. }));
    let (code, message) = match dispatch(parsed) {
        Ok(0) => return 0,
        Ok(20) => (20, "Backstage is in use. Close it in every signed-in session and retry.".into()),
        Ok(22) => (22, "Backstage Setup requires Windows 11 24H2 or later and a package for this PC's native architecture.".into()),
        Ok(23) => (23, "Another Backstage setup operation is running.".into()),
        Ok(24) => (24, "Backstage applied the app files. Run setup again with /MACHINEPATH=1 to finish machine PATH registration.".into()),
        Ok(SCRATCH_CLEANUP_FAILED) => (SCRATCH_CLEANUP_FAILED, "Backstage Setup could not remove its protected temporary files. See the elevated setup diagnostic before retrying.".into()),
        Ok(_) => (1, "Backstage Setup did not confirm that the operation completed.".into()),
        Err(error) if error.raw_os_error() == Some(ERROR_CANCELLED as i32) => return 2,
        Err(error) => (1, error.to_string()),
    };
    eprintln!("{message}");
    if !silent && !child {
        unsafe {
            MessageBoxW(
                null_mut(),
                wide(OsStr::new(&message)).as_ptr(),
                wide(OsStr::new("Backstage Setup")).as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    code
}

fn dispatch(action: Option<Action>) -> io::Result<u8> {
    let action = action.ok_or_else(|| {
        io::Error::other("For app-file qualification, run Backstage Setup with /APPFILES=1 and optionally /VERYSILENT and /MACHINEPATH=1. Use --cleanup-user for invoking-user profile cleanup.")
    })?;
    if INNER.is_empty() {
        return Err(io::Error::other(
            "This build has no bundled Backstage installer.",
        ));
    }
    if !compatible()? {
        return Ok(22);
    }
    match action {
        Action::Install {
            elevated,
            silent,
            machine_path,
        } => {
            if elevated != is_elevated()? {
                return Err(io::Error::other(
                    "Start Backstage Setup from an unelevated Windows session.",
                ));
            }
            if elevated {
                with_scratch(|scratch| install(scratch, silent, machine_path))
            } else {
                let mut parameters = format!("__machine-install {QUALIFY}");
                if silent {
                    parameters.push_str(&format!(" {SILENT}"));
                }
                if machine_path {
                    parameters.push_str(&format!(" {MACHINE_PATH}"));
                }
                elevate(&parameters)
            }
        }
        Action::CleanupUser => cleanup_user(),
    }
}

// Deny deletion while a pathname is used across the shell handoff. Open
// components from the root so a junction or a replaced ancestor fails closed.
fn lock_path(path: &Path) -> io::Result<Vec<File>> {
    if !path.is_absolute() {
        return Err(io::Error::other(
            "Setup requires an absolute executable path.",
        ));
    }
    let mut ancestors: Vec<_> = path.ancestors().filter(|part| part.is_absolute()).collect();
    ancestors.reverse();
    let mut locks = Vec::with_capacity(ancestors.len());
    for component in ancestors {
        let directory = component != path;
        let file = OpenOptions::new()
            .read(true)
            .share_mode(if directory {
                FILE_SHARE_READ | FILE_SHARE_WRITE
            } else {
                FILE_SHARE_READ
            })
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(component)?;
        let metadata = file.metadata()?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || (directory && !metadata.is_dir())
            || (!directory && !metadata.is_file())
        {
            return Err(io::Error::other(
                "Setup encountered a redirected executable path.",
            ));
        }
        locks.push(file);
    }
    Ok(locks)
}

fn elevate(parameters: &str) -> io::Result<u8> {
    let path = env::current_exe()?;
    let _locks = lock_path(&path)?;
    let _com = Apartment::enter()?;
    let verb = wide(OsStr::new("runas"));
    let executable = wide(path.as_os_str());
    let parameters = wide(OsStr::new(parameters));
    let directory = known_folder(&FOLDERID_ProgramFiles)?;
    let directory = wide(directory.as_os_str());
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(),
        lpFile: executable.as_ptr(),
        lpParameters: parameters.as_ptr(),
        lpDirectory: directory.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut launch) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if launch.hProcess.is_null() {
        return Err(io::Error::other(
            "Windows supplied no setup process handle.",
        ));
    }
    let process = Handle(launch.hProcess);
    if unsafe { WaitForSingleObject(process.0, INFINITE) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    let mut exit = 1;
    if unsafe { GetExitCodeProcess(process.0, &mut exit) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(match exit {
        0 | 20 | 22 | 23 | 24 => exit as u8,
        value if value == u32::from(SCRATCH_CLEANUP_FAILED) => SCRATCH_CLEANUP_FAILED,
        _ => 1,
    })
}

struct Scratch(PathBuf);

impl Scratch {
    fn create() -> io::Result<Self> {
        let mut id: GUID = unsafe { std::mem::zeroed() };
        let result = unsafe { CoCreateGuid(&mut id) };
        if result < 0 {
            return Err(io::Error::other(format!(
                "Windows could not allocate a setup directory ID: {result:#x}"
            )));
        }
        let directory = known_folder(&FOLDERID_ProgramFiles)?.join(format!(
            "Backstage-Setup-{:08x}-{:04x}-{:04x}-{:016x}",
            id.data1,
            id.data2,
            id.data3,
            u64::from_be_bytes(id.data4)
        ));
        create_setup_directory(&directory)?;
        Ok(Self(directory))
    }
}

fn with_scratch(operation: impl FnOnce(&Path) -> io::Result<u8>) -> io::Result<u8> {
    let scratch = Scratch::create()?;
    let result = operation(&scratch.0);
    if let Err(error) = fs::remove_dir_all(&scratch.0) {
        eprintln!(
            "Setup result {result:?}. Could not remove protected directory {}: {error}",
            scratch.0.display()
        );
        return Ok(SCRATCH_CLEANUP_FAILED);
    }
    result
}

fn install(scratch: &Path, silent: bool, machine_path: bool) -> io::Result<u8> {
    let executable = scratch.join("setup.exe");
    let log = scratch.join("setup.log");
    {
        let mut file = File::create_new(&executable)?;
        file.write_all(INNER)?;
        file.sync_all()?;
    }
    let _image = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&executable)?;
    let mut command = Command::new(&executable);
    command
        .current_dir(scratch)
        .env("PATH", known_folder(&FOLDERID_System)?)
        .env("TEMP", scratch)
        .env("TMP", scratch)
        .arg(QUALIFY);
    if machine_path {
        command.arg(MACHINE_PATH);
    }
    // Inno requires quotes around the value, rather than around the whole switch.
    let mut log_argument = OsString::from("/LOG=\"");
    log_argument.push(log.as_os_str());
    log_argument.push("\"");
    command.raw_arg(log_argument);
    command.arg("/NORESTART");
    if silent {
        command.args([SILENT, "/SUPPRESSMSGBOXES"]);
    }
    let status = command.status()?;
    let mut contents = Vec::new();
    match File::open(&log) {
        Ok(file) => {
            file.take(LOG_LIMIT + 1).read_to_end(&mut contents)?;
            if contents.len() as u64 > LOG_LIMIT {
                return Err(io::Error::other(
                    "Backstage Setup produced an oversized log.",
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound && !status.success() => {}
        Err(error) => return Err(error),
    }
    let exit = installation_exit(status.code().unwrap_or(1) as u32, &contents, machine_path);
    if exit == 1 {
        eprintln!(
            "The bundled installer returned {status} without a successful Backstage receipt."
        );
    }
    Ok(exit)
}

fn cleanup_user() -> io::Result<u8> {
    if is_elevated()? {
        return Err(io::Error::other(
            "Run Backstage profile cleanup as the invoking user, without elevation.",
        ));
    }
    let installed = known_folder(&FOLDERID_ProgramFiles)?.join("Backstage");
    let executable = installed.join("backstage.exe");
    let _locks = lock_path(&executable)?;
    if InstalledMachine::for_executable(&executable)?.is_none() {
        return Err(io::Error::other(
            "Backstage profile cleanup requires the protected installed CLI.",
        ));
    }
    let status = Command::new(executable)
        .arg("__cleanup-user")
        .current_dir(installed)
        .status()?;
    Ok(if status.success() { 0 } else { 1 })
}
