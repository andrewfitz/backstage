use crate::device::Session;
use crate::e1_direct_frames::DirectFrameReader;
use crate::e1_doctor_sample::{Sample, advancing};
use crate::run::emit;
use anyhow::{Context, Result, bail, ensure};
use backstage_display::DriverIdentity;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HANDLE};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::TaskScheduler::{
    IExecAction, IRegisteredTask, ITaskFolder, ITaskService, TaskScheduler,
};
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, Interface};

const WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(40);
const CLI_HASH: &str = "a7721266f6d9b25b1f8f566ef60f5ec0e7e54f84718ff2db3f24decc3a927d35";
const TRAY_HASH: &str = "ac99b96e444af0534e5edc0a0b940a9060109b4eb9d67f485de3103391bd437f";

pub(crate) struct Binaries<'a> {
    pub cli: &'a Path,
    pub tray: &'a Path,
}

struct Process(Child);

impl Process {
    fn wait(&mut self, verify: impl Fn() -> Result<()>) -> Result<ExitStatus> {
        let deadline = Instant::now() + WAIT;
        loop {
            verify()?;
            if let Some(status) = self.0.try_wait()? {
                return Ok(status);
            }
            ensure!(Instant::now() < deadline, "Doctor child did not finish");
            thread::sleep(POLL);
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

pub(crate) struct Observer<'a> {
    cli: &'a Path,
    tray_path: &'a Path,
    tray: Process,
    home: PathBuf,
    task: BSTR,
    driver: &'a DriverIdentity,
    session: u32,
    slot: u8,
    previous: Option<Sample>,
}

impl<'a> Observer<'a> {
    pub(crate) fn start(
        binaries: &'a Binaries<'a>,
        private_home: &Path,
        driver: &'a DriverIdentity,
        slot: u8,
    ) -> Result<Self> {
        ensure!(
            binaries.cli.is_absolute()
                && binaries
                    .cli
                    .file_name()
                    .is_some_and(|name| name == "backstage.exe")
                && binaries.tray == binaries.cli.with_file_name("backstage-tray.exe"),
            "Doctor requires the protected sibling CLI and tray paths"
        );
        verify_file(binaries.cli, CLI_HASH)?;
        verify_file(binaries.tray, TRAY_HASH)?;
        let session = Session::read()?;
        session.require_console()?;
        require_medium()?;
        let home = private_home.join("doctor-observer");
        fs::create_dir(&home).context("Create fresh alternate doctor home")?;
        let task = BSTR::from(backstage_ipc::daemon_task_name(&home, false)?);
        scheduler(|folder| {
            ensure!(
                get_task(folder, &task)?.is_none(),
                "Alternate-home doctor task already exists"
            );
            Ok(())
        })?;
        let task_name = task.to_string();
        emit(
            "e1-doctor-lifecycle",
            json!({"state":"starting","home":home,"taskName":task_name}),
        )?;
        let spawned = command(binaries.tray, &home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn();
        let tray = match spawned {
            Ok(child) => Process(child),
            Err(error) => {
                emit(
                    "e1-doctor-cleanup",
                    json!({"trayJoined":true,"taskAbsent":true}),
                )?;
                return Err(error).context("Start pinned Backstage tray in the leased console");
            }
        };
        Ok(Self {
            cli: binaries.cli,
            tray_path: binaries.tray,
            tray,
            home,
            task,
            driver,
            session: session.process,
            slot,
            previous: None,
        })
    }

    pub(crate) fn ready(&mut self, verify: &impl Fn() -> Result<()>) -> Result<()> {
        emit(
            "e1-doctor-lifecycle",
            json!({
                "state":"running","home":self.home,"taskName":self.task.to_string(),"trayPid":self.tray.0.id()
            }),
        )?;
        let deadline = Instant::now() + WAIT;
        loop {
            self.require_tray()?;
            let (code, status) = run_cli(self.cli, &self.home, &["status"], verify)?;
            if status["daemon"]["pid"] == self.tray.0.id() {
                ensure!(code == 0, "Pinned tray status returned {code}");
                self.require_envelope(&status)?;
                return Ok(());
            }
            ensure!(
                status["daemon"].is_null() && status["ok"] == true,
                "An unexpected daemon answered in the private home"
            );
            ensure!(
                Instant::now() < deadline,
                "The pinned tray did not become ready"
            );
            thread::sleep(POLL);
        }
    }

    fn require_tray(&mut self) -> Result<()> {
        ensure!(
            self.tray.0.try_wait()?.is_none(),
            "Pinned Backstage tray has exited"
        );
        Ok(())
    }

    fn require_envelope(&self, reply: &Value) -> Result<()> {
        ensure!(
            reply["daemon"]["pid"] == self.tray.0.id()
                && reply["home"]
                    .as_str()
                    .is_some_and(|home| Path::new(home) == self.home)
                && reply["elevated"] == false
                && reply["managedApps"].as_array().is_some_and(Vec::is_empty),
            "Doctor did not report the retained tray, empty private home and unelevated context"
        );
        Ok(())
    }

    pub(crate) fn observe(
        &mut self,
        phase: usize,
        trigger: u32,
        matched_cue: &impl Serialize,
        verify: &impl Fn() -> Result<()>,
    ) -> Result<Value> {
        self.require_tray()?;
        verify()?;
        let expected = json!({
            "trayPid": self.tray.0.id(), "home": self.home,
            "instanceId": self.driver.instance_id(), "interfacePath": self.driver.interface_path(),
            "consoleSession": self.session,
        });
        let log_direct = |point: &str, direct: Value| {
            emit(
                "e1-doctor-direct",
                json!({
                    "phase": phase, "trigger": trigger, "slot": self.slot, "attempt": 1,
                    "point": point, "observedMs": unsafe { GetTickCount64() },
                    "expected": expected, "matchedCue": matched_cue, "direct": direct,
                }),
            )
        };
        let reader = DirectFrameReader::open(self.driver);
        let snapshot = || match &reader {
            Ok(reader) => reader.snapshot(),
            Err(error) => json!({"ok":false,"error":format!("{error:#}")}),
        };
        log_direct("before", snapshot())?;
        let started_ms = unsafe { GetTickCount64() };
        let result = run_cli(self.cli, &self.home, &["doctor"], verify);
        let finished_ms = unsafe { GetTickCount64() };
        let raw = if let Ok((code, doctor)) = &result {
            let reported_daemon = &doctor["daemon"];
            emit(
                "e1-doctor-sample",
                json!({
                    "phase": phase, "trigger": trigger, "slot": self.slot, "attempt": 1,
                    "startedMs": started_ms, "finishedMs": finished_ms, "doctorExitCode": code,
                    "expected": expected,
                    "matchedCue": matched_cue,
                    "doctor": {
                        "ok": doctor["ok"], "home": doctor["home"], "version": doctor["version"],
                        "elevated": doctor["elevated"], "driver": doctor["driver"],
                        "isolated": doctor["isolated"], "problems": doctor["problems"],
                        "daemon": {
                            "pid": reported_daemon["pid"], "driver": reported_daemon["driver"],
                            "console": reported_daemon["console"], "guard": reported_daemon["guard"],
                            "placedSlots": reported_daemon["placedSlots"],
                        },
                    },
                }),
            )
        } else {
            Ok(())
        };
        let scope_after = verify();
        let direct_after = match &scope_after {
            Ok(()) => snapshot(),
            Err(error) => {
                json!({"ok":false,"error":format!("Skipped after unsafe lease or cue scope: {error:#}")})
            }
        };
        log_direct("after", direct_after)?;
        raw?;
        let (code, doctor) = result?;
        scope_after?;
        self.require_tray()?;
        self.require_envelope(&doctor)?;
        ensure!(
            code == 1
                && doctor["ok"] == false
                && doctor["driver"]["available"] == false
                && doctor["isolated"]["available"] == false,
            "The pinned guard-gated doctor returned unexpected availability or exit code ({code})"
        );
        let daemon = &doctor["daemon"];
        let driver = &daemon["driver"];
        let pin = &driver["device"];
        ensure!(
            pin["instance_id"]
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(self.driver.instance_id()))
                && pin["interface_path"]
                    .as_str()
                    .is_some_and(|path| path.eq_ignore_ascii_case(self.driver.interface_path()))
                && driver["driver_console_session"] == self.session
                && driver["session"]["process"] == self.session
                && driver["session"]["console"] == self.session
                && driver["session"]["input_desktop_is_default"] == true
                && daemon["console"]["activeUnlockedConsole"] == true
                && daemon["console"]["consoleDisplayOn"] == true
                && daemon["guard"]["qualified"] == false
                && daemon["guard"]["reason"]
                    == "the native cursor and focus guard has not been qualified"
                && daemon["placedSlots"].as_array().is_some_and(Vec::is_empty),
            "Doctor did not independently report the exact driver and unlocked console in observer mode"
        );
        let leases = driver["slots"]
            .as_array()
            .context("Doctor did not report driver slot ownership")?;
        ensure!(
            leases.len() == 8,
            "Doctor did not report eight driver slots"
        );
        for (index, lease) in leases.iter().enumerate() {
            let owned = index + 1 == usize::from(self.slot);
            ensure!(
                lease["slot"] == index + 1
                    && lease["journaled"] == false
                    && lease["cleanup_pending"] == false
                    && lease["request_uncertain"] == false
                    && lease["driver"]["owned_by_caller"] == 0
                    && lease["driver"]["state"] == u32::from(owned)
                    && (!owned
                        || (lease["driver"]["owner_session_id"] == self.session
                            && lease["driver"]["width"] == 1920
                            && lease["driver"]["height"] == 1080
                            && lease["driver"]["scale_percent"] == 100)),
                "Doctor saw unexpected ownership or geometry for slot {}",
                index + 1
            );
        }
        let sample = advancing(&driver["frameState"], self.slot, self.previous)?;
        self.previous = Some(sample);
        Ok(json!({
            "phase": phase, "trigger": trigger, "slot": self.slot,
            "generation": sample.generation.to_string(), "completedFrames": sample.completed,
            "state": "flowing", "intervalMillis": sample.interval_ms,
            "doctorExitCode": code, "doctor": doctor,
        }))
    }

    pub(crate) fn close(mut self) -> Result<()> {
        let stopped = (|| {
            if self.tray.0.try_wait()?.is_some() {
                bail!("The pinned tray exited without an authenticated shutdown");
            }
            let (code, stop) = run_cli(self.cli, &self.home, &["stop", "--all"], &|| Ok(()))?;
            ensure!(
                code == 0
                    && stop["ok"] == true
                    && stop["daemon"] == "stopped"
                    && stop["quit"].as_array().is_some_and(Vec::is_empty),
                "Unexpected authenticated stop result from private tray"
            );
            let status = self.tray.wait(|| Ok(()))?;
            ensure!(status.success(), "Pinned tray stopped with {status}");
            Ok(())
        })();
        let joined = (|| {
            if self.tray.0.try_wait()?.is_none() {
                self.tray.0.kill()?;
                self.tray.0.wait()?;
            }
            Ok::<_, io::Error>(())
        })();
        // Only a graceful product exit joins its task-registration thread.
        // After a forced exit, a scheduler child could still recreate the task.
        let task = if stopped.is_ok() && joined.is_ok() {
            scheduler(|folder| remove_owned_task(folder, &self.task, self.tray_path, &self.home))
        } else {
            Err(anyhow::anyhow!(
                "Could not prove that private task registration finished"
            ))
        };
        emit(
            "e1-doctor-cleanup",
            json!({"trayJoined":joined.is_ok(),"taskAbsent":task.is_ok()}),
        )?;
        joined?;
        stopped?;
        task
    }
}

fn command(binary: &Path, home: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .current_dir(home)
        .env("BACKSTAGE_HOME", home)
        .env("BACKSTAGE_SESSION", "e1-doctor-observer")
        .env("BACKSTAGE_TRAY", "off")
        .creation_flags(CREATE_NO_WINDOW.0);
    command
}

fn run_cli(
    binary: &Path,
    home: &Path,
    args: &[&str],
    verify: &impl Fn() -> Result<()>,
) -> Result<(i32, Value)> {
    let mut process = Process(
        command(binary, home)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?,
    );
    let stdout = process
        .0
        .stdout
        .take()
        .context("Missing doctor CLI stdout")?;
    let output = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        Ok::<_, io::Error>(bytes)
    });
    let status = process.wait(verify);
    drop(process);
    let bytes = output
        .join()
        .map_err(|_| anyhow::anyhow!("Doctor stdout reader panicked"))??;
    ensure!(bytes.len() <= 1024 * 1024, "Oversize doctor response");
    Ok((
        status?.code().context("Missing doctor CLI exit code")?,
        serde_json::from_slice(&bytes)?,
    ))
}

fn verify_file(path: &Path, expected: &str) -> Result<()> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    ensure!(
        format!("{:x}", hash.finalize()) == expected,
        "Unexpected 99e0d9b executable hash at {}",
        path.display()
    );
    Ok(())
}

fn require_medium() -> Result<()> {
    let mut handle = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle)? };
    let handle = crate::device::Handle(handle);
    let mut label = [0usize; 32];
    let mut returned = 0;
    unsafe {
        GetTokenInformation(
            handle.0,
            TokenIntegrityLevel,
            Some(label.as_mut_ptr().cast()),
            std::mem::size_of_val(&label) as u32,
            &mut returned,
        )?;
        ensure!(
            returned as usize >= std::mem::size_of::<TOKEN_MANDATORY_LABEL>(),
            "Missing token integrity SID"
        );
        let sid = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        ensure!(
            count > 0 && *GetSidSubAuthority(sid, u32::from(count - 1)) == 0x2000,
            "The doctor observer must inherit medium integrity"
        );
    }
    Ok(())
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn scheduler<T>(operation: impl FnOnce(&ITaskFolder) -> Result<T>) -> Result<T> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _apartment = Apartment;
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let empty = VARIANT::default();
        service.Connect(&empty, &empty, &empty, &empty)?;
        operation(&service.GetFolder(&BSTR::from(r"\"))?)
    }
}

fn get_task(folder: &ITaskFolder, name: &BSTR) -> Result<Option<IRegisteredTask>> {
    match unsafe { folder.GetTask(name) } {
        Ok(task) => Ok(Some(task)),
        Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(None),
        Err(error) => Err(error).context("Query exact private doctor task"),
    }
}

fn remove_owned_task(folder: &ITaskFolder, name: &BSTR, tray: &Path, home: &Path) -> Result<()> {
    if let Some(task) = get_task(folder, name)? {
        unsafe {
            let actions = task.Definition()?.Actions()?;
            let mut count = 0;
            actions.Count(&mut count)?;
            ensure!(
                count == 1,
                "Private doctor task unexpectedly has multiple actions"
            );
            let action: IExecAction = actions.get_Item(1)?.cast()?;
            let mut path = BSTR::new();
            let mut args = BSTR::new();
            action.Path(&mut path)?;
            action.Arguments(&mut args)?;
            ensure!(
                path.to_string()
                    .eq_ignore_ascii_case(&tray.to_string_lossy())
                    && args.to_string() == format!("--scheduled --home \"{}\"", home.display()),
                "The task no longer identifies the exact private doctor tray and home"
            );
            folder.DeleteTask(name, 0)?;
        }
    }
    ensure!(
        get_task(folder, name)?.is_none(),
        "Private doctor task remains registered"
    );
    Ok(())
}
