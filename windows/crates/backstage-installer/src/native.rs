use crate::protocol::{
    Action, UNINSTALL_RECEIPT_INCOMPLETE, action, installation_exit, uninstall_diagnostic,
    uninstallation_exit,
};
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
    process::{Command, ExitStatus},
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Wdk::System::SystemServices::RtlGetVersion,
    Win32::{
        Foundation::{
            CloseHandle, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_LOCK_VIOLATION,
            ERROR_SHARING_VIOLATION, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0,
        },
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_READ, FILE_SHARE_WRITE,
        },
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoCreateGuid, CoInitializeEx, CoUninitialize},
            Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW},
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
                FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_System, SEE_MASK_FLAG_NO_UI,
                SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
            },
            WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW, SW_SHOWNORMAL},
        },
    },
    core::GUID,
};

const INNER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/installer.exe"));
const GUARD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/guard.exe"));
const LOG_LIMIT: u64 = 8 * 1024 * 1024;
const QUALIFY: &str = "/APPFILES=1";
const SILENT: &str = "/VERYSILENT";
const MACHINE_PATH: &str = "/MACHINEPATH=1";
const SCRATCH_CLEANUP_FAILED: u8 = 25;
const MACHINE_PRUNE_FAILED: u8 = 26;
const UNINSTALL_RECEIPT_WAIT: Duration = Duration::from_secs(120);
const CLEANUP_RETRY_WAIT: Duration = Duration::from_secs(10);
const RETRY_INTERVAL: Duration = Duration::from_millis(100);
const APP_FILES_UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{9C2C288C-AF1D-4D09-9C7F-44409CFDA606}_is1";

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
    let child = matches!(
        parsed,
        Some(Action::Install { elevated: true, .. } | Action::Uninstall { elevated: true, .. })
    );
    let (code, message) = match dispatch(parsed) {
        Ok(0) => return 0,
        Ok(20) => (20, "Backstage is in use. Close it in every signed-in session and retry.".into()),
        Ok(22) => (22, "Backstage Setup requires Windows 11 24H2 or later and a package for this PC's native architecture.".into()),
        Ok(23) => (23, "Another Backstage setup operation is running.".into()),
        Ok(24) => (24, "Backstage applied the app files. Run setup again with /MACHINEPATH=1 to finish machine PATH registration.".into()),
        Ok(SCRATCH_CLEANUP_FAILED) => (SCRATCH_CLEANUP_FAILED, "Backstage Setup could not remove its protected temporary files. See the elevated setup diagnostic before retrying.".into()),
        Ok(MACHINE_PRUNE_FAILED) => (MACHINE_PRUNE_FAILED, "Backstage could not confirm that protected machine state was removed. Retry --uninstall-app-files.".into()),
        Ok(UNINSTALL_RECEIPT_INCOMPLETE) => (UNINSTALL_RECEIPT_INCOMPLETE, "Backstage could not confirm that the native uninstaller finished writing its protected receipt.".into()),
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
        io::Error::other("Use /APPFILES=1 to qualify install, --uninstall-app-files to remove the app files, or --cleanup-user for invoking-user profile cleanup.")
    })?;
    if INNER.is_empty() || GUARD.is_empty() {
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
            require_elevation_phase(elevated)?;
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
        Action::Uninstall { elevated, silent } => {
            require_elevation_phase(elevated)?;
            if elevated {
                with_scratch(|scratch| uninstall(scratch, silent))
            } else {
                let parameters = if silent {
                    "__machine-uninstall /VERYSILENT"
                } else {
                    "__machine-uninstall"
                };
                elevate(parameters)
            }
        }
        Action::CleanupUser => cleanup_user(),
    }
}

fn require_elevation_phase(elevated: bool) -> io::Result<()> {
    if elevated != is_elevated()? {
        return Err(io::Error::other(
            "Start Backstage Setup from an unelevated Windows session.",
        ));
    }
    Ok(())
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
        0 | 20 | 22 | 23 | 24 | 25 | 26 | 27 => exit as u8,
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
    if matches!(result, Ok(UNINSTALL_RECEIPT_INCOMPLETE)) {
        eprintln!(
            "Backstage kept the protected uninstall evidence in {}.",
            scratch.0.display()
        );
        return result;
    }
    if let Err(error) = retry_while(
        CLEANUP_RETRY_WAIT,
        || fs::remove_dir_all(&scratch.0),
        |result| result.as_ref().is_err_and(is_share_conflict),
    ) {
        eprintln!(
            "Setup result {result:?}. Could not remove protected directory {}: {error}",
            scratch.0.display()
        );
        return Ok(SCRATCH_CLEANUP_FAILED);
    }
    result
}

fn is_share_conflict(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        code == ERROR_SHARING_VIOLATION as i32 || code == ERROR_LOCK_VIOLATION as i32
    })
}

fn retry_while<T>(
    timeout: Duration,
    mut operation: impl FnMut() -> T,
    retry: impl Fn(&T) -> bool,
) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        let result = operation();
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !retry(&result) || remaining.is_zero() {
            return result;
        }
        thread::sleep(remaining.min(RETRY_INTERVAL));
    }
}

fn install(scratch: &Path, silent: bool, machine_path: bool) -> io::Result<u8> {
    let executable = scratch.join("setup.exe");
    let log = scratch.join("setup.log");
    let _image = write_image(&executable, INNER)?;
    let mut command = inno_command(&executable, scratch, &log, silent)?;
    command.arg(QUALIFY);
    if machine_path {
        command.arg(MACHINE_PATH);
    }
    let status = command.status()?;
    let contents = read_receipt(&log, status)?;
    let exit = installation_exit(status.code().unwrap_or(1) as u32, &contents, machine_path);
    if exit == 1 {
        eprintln!(
            "The bundled installer returned {status} without a successful Backstage receipt."
        );
    }
    Ok(exit)
}

fn write_image(executable: &Path, bytes: &[u8]) -> io::Result<File> {
    let mut file = File::create_new(executable)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(executable)
}

fn protected_command(executable: &Path, scratch: &Path) -> io::Result<Command> {
    let mut command = Command::new(executable);
    command
        .current_dir(scratch)
        .env("PATH", known_folder(&FOLDERID_System)?)
        .env("TEMP", scratch)
        .env("TMP", scratch);
    Ok(command)
}

fn inno_command(
    executable: &Path,
    scratch: &Path,
    log: &Path,
    silent: bool,
) -> io::Result<Command> {
    let mut command = protected_command(executable, scratch)?;
    // Inno expects quotes around only the value.
    let mut log_argument = OsString::from("/LOG=\"");
    log_argument.push(log.as_os_str());
    log_argument.push("\"");
    command.raw_arg(log_argument);
    command.arg("/NORESTART");
    if silent {
        command.args([SILENT, "/SUPPRESSMSGBOXES"]);
    }
    Ok(command)
}

fn read_receipt(log: &Path, status: ExitStatus) -> io::Result<Vec<u8>> {
    match File::open(log) {
        Ok(file) => read_bounded_log(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound && !status.success() => {
            Ok(Vec::new())
        }
        Err(error) => Err(error),
    }
}

fn read_bounded_log(file: File) -> io::Result<Vec<u8>> {
    let mut contents = Vec::new();
    file.take(LOG_LIMIT + 1).read_to_end(&mut contents)?;
    if contents.len() as u64 > LOG_LIMIT {
        return Err(io::Error::other(
            "Backstage Setup produced an oversized log.",
        ));
    }
    Ok(contents)
}

fn read_closed_uninstall_log(log: &Path) -> io::Result<Vec<u8>> {
    // Inno releases its installed launcher before its temporary second phase
    // writes the completion marker. An exclusive open waits out the writer in
    // this operation's private scratch directory before examining the footer.
    let result = retry_while(
        UNINSTALL_RECEIPT_WAIT,
        || {
            OpenOptions::new()
                .read(true)
                .share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(log)
        },
        |result| result.as_ref().is_err_and(is_share_conflict),
    );
    match result {
        Ok(file) => {
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            {
                return Err(io::Error::other(
                    "Backstage uninstall receipt is not a regular file.",
                ));
            }
            read_bounded_log(file)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

fn registered_uninstaller(executable: &Path) -> io::Result<bool> {
    let key = wide(OsStr::new(APP_FILES_UNINSTALL_KEY));
    let value_name = wide(OsStr::new("UninstallString"));
    let mut expected = OsString::from("\"");
    expected.push(executable);
    expected.push("\"");
    let expected = wide(&expected);
    let mut value = vec![0u16; expected.len()];
    let mut bytes = (value.len() * size_of::<u16>()) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value_name.as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            null_mut(),
            value.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    if status != ERROR_SUCCESS {
        return Err(io::Error::other(format!(
            "Could not read the native Backstage uninstall registration (Windows error {status})."
        )));
    }
    if bytes as usize != value.len() * size_of::<u16>() || value != expected {
        return Err(io::Error::other(
            "The native Backstage uninstall registration has an unexpected path or arguments.",
        ));
    }
    Ok(true)
}

fn uninstall(scratch: &Path, silent: bool) -> io::Result<u8> {
    let installed = known_folder(&FOLDERID_ProgramFiles)?.join("Backstage");
    let executable = installed.join("unins000.exe");
    let guard = scratch.join("backstage-install-guard.exe");
    let _guard_image = write_image(&guard, GUARD)?;
    if !registered_uninstaller(&executable)? {
        // Resume after a previous uninstaller exit. The guard requires that
        // app files and receipts are already gone before deleting empty state.
        return finish_uninstall(&guard, scratch, &installed);
    }
    let locks = lock_path(&executable)?;
    if InstalledMachine::for_executable(&executable)?.is_none() {
        return Err(io::Error::other(
            "Backstage uninstall requires the protected installation.",
        ));
    }
    let log = scratch.join("uninstall.log");
    let mut child = inno_command(&executable, scratch, &log, silent)?.spawn()?;
    // Inno must be able to delete its own installation after it has started.
    drop(locks);
    let status = child.wait()?;
    let contents = match read_closed_uninstall_log(&log) {
        Ok(contents) => contents,
        Err(error) => {
            eprintln!("Could not read the native uninstaller's completed protected log: {error}");
            return Ok(UNINSTALL_RECEIPT_INCOMPLETE);
        }
    };
    let exit = uninstallation_exit(status.code().unwrap_or(1) as u32, &contents);
    if exit != 0 {
        if exit == 1 {
            eprintln!(
                "The registered uninstaller returned {status} without a successful Backstage receipt."
            );
            if let Some(diagnostic) = uninstall_diagnostic(&contents) {
                eprintln!("{diagnostic}");
            }
        }
        return Ok(exit);
    }
    finish_uninstall(&guard, scratch, &installed)
}

fn finish_uninstall(guard: &Path, scratch: &Path, installed: &Path) -> io::Result<u8> {
    match prune_machine(guard, scratch, installed) {
        Ok(()) => Ok(0),
        result => {
            eprintln!("Protected machine state cleanup failed after uninstall: {result:?}.");
            Ok(MACHINE_PRUNE_FAILED)
        }
    }
}

fn prune_machine(guard: &Path, scratch: &Path, installed: &Path) -> io::Result<()> {
    let mut command = protected_command(guard, scratch)?;
    command.arg("prune-empty-install");
    let status = retry_while(
        CLEANUP_RETRY_WAIT,
        || command.status(),
        |result| {
            result
                .as_ref()
                .is_ok_and(|status| matches!(status.code(), Some(20 | 23)))
        },
    )?;
    if !status.success() {
        return Err(io::Error::other(format!("machine guard returned {status}")));
    }
    let state = known_folder(&FOLDERID_ProgramData)?.join("Backstage");
    for directory in [installed, &state] {
        match fs::symlink_metadata(directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "{} still exists",
                    directory.display()
                )));
            }
        }
    }
    Ok(())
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
