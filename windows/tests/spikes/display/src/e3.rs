//! Private E3 controller. Pointer stimulus is external. Only the owned challenger
//! can request focus, and only for its own window.
use crate::device::Handle;
use crate::topology::Path;
use anyhow::{Context, Result, bail, ensure};
use backstage_guard::{
    CursorTrial, GuardActor, GuardActorStatus, GuardLease, GuardScope, GuardSlot,
};
use backstage_launch::{AdoptedWindow, Monitor, ProcessIdentity, Window};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Write},
    os::windows::ffi::OsStrExt,
    os::windows::fs::MetadataExt,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{FILETIME, HLOCAL, HWND, LocalFree, POINT, RECT, WAIT_TIMEOUT},
    Security::{
        AccessCheck,
        Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT},
        Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
        DACL_SECURITY_INFORMATION, DuplicateToken, GENERIC_MAPPING, GROUP_SECURITY_INFORMATION,
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, IsValidSid,
        OWNER_SECURITY_INFORMATION, PRIVILEGE_SET, PSECURITY_DESCRIPTOR, SecurityImpersonation,
        TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel,
    },
    Storage::FileSystem::{
        DELETE, FILE_ALL_ACCESS, FILE_APPEND_DATA, FILE_DELETE_CHILD, FILE_GENERIC_EXECUTE,
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
        FILE_WRITE_EA, WRITE_DAC, WRITE_OWNER,
    },
    System::{
        Com::CoTaskMemFree,
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
        RemoteDesktop::ProcessIdToSessionId,
        SystemInformation::GetTickCount64,
        Threading::{
            CREATE_NO_WINDOW, GetCurrentProcess, GetCurrentProcessId, GetProcessTimes, OpenProcess,
            OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
        },
    },
    UI::{
        Shell::{FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
        WindowsAndMessaging::{
            FindWindowExW, GetClassNameW, GetForegroundWindow, GetPhysicalCursorPos, GetWindowRect,
            GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        },
    },
};
use windows::core::{PCWSTR, PWSTR};

#[path = "../../senses/guard/cursor_repeat_protocol.rs"]
mod cursor_repeat_protocol;
use cursor_repeat_protocol::{Mode as CursorRepeat, ORIGIN, bounded_crossing};

const ACTION_TIMEOUT: Duration = Duration::from_secs(30);
const LIMIT: u32 = 10_000;
const MEDIUM: u32 = 0x2000;
const HIGH: u32 = 0x3000;

pub(crate) struct Case {
    front_integrity: u32,
    phase: Phase,
}

#[derive(PartialEq, Eq)]
enum Phase {
    Baseline,
    FocusBaseline,
    Cursor,
    CursorCommission,
    CursorCalibration,
    CursorSetupCalibration,
    CursorSetupCommission,
    CursorWideCommission,
    CursorRepeat(CursorRepeat),
    Intrusion,
    IntrusionYield,
    IntrusionRepeat(u32),
    Elevation,
    PreShow,
}

impl Case {
    pub(crate) fn pre_show() -> Self {
        Self {
            front_integrity: MEDIUM,
            phase: Phase::PreShow,
        }
    }

    pub(crate) fn parse(case: &str, phase: &str) -> Result<Self> {
        let front_integrity = match case {
            "ordinary" => MEDIUM,
            "elevated" => HIGH,
            _ => bail!("Expected ordinary or elevated foreground case"),
        };
        let phase = match (front_integrity, phase) {
            (_, "baseline") => Phase::Baseline,
            (_, "focus-baseline") => Phase::FocusBaseline,
            (MEDIUM, "cursor") => Phase::Cursor,
            (MEDIUM, "cursor-commission") => Phase::CursorCommission,
            (MEDIUM, "cursor-calibration") => Phase::CursorCalibration,
            (MEDIUM, "cursor-owned-setup") => Phase::CursorSetupCalibration,
            (MEDIUM, "cursor-owned-setup-guarded") => Phase::CursorSetupCommission,
            (MEDIUM, "cursor-owned-setup-64-guarded") => Phase::CursorWideCommission,
            (MEDIUM, "intrusion") => Phase::Intrusion,
            (MEDIUM, "intrusion-yield") => Phase::IntrusionYield,
            (MEDIUM, "intrusion-repeat-2") => Phase::IntrusionRepeat(2),
            (MEDIUM, "intrusion-repeat-10000") => Phase::IntrusionRepeat(LIMIT),
            (HIGH, "elevation") => Phase::Elevation,
            (MEDIUM, phase) => Phase::CursorRepeat(
                CursorRepeat::parse(phase).context("Unsupported ordinary E3 phase")?,
            ),
            _ => bail!("Unsupported combination of foreground integrity and E3 phase"),
        };
        Ok(Self {
            front_integrity,
            phase,
        })
    }

    pub(crate) fn wider_diagnostic(&self) -> bool {
        matches!(
            self.phase,
            Phase::CursorWideCommission | Phase::CursorRepeat(_)
        )
    }
}

pub(crate) fn verify_stage() -> Result<()> {
    verify_protected_stage(false)
}

pub(crate) fn verify_pre_show_stage() -> Result<()> {
    verify_protected_stage(true)
}

fn verify_protected_stage(pre_show: bool) -> Result<()> {
    let raw = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)? };
    let directory = unsafe { raw.to_string() };
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    let program_files = std::fs::canonicalize(directory?)?;
    let image = std::env::current_exe()?;
    let stage = image.parent().context("Missing probe staging directory")?;
    let stage_name = stage
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let suffix = if pre_show {
        stage_name
            .strip_prefix("Backstage-E2-")
            .and_then(|name| name.strip_suffix(".inputs"))
    } else {
        stage_name.strip_prefix("Backstage-E3-")
    };
    ensure!(
        suffix.is_some_and(|suffix| (1..=70).contains(&suffix.len())
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
            && std::fs::canonicalize(stage)?.parent() == Some(&program_files)
            && std::fs::symlink_metadata(stage)?.file_attributes() & 0x400 == 0,
        "Use the administrator-staged trial directory under native Program Files"
    );
    let mut primary = Default::default();
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY,
            &mut primary,
        )?
    };
    let primary = Handle(primary);
    ensure!(
        token_integrity(&primary)? == MEDIUM,
        "E3 controller requires medium integrity"
    );
    let mut token = Default::default();
    unsafe { DuplicateToken(primary.0, SecurityImpersonation, &mut token)? };
    let token = Handle(token);
    check_read_only(stage, &token)?;
    for file in [
        &image,
        &stage.join(if pre_show {
            "backstage_fixture_hook.dll"
        } else {
            "keys.exe"
        }),
        &stage.join("e8-launch.exe"),
        &stage.join("e8-fixture.exe"),
    ] {
        let metadata = std::fs::symlink_metadata(file)?;
        ensure!(
            metadata.is_file() && metadata.file_attributes() & 0x400 == 0,
            "Staged E3 image is missing or is a reparse point"
        );
        check_read_only(file, &token)?;
    }
    Ok(())
}

struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

fn check_read_only(path: &std::path::Path, token: &Handle) -> Result<()> {
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(path.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            &mut descriptor,
        )
        .ok()?;
    }
    let descriptor = SecurityDescriptor(descriptor);
    let mapping = GENERIC_MAPPING {
        GenericRead: FILE_GENERIC_READ.0,
        GenericWrite: FILE_GENERIC_WRITE.0,
        GenericExecute: FILE_GENERIC_EXECUTE.0,
        GenericAll: FILE_ALL_ACCESS.0,
    };
    let mut privileges = PRIVILEGE_SET::default();
    let mut size = size_of::<PRIVILEGE_SET>() as u32;
    let mut rights = 0;
    let mut permitted = Default::default();
    const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
    unsafe {
        AccessCheck(
            descriptor.0,
            token.0,
            MAXIMUM_ALLOWED,
            &mapping,
            Some(&mut privileges),
            &mut size,
            &mut rights,
            &mut permitted,
        )?
    };
    let mutation = FILE_WRITE_DATA
        | FILE_APPEND_DATA
        | FILE_WRITE_EA
        | FILE_WRITE_ATTRIBUTES
        | FILE_DELETE_CHILD
        | DELETE
        | WRITE_DAC
        | WRITE_OWNER;
    ensure!(
        permitted.as_bool() && rights & mutation.0 == 0,
        "The interactive token can modify the E3 stage or its binaries"
    );
    Ok(())
}

fn emit(record: Value) -> Result<()> {
    let mut output = io::stdout().lock();
    writeln!(output, "{record}")?;
    output.flush()?;
    Ok(())
}

struct Commands(mpsc::Receiver<io::Result<String>>);

impl Commands {
    fn start() -> Result<Self> {
        let (send, receive) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("e3-operator".into())
            .spawn(move || {
                for line in io::stdin().lock().lines() {
                    if send.send(line).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self(receive))
    }

    fn next(&self) -> Result<String> {
        self.next_within(ACTION_TIMEOUT)
    }

    fn next_within(&self, duration: Duration) -> Result<String> {
        let input = self
            .0
            .recv_timeout(duration)
            .context("E3 operator command")??;
        ensure!(input.is_ascii() && input.len() <= 64, "Invalid E3 command");
        Ok(input)
    }

    fn expect(&self, command: &str) -> Result<()> {
        ensure!(self.next()? == command, "Expected {command}");
        Ok(())
    }

    fn expect_by(&self, command: &str, deadline: Instant) -> Result<()> {
        let timeout = deadline
            .checked_duration_since(Instant::now())
            .context("Cursor repetition deadline expired")?;
        ensure!(
            self.next_within(timeout.min(ACTION_TIMEOUT))? == command,
            "Expected {command}"
        );
        ensure!(
            Instant::now() < deadline,
            "Cursor repetition deadline expired"
        );
        Ok(())
    }
}

struct Fixture {
    hwnd: HWND,
    pid: u32,
    thread: u32,
    process: Handle,
    birth: u64,
}

struct Launcher {
    child: Child,
    output: mpsc::Receiver<io::Result<String>>,
    fixture: Option<Handle>,
}

impl Launcher {
    fn spawn(slot: Monitor) -> Result<(Self, Value)> {
        Self::spawn_fixture(slot, "unguarded", "ready")
    }

    fn spawn_fixture(slot: Monitor, mode: &str, first_event: &str) -> Result<(Self, Value)> {
        let mut random = [0; 16];
        unsafe { BCryptGenRandom(None, &mut random, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok()?;
        let nonce: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let exe = std::env::current_exe()?.with_file_name("e8-launch.exe");
        let child = Command::new(exe)
            .args([
                "--run-nonce",
                &nonce,
                "--mode",
                mode,
                "--x",
                &(slot.left + 100).to_string(),
                "--y",
                &(slot.top + 100).to_string(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()?;
        let (send, receiver) = mpsc::sync_channel(8);
        let mut launcher = Self {
            child,
            output: receiver,
            fixture: None,
        };
        let output = launcher
            .child
            .stdout
            .take()
            .context("Missing fixture stdout")?;
        let errors = launcher
            .child
            .stderr
            .take()
            .context("Missing fixture stderr")?;
        thread::Builder::new()
            .name("e3-fixture-errors".into())
            .spawn(move || {
                let _ = io::copy(&mut io::BufReader::new(errors), &mut io::stderr());
            })?;
        thread::Builder::new()
            .name("e3-fixture".into())
            .spawn(move || {
                for line in io::BufReader::new(output).lines() {
                    if send.send(line).is_err() {
                        break;
                    }
                }
            })?;
        // The launcher records the suspension count before releasing the
        // cooperative initialization pipe in the gated test.
        let resume = (mode == "pre-show")
            .then(|| launcher.receive())
            .transpose()?;
        let ready = launcher.receive()?;
        ensure!(
            ready["event"] == first_event && ready["mode"] == mode && ready["run_nonce"] == nonce,
            "Challenger failed to start with the exact trial nonce"
        );
        let pid = fixture_pid(&ready)?;
        if let Some(resume) = resume {
            ensure!(
                resume["event"] == "launcher-resumed"
                    && resume["run_nonce"] == nonce
                    && resume["fixture_pid"] == pid
                    && resume["previous_suspend_count"] == 1
                    && resume["private_job"] == true,
                "Fixture suspension and job receipt did not match"
            );
        }
        launcher.fixture = Some(Handle(unsafe {
            OpenProcess(PROCESS_SYNCHRONIZE, false, pid)?
        }));
        Ok((launcher, ready))
    }

    fn receive(&self) -> Result<Value> {
        self.receive_within(ACTION_TIMEOUT)
    }

    fn receive_within(&self, timeout: Duration) -> Result<Value> {
        let line = self
            .output
            .recv_timeout(timeout)
            .context("No challenger record")??;
        Ok(serde_json::from_str(&line)?)
    }

    fn send(&mut self, command: &str) -> Result<()> {
        let input = self.child.stdin.as_mut().context("Missing fixture stdin")?;
        writeln!(input, "{command}")?;
        input.flush()?;
        Ok(())
    }

    fn finish(&mut self, ready: &Value) -> Result<()> {
        self.send("done")?;
        let done = self.receive()?;
        ensure!(
            done["event"] == "done"
                && done["run_nonce"] == ready["run_nonce"]
                && done["fixture_pid"] == ready["fixture_pid"]
                && done["fixture_birth_100ns"] == ready["fixture_birth_100ns"],
            "Expected completion from the owned challenger"
        );
        let deadline = Instant::now() + ACTION_TIMEOUT;
        loop {
            if let Some(exit) = self.child.try_wait()? {
                ensure!(
                    exit.success(),
                    "Owned fixture launcher did not exit successfully"
                );
                let process = self
                    .fixture
                    .as_ref()
                    .context("Missing held fixture process")?;
                ensure!(
                    unsafe { WaitForSingleObject(process.0, 0) }
                        == windows::Win32::Foundation::WAIT_OBJECT_0,
                    "Owned fixture remained live after launcher completion"
                );
                return Ok(());
            }
            ensure!(
                Instant::now() < deadline,
                "Timed out waiting for owned fixture exit"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Launcher {
    fn drop(&mut self) {
        // e8-launch owns a private job with kill-on-close. End the owned
        // challenger before the surrounding driver trial releases its output.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(process) = &self.fixture {
            let status =
                unsafe { WaitForSingleObject(process.0, ACTION_TIMEOUT.as_millis() as u32) };
            if status != windows::Win32::Foundation::WAIT_OBJECT_0 {
                eprintln!("E3 launcher teardown could not confirm owned fixture exit");
            }
        }
    }
}

fn fixture_pid(ready: &Value) -> Result<u32> {
    let pid = u32::try_from(
        ready["fixture_pid"]
            .as_u64()
            .context("Missing challenger PID")?,
    )?;
    ensure!(pid != 0, "Invalid challenger PID");
    Ok(pid)
}

fn integrity(process: &Handle) -> Result<u32> {
    let mut token = Default::default();
    unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token)? };
    let token = Handle(token);
    token_integrity(&token)
}

fn token_integrity(token: &Handle) -> Result<u32> {
    let mut required = 0;
    let _ = unsafe { GetTokenInformation(token.0, TokenIntegrityLevel, None, 0, &mut required) };
    ensure!(
        required as usize >= size_of::<TOKEN_MANDATORY_LABEL>() && required <= 4096,
        "Unexpected integrity label size"
    );
    let mut buffer = vec![0usize; (required as usize).div_ceil(size_of::<usize>())];
    unsafe {
        GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr().cast()),
            required,
            &mut required,
        )?;
        let label = &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        ensure!(
            IsValidSid(label.Label.Sid).as_bool(),
            "Invalid integrity SID"
        );
        let count = *GetSidSubAuthorityCount(label.Label.Sid);
        ensure!(count > 0, "Empty integrity SID");
        Ok(*GetSidSubAuthority(label.Label.Sid, u32::from(count - 1)))
    }
}

impl Fixture {
    fn open(pid: u32, class: PCWSTR, executable: &str, expected: u32) -> Result<Self> {
        Self::open_at_visibility(pid, class, executable, expected, true)
    }

    fn open_at_visibility(
        pid: u32,
        class: PCWSTR,
        executable: &str,
        expected: u32,
        visible: bool,
    ) -> Result<Self> {
        let mut own_session = 0;
        let mut session = 0;
        unsafe {
            ProcessIdToSessionId(GetCurrentProcessId(), &mut own_session)?;
            ProcessIdToSessionId(pid, &mut session)?;
        }
        ensure!(
            session != 0 && session == own_session,
            "Fixture is outside the owned console session"
        );
        let process = Handle(unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )?
        });
        ensure!(
            integrity(&process)? == expected,
            "Fixture integrity does not match the specified case"
        );
        let mut image = vec![0; 32768];
        let mut size = image.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                process.0,
                PROCESS_NAME_WIN32,
                PWSTR(image.as_mut_ptr()),
                &mut size,
            )?
        };
        let actual = PathBuf::from(String::from_utf16(&image[..size as usize])?);
        let expected = std::env::current_exe()?.with_file_name(executable);
        let expected = std::fs::canonicalize(expected)?;
        ensure!(
            std::fs::canonicalize(actual)? == expected,
            "Fixture image did not match the protected sibling executable"
        );

        let mut previous = None;
        let mut matched = None;
        while let Ok(hwnd) = unsafe { FindWindowExW(None, previous, class, PCWSTR::null()) } {
            previous = Some(hwnd);
            let mut owner = 0;
            let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
            if owner == pid && thread != 0 {
                ensure!(
                    matched.replace((hwnd, thread)).is_none(),
                    "Fixture class has multiple windows"
                );
            }
        }
        let (hwnd, thread) = matched.context("Fixture window not found")?;
        let [mut born, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe { GetProcessTimes(process.0, &mut born, &mut exit, &mut kernel, &mut user)? };
        let birth = (u64::from(born.dwHighDateTime) << 32) | u64::from(born.dwLowDateTime);
        let fixture = Self {
            hwnd,
            pid,
            thread,
            process,
            birth,
        };
        fixture.check_visibility(class, visible)?;
        Ok(fixture)
    }

    fn observed(&self, event: &str, ready: &Value, integrity: u32) -> Result<Value> {
        let mut qpc = 0;
        let mut frequency = 0;
        unsafe {
            QueryPerformanceFrequency(&mut frequency)?;
            QueryPerformanceCounter(&mut qpc)?;
        }
        let tick = unsafe { GetTickCount64() } as u32;
        let mut owner = 0;
        ensure!(
            qpc > 0
                && frequency > 0
                && unsafe { GetForegroundWindow() } == self.hwnd
                && unsafe { WaitForSingleObject(self.process.0, 0) } == WAIT_TIMEOUT
                && unsafe { GetWindowThreadProcessId(self.hwnd, Some(&mut owner)) } == self.thread
                && owner == self.pid
                && unsafe { GetForegroundWindow() } == self.hwnd,
            "Expected the exact live foreground window"
        );
        Ok(json!({
            "event":event, "run_nonce":ready["run_nonce"], "qpc":qpc, "qpc_frequency":frequency,
            "tick32_ms":tick,
            "foreground_pid":self.pid, "foreground_birth_100ns":self.birth,
            "foreground_window":format!("{:#x}", self.hwnd.0 as usize),
            "foreground_thread":self.thread, "foreground_integrity":integrity,
        }))
    }

    fn check(&self, class: PCWSTR) -> Result<Monitor> {
        self.check_visibility(class, true)
    }

    fn check_visibility(&self, class: PCWSTR, visible: bool) -> Result<Monitor> {
        let mut pid = 0;
        let mut name = [0; 64];
        let length = unsafe { GetClassNameW(self.hwnd, &mut name) };
        ensure!(
            unsafe { WaitForSingleObject(self.process.0, 0) } == WAIT_TIMEOUT
                && unsafe { GetWindowThreadProcessId(self.hwnd, Some(&mut pid)) } == self.thread
                && pid == self.pid
                && length > 0
                && &name[..length as usize] == unsafe { class.as_wide() }
                && unsafe {
                    IsWindowVisible(self.hwnd).as_bool() == visible
                        && !IsIconic(self.hwnd).as_bool()
                },
            "Fixture identity or visibility changed"
        );
        let mut rect = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut rect)? };
        Ok(Monitor {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        })
    }
}

fn within_yield_bound(receipt: &Value, settled: &Value) -> bool {
    let (Some(start), Some(end), Some(seen), Some(frequency)) = (
        receipt["qpc"].as_i64(),
        receipt["qpc_end"].as_i64(),
        settled["qpc"].as_i64(),
        settled["qpc_frequency"].as_i64(),
    ) else {
        return false;
    };
    start > 0 && start <= end && end <= seen && frequency > 0 && seen - start <= frequency / 2
}

fn contains(bounds: Monitor, x: i32, y: i32) -> bool {
    (bounds.left..bounds.right).contains(&x) && (bounds.top..bounds.bottom).contains(&y)
}

fn wholly_inside(inner: Monitor, outer: Monitor) -> bool {
    inner.left >= outer.left
        && inner.top >= outer.top
        && inner.right <= outer.right
        && inner.bottom <= outer.bottom
}

fn physical_cursor() -> Result<POINT> {
    let mut point = POINT::default();
    unsafe { GetPhysicalCursorPos(&mut point)? };
    Ok(point)
}

fn cursor_inside(bounds: Monitor) -> Result<bool> {
    let point = physical_cursor()?;
    Ok(contains(bounds, point.x, point.y))
}

struct Lease(GuardLease);

fn pre_show_fixture(slot: Monitor, verify: impl Fn() -> Result<()>) -> Result<()> {
    let class = windows::core::w!("BackstageE8Challenger");
    verify()?;
    let (mut launcher, pre) = Launcher::spawn_fixture(slot, "pre-show", "pre-show")?;
    let pid = fixture_pid(&pre)?;
    let fixture = Fixture::open_at_visibility(pid, class, "e8-fixture.exe", MEDIUM, false)?;
    let hwnd = fixture.hwnd.0 as usize;
    let identity = ProcessIdentity {
        pid,
        created_at: fixture.birth,
    };
    let window_record = format!("{hwnd:#x}");
    let before = fixture.check_visibility(class, false)?;
    ensure!(
        pre["fixture_birth_100ns"] == fixture.birth
            && pre["fixture_window"] == window_record
            && pre["cooperative_placement"] == true
            && wholly_inside(before, slot)
            && unsafe { GetForegroundWindow() } != fixture.hwnd,
        "The exact fixture is not hidden inside the leased nonprimary output"
    );
    // Adoption accepts a visible, restored HWND only. Preserve that production boundary.
    ensure!(
        AdoptedWindow::prepare(hwnd).is_err(),
        "A hidden fixture was eligible for adoption"
    );
    emit(
        json!({"event":"e8-hidden-verified","fixturePid":pid,"fixtureBirth":fixture.birth,
        "fixtureWindow":window_record,"windowBounds":before,"slotBounds":slot,"qpc":pre["qpc"]}),
    )?;
    verify()?;
    launcher.send("show")?;
    let shown = launcher.receive()?;
    let after = fixture.check(class)?;
    ensure!(
        shown["event"] == "ready"
            && shown["mode"] == "pre-show"
            && shown["run_nonce"] == pre["run_nonce"]
            && shown["fixture_pid"] == pid
            && shown["fixture_birth_100ns"] == fixture.birth
            && shown["fixture_window"] == window_record
            && shown["cooperative_placement"] == true
            && shown["fixture_foreground"] == false
            && shown["qpc"]
                .as_i64()
                .zip(pre["qpc"].as_i64())
                .is_some_and(|(second, first)| second > first)
            && after == before
            && unsafe { GetForegroundWindow() } != fixture.hwnd,
        "The same fixture did not show without a move or activation"
    );
    verify()?;
    let adoption = AdoptedWindow::prepare(hwnd)?;
    ensure!(
        adoption.identity() == identity && adoption.ownership().owns_window(hwnd, identity)?,
        "Visible adoption preflight did not preserve the owned fixture identity"
    );
    launcher.finish(&pre)?;
    verify()?;
    emit(
        json!({"event":"e8-pre-show-proof","slotBounds":slot,"windowBounds":after,
        "fixturePid":pid,"fixtureBirth":fixture.birth,"fixtureWindow":window_record,
        "preShowQpc":pre["qpc"],"shownQpc":shown["qpc"],"runNonce":pre["run_nonce"],
        "previousSuspendCount":1,"privateJob":true,
        "hiddenVerified":true,"fixtureNotForegroundAtShow":true,"adoptionPrepared":true,"processesJoined":true}),
    )
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.revoke();
    }
}

fn qpc() -> Result<i64> {
    let mut stamp = 0;
    unsafe { QueryPerformanceCounter(&mut stamp)? };
    ensure!(stamp > 0, "The guest performance counter is unavailable");
    Ok(stamp)
}

struct CursorScope<'a> {
    mode: CursorRepeat,
    slot: Monitor,
    sink: &'a Fixture,
    fixture: &'a Fixture,
    run_nonce: &'a str,
    lease: &'a Lease,
}

fn repeat_cursor(
    scope: CursorScope<'_>,
    monitored: GuardScope,
    commands: &Commands,
    check: impl Fn(bool) -> Result<Monitor>,
    finish_fixture: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let CursorScope {
        mode,
        slot,
        sink,
        fixture,
        run_nonce,
        lease,
    } = scope;
    let expected = crate::topology::DIAGNOSTIC_LEASE;
    ensure!(
        (slot.left, slot.top, slot.right, slot.bottom)
            == (
                expected.x,
                expected.y,
                expected.x + expected.width as i32,
                expected.y + expected.height as i32
            ),
        "Cursor repetition requires the exact temporary wide lease"
    );
    let mut frequency = 0i64;
    unsafe { QueryPerformanceFrequency(&mut frequency)? };
    ensure!(
        frequency > 0,
        "The guest performance frequency is unavailable"
    );
    let common = json!({
        "run_nonce":run_nonce, "qpc_frequency":frequency, "cursor_mode":mode.label(),
        "trial_count":mode.count(), "front_integrity":MEDIUM, "probe_integrity":MEDIUM,
        "sink_pid":sink.pid, "sink_birth_100ns":sink.birth, "sink_window":sink.hwnd.0 as usize,
        "sink_thread":sink.thread,
        "fixture_pid":fixture.pid, "fixture_birth_100ns":fixture.birth,
        "fixture_window":fixture.hwnd.0 as usize, "fixture_thread":fixture.thread,
    });
    let record = |mut event: Value| {
        event
            .as_object_mut()
            .context("Invalid cursor evidence record")?
            .extend(common.as_object().unwrap().clone());
        emit(event)
    };
    let check_point = || -> Result<POINT> {
        check(true)?;
        physical_cursor()
    };
    let exact_origin = |point: POINT| -> Result<()> {
        ensure!(
            (point.x, point.y) == ORIGIN,
            "Cursor changed from the exact origin"
        );
        Ok(())
    };
    exact_origin(check_point()?)?;
    let timing = CursorTrial::timed();
    let actor = if mode.guarded() {
        Some(
            GuardActor::start_e3(
                monitored,
                sink.hwnd.0 as usize,
                ProcessIdentity {
                    pid: sink.pid,
                    created_at: sink.birth,
                },
                timing.clone(),
            )
            .map_err(|error| anyhow::anyhow!(error))?,
        )
    } else {
        None
    };
    let check_active = || -> Result<()> {
        if let Some(actor) = &actor {
            ensure!(
                actor.status() == GuardActorStatus::Active,
                "Cursor guard lost authority"
            );
            timing
                .verify_timed()
                .map_err(|error| anyhow::anyhow!("Cursor timing: {error:?}"))?;
        }
        Ok(())
    };
    // Leave time for protected process join and native topology readback within the
    // independently bounded recorder lifetime.
    let deadline = Instant::now() + Duration::from_secs(mode.budget_secs());
    check_active()?;
    record(json!({"event":"ready", "qpc":qpc()?}))?;
    let mut durations = Vec::with_capacity(if mode.guarded() {
        mode.count() as usize
    } else {
        0
    });
    for trial in 1..=mode.count() {
        commands.expect_by(&format!("arm {trial}"), deadline)?;
        let origin = check_point()?;
        exact_origin(origin)?;
        check_active()?;
        let armed_qpc = qpc()?;
        if actor.is_some() {
            timing
                .arm()
                .map_err(|error| anyhow::anyhow!("Cursor trial: {error:?}"))?;
        }
        record(
            json!({"event":"cursor-armed", "trial":trial, "qpc":armed_qpc,
            "x":origin.x,"y":origin.y}),
        )?;
        commands.expect_by(&format!("crossing {trial}"), deadline)?;
        let sample = if actor.is_some() {
            let callback_deadline = deadline.min(Instant::now() + Duration::from_millis(250));
            while !timing.has_observation() && Instant::now() < callback_deadline {
                check_active()?;
                thread::sleep(Duration::from_millis(1));
            }
            Some(
                timing
                    .finish_timed()
                    .map_err(|error| anyhow::anyhow!("Cursor trial: {error:?}"))?,
            )
        } else {
            None
        };
        let point = check_point()?;
        check_active()?;
        let observed_qpc = qpc()?;
        ensure!(
            mode.position_matches((point.x, point.y))
                && contains(slot, point.x, point.y) != mode.guarded(),
            "Cursor did not demonstrate the required bounded physical outcome at {trial} ({},{})",
            point.x,
            point.y,
        );
        if let Some(sample) = sample {
            ensure!(
                bounded_crossing((sample.target_x, sample.target_y)),
                "Native hook target was outside the owned seam crossing"
            );
            ensure!(
                armed_qpc < sample.qpc
                    && sample.qpc < sample.qpc_end
                    && sample.qpc_end < observed_qpc,
                "Native hook stamps are outside the owned attempt"
            );
            let nanos = u64::try_from(
                (sample.qpc_end - sample.qpc) as u128 * 1_000_000_000 / frequency as u128,
            )?;
            ensure!(
                nanos > 0,
                "The native hook sample has no measurable duration"
            );
            durations.push(nanos);
            record(json!({"event":"mouse_hook","trial":trial,"qpc":sample.qpc,
                "qpc_end":sample.qpc_end,"suppressed":true,"duration_ns":nanos,
                "target_x":sample.target_x,"target_y":sample.target_y}))?;
        }
        record(
            json!({"event":"cursor-crossing","trial":trial,"qpc":observed_qpc,
            "x":point.x,"y":point.y,"inside_hidden":!mode.guarded()}),
        )?;
        if !mode.guarded() {
            commands.expect_by(&format!("reset {trial}"), deadline)?;
            ensure!(
                check_point()? == point,
                "Physical cursor changed before owned baseline reset"
            );
            record(
                json!({"event":"cursor-reset-ready","trial":trial,"qpc":qpc()?,
                "x":point.x,"y":point.y,"guard_armed":false}),
            )?;
            commands.expect_by(&format!("returned {trial}"), deadline)?;
            let restored = check_point()?;
            exact_origin(restored)?;
            record(
                json!({"event":"cursor-reset-observed","trial":trial,"qpc":qpc()?,
                "x":restored.x,"y":restored.y,"guard_armed":false}),
            )?;
        }
    }
    commands.expect_by("done", deadline)?;
    exact_origin(check_point()?)?;
    check_active()?;
    lease.0.revoke();
    drop(actor);
    let p99 = if mode.guarded() {
        // Joining the native actor before this final check catches a callback
        // that arrived after the last attempt was closed.
        timing
            .verify_timed()
            .map_err(|error| anyhow::anyhow!("Cursor timing: {error:?}"))?;
        durations.sort_unstable();
        Some(durations[(durations.len() * 99).div_ceil(100) - 1])
    } else {
        None
    };
    record(json!({"event":"cursor-repeat-summary","qpc":qpc()?,
        "count":mode.count(),"hook_p99_ns":p99,"cursor_only":true}))?;
    finish_fixture()?;
    record(json!({"event":"done","qpc":qpc()?}))
}

pub(crate) fn run(case: Case, path: &Path, verify: impl Fn() -> Result<()>) -> Result<()> {
    use windows::core::w;
    let slot = Monitor {
        left: path.bounds.x,
        top: path.bounds.y,
        right: path
            .bounds
            .x
            .checked_add(i32::try_from(path.bounds.width)?)
            .context("bounds overflow")?,
        bottom: path
            .bounds
            .y
            .checked_add(i32::try_from(path.bounds.height)?)
            .context("bounds overflow")?,
    };
    if case.phase == Phase::PreShow {
        crate::windows_topology::require_nonprimary_monitor(path)?;
        return pre_show_fixture(slot, || {
            verify()?;
            ensure!(
                crate::windows_topology::Config::active()?
                    .snapshot()?
                    .paths
                    .len()
                    == 2,
                "E8 requires one original output and one leased nonprimary output"
            );
            crate::windows_topology::require_nonprimary_monitor(path)
        });
    }
    let repeated = match case.phase {
        Phase::IntrusionRepeat(trials) => Some(trials),
        _ => None,
    };
    let cooperative_yield = case.phase == Phase::IntrusionYield || repeated.is_some();
    let (mut launcher, ready) = if repeated.is_some() {
        Launcher::spawn_fixture(slot, "focus-repeat", "ready")?
    } else if cooperative_yield {
        Launcher::spawn_fixture(slot, "focus-control", "ready")?
    } else {
        Launcher::spawn(slot)?
    };
    let challenger = fixture_pid(&ready)?;
    let commands = Commands::start()?;
    emit(json!({
        "event":"slot-ready", "bounds":path.bounds, "fixture_pid":challenger,
        "fixture_birth_100ns":ready["fixture_birth_100ns"], "run_nonce":ready["run_nonce"],
    }))?;
    let bind = commands.next()?;
    let tokens: Vec<_> = bind.split_ascii_whitespace().collect();
    let ["bind", front] = tokens.as_slice() else {
        bail!("Expected bind SINK_PID");
    };
    let front = front.parse()?;
    ensure!(
        front != 0 && challenger != 0 && front != challenger,
        "Invalid fixture process IDs"
    );
    verify()?;
    let sink_class = w!("BackstageTestKeySink");
    let fixture_class = w!("BackstageE8Challenger");
    let sink = Fixture::open(front, sink_class, "keys.exe", case.front_integrity)?;
    let fixture = Fixture::open(challenger, fixture_class, "e8-fixture.exe", MEDIUM)?;
    ensure!(
        ready["fixture_birth_100ns"] == fixture.birth,
        "Challenger creation time mismatch"
    );
    let check = |require_sink| {
        verify()?;
        let sink_bounds = sink.check(sink_class)?;
        let fixture_bounds = fixture.check(fixture_class)?;
        ensure!(
            (sink_bounds.right <= slot.left
                || sink_bounds.left >= slot.right
                || sink_bounds.bottom <= slot.top
                || sink_bounds.top >= slot.bottom)
                && wholly_inside(fixture_bounds, slot),
            "Fixture placement changed"
        );
        if require_sink {
            ensure!(
                unsafe { GetForegroundWindow() } == sink.hwnd,
                "The owned key sink lost foreground"
            );
        }
        Ok(fixture_bounds)
    };
    let bounds = check(true)?;
    if cooperative_yield {
        emit(sink.observed("fixture-yield-initial-sink", &ready, case.front_integrity)?)?;
    }
    ensure!(
        !cursor_inside(slot)?,
        "Start with the pointer outside the leased slot"
    );
    if case.phase == Phase::CursorCalibration {
        for (command, event) in [
            ("calibration-arm", "calibration-armed"),
            ("calibration-forward", "calibration-forward"),
            ("calibration-return", "calibration-return"),
        ] {
            commands.expect(command)?;
            check(true)?;
            let point = physical_cursor()?;
            emit(json!({"event":event, "x":point.x, "y":point.y,
                "inside_hidden":contains(slot, point.x, point.y)}))?;
        }
        commands.expect("done")?;
        check(true)?;
        ensure!(
            !cursor_inside(slot)?,
            "Calibration ended on the leased slot"
        );
        launcher.finish(&ready)?;
        return emit(json!({"event":"done"}));
    }
    let lease = Lease(GuardLease::new());
    let timing = CursorTrial::default();
    let monitored = || GuardScope {
        private_session: lease.0.clone(),
        slots: vec![GuardSlot {
            bounds: slot,
            device_interface: path.monitor_path.encode_utf16().collect(),
            lease: lease.0.clone(),
            windows: vec![Window {
                hwnd: fixture.hwnd.0 as usize,
                pid: fixture.pid,
                birth: fixture.birth,
                title: String::new(),
                bounds,
                visible: true,
                minimized: false,
            }],
        }],
    };
    if let Phase::CursorRepeat(mode) = case.phase {
        return repeat_cursor(
            CursorScope {
                mode,
                slot,
                sink: &sink,
                fixture: &fixture,
                lease: &lease,
                run_nonce: ready["run_nonce"]
                    .as_str()
                    .context("Missing cursor run nonce")?,
            },
            monitored(),
            &commands,
            check,
            || launcher.finish(&ready),
        );
    }
    let commission = matches!(
        case.phase,
        Phase::CursorCommission | Phase::CursorSetupCommission | Phase::CursorWideCommission
    );
    let owned_setup = matches!(
        case.phase,
        Phase::CursorSetupCalibration | Phase::CursorSetupCommission | Phase::CursorWideCommission
    );
    let starting_point = if commission || owned_setup {
        commands.expect("arm-baseline")?;
        check(true)?;
        let start = physical_cursor()?;
        ensure!(
            !contains(slot, start.x, start.y),
            "Baseline started inside the slot"
        );
        emit(json!({"event":"baseline-armed", "x":start.x, "y":start.y}))?;
        commands.expect("crossing")?;
        check(true)?;
        let destination = physical_cursor()?;
        if case.wider_diagnostic() {
            emit(
                json!({"event":"baseline-attempt", "x":destination.x, "y":destination.y,
                "inside_hidden":contains(slot, destination.x, destination.y)}),
            )?;
            commands.expect("confirm-positive")?;
            check(true)?;
            ensure!(
                physical_cursor()? == destination,
                "The wider-edge baseline sample changed"
            );
        }
        ensure!(
            contains(slot, destination.x, destination.y),
            "The unguarded positive control did not cross"
        );
        emit(json!({"event":"baseline-crossing", "x":destination.x, "y":destination.y}))?;
        if owned_setup {
            commands.expect("authorize-setup-reset")?;
            check(true)?;
            ensure!(
                physical_cursor()? == destination,
                "The positive-control position changed before setup"
            );
            emit(
                json!({"event":"setup-reset-ready", "x":destination.x, "y":destination.y, "guardArmed":false}),
            )?;
        }
        commands.expect("returned")?;
        check(true)?;
        let restored = physical_cursor()?;
        ensure!(
            restored == start,
            "Return to the exact pointer origin before the guarded attempt"
        );
        if owned_setup {
            emit(
                json!({"event":"setup-reset-observed", "x":restored.x, "y":restored.y, "guardArmed":false}),
            )?;
        }
        Some(start)
    } else {
        None
    };
    if case.phase == Phase::CursorSetupCalibration {
        commands.expect("done")?;
        check(true)?;
        ensure!(
            Some(physical_cursor()?) == starting_point,
            "The exact setup origin changed"
        );
        launcher.finish(&ready)?;
        return emit(json!({"event":"done"}));
    }
    let mut actor = if matches!(case.phase, Phase::Baseline | Phase::FocusBaseline) {
        None
    } else {
        let started = GuardActor::start_e3(
            monitored(),
            sink.hwnd.0 as usize,
            ProcessIdentity {
                pid: sink.pid,
                created_at: sink.birth,
            },
            timing.clone(),
        );
        if case.phase == Phase::Elevation {
            let decline = started
                .err()
                .context("The actor admitted the elevated foreground")?;
            ensure!(
                matches!(
                    decline,
                    backstage_guard::PauseReason::ElevatedForeground
                        | backstage_guard::PauseReason::ForegroundUnavailable
                ),
                "Actor stopped for a reason unrelated to elevated foreground: {decline}"
            );
            check(true)?;
            let event = if decline == backstage_guard::PauseReason::ElevatedForeground {
                "elevated-paused"
            } else {
                "elevated-unobservable"
            };
            emit(sink.observed("elevated-foreground-observed", &ready, HIGH)?)?;
            emit(json!({"event":event, "front_integrity":HIGH,
                "reason":format!("{decline:?}")}))?;
            launcher.finish(&ready)?;
            return emit(json!({"event":"done"}));
        }
        Some(started.map_err(|error| anyhow::anyhow!(error))?)
    };
    emit(
        json!({"event":"ready", "front_integrity":case.front_integrity, "probe_integrity":MEDIUM}),
    )?;

    if matches!(
        case.phase,
        Phase::Intrusion | Phase::IntrusionYield | Phase::IntrusionRepeat(_) | Phase::FocusBaseline
    ) {
        let focus_trials = repeated.unwrap_or(1);
        for trial in 1..=focus_trials {
            commands.expect("focus")?;
            check(true)?;
            ensure!(
                actor
                    .as_ref()
                    .is_none_or(|actor| actor.status() == GuardActorStatus::Active),
                "Guard stopped before the owned focus request"
            );
            let begin = if repeated.is_some() {
                let mut row = sink.observed("focus-cycle-started", &ready, MEDIUM)?;
                row["attempt_id"] = json!(trial);
                emit(row.clone())?;
                Some(row)
            } else {
                None
            };
            launcher.send(&format!("attempt {trial}"))?;
            let attempt = if cooperative_yield {
                launcher.receive_within(Duration::from_millis(500))?
            } else {
                launcher.receive()?
            };
            ensure!(
                attempt["event"] == "activation_attempt"
                    && attempt["attempt_id"] == trial
                    && attempt["native_dispatch"] == true
                    && attempt["run_nonce"] == ready["run_nonce"]
                    && attempt["fixture_pid"] == fixture.pid
                    && attempt["fixture_birth_100ns"] == fixture.birth,
                "Expected the correlated native activation request"
            );
            ensure!(
                attempt["fixture_foreground"] == true
                    && unsafe { GetForegroundWindow() } == fixture.hwnd,
                "The owned foreground request did not acquire foreground"
            );
            if cooperative_yield {
                ensure!(
                    attempt["mode"] == ready["mode"]
                        && attempt["fixture_window"] == ready["fixture_window"]
                        && attempt["native_result"] == true,
                    "Attempt came from a different fixture window"
                );
                emit(attempt.clone())?;
            }
            if let Some(actor) = &actor {
                let started = Instant::now();
                let identity = loop {
                    match actor.status() {
                        GuardActorStatus::Interruption(identity) => break identity,
                        GuardActorStatus::Active
                            if started.elapsed() <= Duration::from_millis(500) =>
                        {
                            thread::sleep(Duration::from_millis(10))
                        }
                        status => {
                            bail!("No terminal exact-process foreground interruption: {status:?}")
                        }
                    }
                };
                ensure!(
                    identity.hwnd == fixture.hwnd.0 as usize
                        && identity.process.pid == fixture.pid
                        && identity.process.created_at == fixture.birth
                        && identity.thread == fixture.thread,
                    "Actor reported a different window identity"
                );
                if cooperative_yield {
                    let mut observed =
                        fixture.observed("guard-interruption-observed", &ready, MEDIUM)?;
                    if repeated.is_some() {
                        observed["attempt_id"] = json!(trial);
                    }
                    ensure!(
                        attempt["qpc_frequency"] == observed["qpc_frequency"]
                            && within_yield_bound(&attempt, &observed),
                        "Native activation did not yield an exact guard interruption within 500 ms"
                    );
                    emit(observed)?;
                } else {
                    emit(json!({"event":"intrusion-observed"}))?;
                }
            } else {
                emit(json!({"event":"focus-control"}))?;
            }
            if cooperative_yield {
                // The observer must see the interruption before the operator requests self-yield.
                let nonce = ready["run_nonce"]
                    .as_str()
                    .context("Missing challenger nonce")?;
                commands.expect(&format!("yield {nonce}"))?;
                check(false)?;
                ensure!(
                    unsafe { GetForegroundWindow() } == fixture.hwnd,
                    "Exact challenger lost foreground before yield"
                );
                if repeated.is_some() {
                    let mut dispatch =
                        fixture.observed("focus-cycle-recovery-dispatch", &ready, MEDIUM)?;
                    dispatch["attempt_id"] = json!(trial);
                    emit(dispatch)?;
                }
                launcher.send(&format!("yield {trial}"))?;
                let receipt = launcher.receive_within(Duration::from_millis(500))?;
                sink.check(sink_class)?;
                if repeated.is_some() {
                    fixture.check_visibility(fixture_class, false)?;
                }
                let mut settled =
                    sink.observed("sink-after-fixture-yield", &ready, case.front_integrity)?;
                ensure!(
                    receipt["event"] == "fixture-self-yield"
                        && receipt["mode"] == ready["mode"]
                        && receipt["run_nonce"] == ready["run_nonce"]
                        && receipt["fixture_pid"] == fixture.pid
                        && receipt["fixture_birth_100ns"] == fixture.birth
                        && receipt["fixture_window"] == ready["fixture_window"]
                        && receipt["attempt_id"] == trial
                        && receipt["qpc_frequency"] == settled["qpc_frequency"]
                        && within_yield_bound(&receipt, &settled),
                    "Invalid fixture yield receipt or sink missed the 500 ms budget"
                );
                if let Some(begin) = begin {
                    let elapsed = settled["qpc"].as_i64().context("Missing settled QPC")?
                        - begin["qpc"].as_i64().context("Missing initial QPC")?;
                    let frequency = settled["qpc_frequency"]
                        .as_i64()
                        .context("Missing QPC frequency")?;
                    ensure!(
                        elapsed > 0 && elapsed <= frequency / 2,
                        "Complete focus cycle exceeded 500 ms"
                    );
                    settled["attempt_id"] = json!(trial);
                }
                emit(receipt)?;
                emit(settled)?;
                if trial < focus_trials {
                    commands.expect(&format!("rearm {nonce} {trial}"))?;
                    verify()?;
                    sink.check(sink_class)?;
                    ensure!(
                        unsafe { GetForegroundWindow() } == sink.hwnd,
                        "Exact original sink is not foreground before rearming"
                    );
                    drop(actor.take());
                    launcher.send(&format!("rearm {trial}"))?;
                    let rearmed = launcher.receive_within(Duration::from_millis(500))?;
                    check(true)?;
                    ensure!(
                        rearmed["event"] == "fixture-rearmed"
                            && rearmed["attempt_id"] == trial
                            && rearmed["run_nonce"] == ready["run_nonce"]
                            && rearmed["fixture_pid"] == fixture.pid
                            && rearmed["fixture_birth_100ns"] == fixture.birth
                            && rearmed["fixture_window"] == ready["fixture_window"],
                        "The same challenger did not rearm"
                    );
                    let next = GuardActor::start_e3(
                        monitored(),
                        sink.hwnd.0 as usize,
                        ProcessIdentity {
                            pid: sink.pid,
                            created_at: sink.birth,
                        },
                        timing.clone(),
                    )
                    .map_err(|error| anyhow::anyhow!(error))?;
                    ensure!(
                        next.status() == GuardActorStatus::Active,
                        "The fresh guard did not arm"
                    );
                    actor = Some(next);
                    let mut armed = sink.observed("focus-cycle-rearmed", &ready, MEDIUM)?;
                    armed["attempt_id"] = json!(trial);
                    emit(rearmed)?;
                    emit(armed)?;
                    continue;
                }
                commands.expect("done")?;
                verify()?;
                sink.check(sink_class)?;
                emit(sink.observed("fixture-yield-final-sink", &ready, case.front_integrity)?)?;
            } else {
                commands.expect("done")?;
                check(true)?;
            }
        }
    } else {
        let count = if case.phase == Phase::Baseline || commission {
            1
        } else {
            LIMIT
        };
        let mut durations = Vec::with_capacity(count as usize);
        for trial in 1..=count {
            commands.expect("arm")?;
            check(true)?;
            ensure!(
                !cursor_inside(slot)?,
                "Pointer was not outside the slot when armed"
            );
            if let Some(start) = starting_point {
                ensure!(
                    physical_cursor()? == start,
                    "The guarded attempt started from a different point"
                );
            }
            if let Some(actor) = &actor {
                ensure!(
                    actor.status() == GuardActorStatus::Active,
                    "Guard is no longer active"
                );
                timing
                    .arm()
                    .map_err(|error| anyhow::anyhow!("Cursor trial: {error:?}"))?;
            }
            emit(json!({"event":"armed", "trial":trial}))?;
            commands.expect("crossing")?;
            let inside = cursor_inside(slot)?;
            let duration = if actor.is_some() {
                Some(
                    timing
                        .finish()
                        .map_err(|error| anyhow::anyhow!("Cursor trial: {error:?}"))?,
                )
            } else {
                None
            };
            check(true)?;
            ensure!(
                inside == actor.is_none(),
                "The cursor did not demonstrate the expected outcome"
            );
            if let Some(actor) = &actor {
                ensure!(
                    actor.status() == GuardActorStatus::Active,
                    "Guard is no longer active"
                );
            }
            if let Some(duration) = duration {
                emit(json!({"event":"mouse_hook", "trial":trial, "duration_ns":duration}))?;
                durations.push(duration);
            }
            emit(json!({"event":"crossing", "trial":trial, "inside_hidden":inside}))?;
        }
        let mut complete = commands.next()?;
        if commission {
            for _ in 0..16 {
                if complete != "verify" {
                    break;
                }
                check(true)?;
                ensure!(
                    Some(physical_cursor()?) == starting_point,
                    "Pointer origin changed"
                );
                ensure!(
                    actor
                        .as_ref()
                        .is_some_and(|actor| actor.status() == GuardActorStatus::Active),
                    "Guard stopped while the independent event recorder was observing"
                );
                emit(json!({"event":"verified"}))?;
                complete = commands.next()?;
            }
        }
        ensure!(complete == "done", "Expected done");
        check(true)?;
        ensure!(
            !cursor_inside(slot)?,
            "Move the pointer outside the slot before ending the trial"
        );
        if let Some(start) = starting_point {
            ensure!(
                physical_cursor()? == start,
                "The pointer did not finish at its original position"
            );
            emit(json!({"event":"cursor-commissioned", "count":1, "duration_ns":durations[0]}))?;
        } else if !durations.is_empty() {
            durations.sort_unstable();
            let p99 = durations[(durations.len() * 99).div_ceil(100) - 1];
            ensure!(p99 < 1_000_000, "Cursor hook p99 reached one millisecond");
            emit(json!({"event":"cursor-measured", "count": count, "p99_ns": p99}))?;
        }
    }
    lease.0.revoke();
    drop(actor);
    launcher.finish(&ready)?;
    ensure!(
        unsafe { WaitForSingleObject(fixture.process.0, 0) }
            == windows::Win32::Foundation::WAIT_OBJECT_0,
        "Owned fixture remained live after launcher completion"
    );
    emit(json!({"event":"done"}))
}
