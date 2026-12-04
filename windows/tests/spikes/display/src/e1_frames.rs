use crate::e1_cue_reply::{FRAME_WAIT, Reply, wait_for_reply};
use crate::topology::Path as DisplayPath;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::mem::size_of_val;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Storage::FileSystem::{FILE_APPEND_DATA, SYNCHRONIZE};
use windows::Win32::System::Com::CoCreateGuid;
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::{PCWSTR, w};

const POLL: Duration = Duration::from_millis(100);

pub(crate) struct Capture<'a> {
    pub script: &'a Path,
    pub directory: &'a Path,
    pub mailbox: &'a Path,
    pub triggers: [u32; 2],
    pub q35: bool,
    #[cfg(feature = "e1-doctor")]
    pub doctor: Option<crate::e1_doctor::Binaries<'a>>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Frame {
    phase: usize,
    trigger: u32,
    target: String,
    frame_number: u64,
    filename: String,
    sha256: String,
}

fn capture_parameter(name: PCWSTR) -> Result<u32> {
    let mut value = 0u32;
    let mut bytes = size_of_val(&value) as u32;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers\\IddCxFrameCapture"),
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut bytes),
        )
        .ok()
    }
    .context("Read protected IddCx capture settings")?;
    ensure!(bytes == 4, "Unexpected IddCx capture setting size");
    Ok(value)
}

fn registry_trigger() -> Result<u32> {
    capture_parameter(w!("TriggerUniqueness"))
}

impl Capture<'_> {
    pub(crate) fn run(
        &self,
        home: &Path,
        path: &DisplayPath,
        driver: &backstage_display::DriverIdentity,
        slot: u8,
        verify: impl Fn() -> Result<()>,
    ) -> Result<Vec<Frame>> {
        ensure!(
            self.script.is_absolute() && self.directory.is_absolute() && self.mailbox.is_absolute(),
            "Capture inputs must have absolute paths"
        );
        ensure!(
            self.triggers[0] != self.triggers[1]
                && self
                    .triggers
                    .iter()
                    .all(|value| (1..=i32::MAX as u32).contains(value)),
            "Expected two distinct positive protected trigger pins"
        );
        ensure!(
            registry_trigger()? == 0 && fs::read_dir(self.directory)?.next().is_none(),
            "Expected a disarmed trigger and empty private capture directory"
        );
        ensure!(
            capture_parameter(w!("CaptureCount"))? == 1
                && capture_parameter(w!("ScaleFactor"))? == 100,
            "Expected one unscaled IddCx frame per trigger"
        );
        #[cfg(feature = "e1-doctor")]
        let mut doctor = self
            .doctor
            .as_ref()
            .map(|binaries| crate::e1_doctor::Observer::start(binaries, home, driver, slot))
            .transpose()?;
        #[cfg(feature = "e1-doctor")]
        let with_doctor = doctor.is_some();
        #[cfg(not(feature = "e1-doctor"))]
        let with_doctor = {
            let _ = (driver, slot);
            false
        };
        let result = (|| {
            #[cfg(feature = "e1-doctor")]
            if let Some(observer) = doctor.as_mut() {
                observer.ready(&verify)?;
            }
            let cue = format!("{:032x}", unsafe { CoCreateGuid()? }.to_u128());
            let config = home.join("frame-cue.json");
            // Windows PowerShell 5.1 uses the ANSI code page for unmarked input.
            let mut worker_config = Vec::from([0xef, 0xbb, 0xbf]);
            serde_json::to_writer(
                &mut worker_config,
                &json!({
                    "x":path.bounds.x, "y":path.bounds.y,
                    "width":path.bounds.width, "height":path.bounds.height,
                    "cue":cue, "captureDirectory":self.directory, "doctor":with_doctor,
                    "platform": if cfg!(target_arch = "x86_64") {"x64"} else {"ARM64"},
                }),
            )?;
            fs::write(&config, worker_config)?;
            let mut worker = CueWorker::start(self.script, &config)?;
            let ready = Reply::Ready { q35: self.q35 };
            crate::run::emit(
                "e1-cue-started",
                json!({
                    "pid": worker.child.id(), "readyBudgetMs": ready.budget().as_millis(),
                }),
            )?;
            worker.read(ready, &verify)?;
            crate::run::emit("e1-cue-ready", json!({"pid":worker.child.id()}))?;
            let mut frames: Vec<Frame> = Vec::with_capacity(2);
            let mut previous_trigger = 0;
            for (phase, trigger) in self.triggers.into_iter().enumerate() {
                verify()?;
                worker
                    .send(&format!("paint {phase}"))
                    .with_context(|| format!("Request E1 cue worker phase {phase} paint"))?;
                worker.read(Reply::Painted(phase), &verify)?;
                ensure!(
                    registry_trigger()? == previous_trigger,
                    "The IddCx trigger changed before its request"
                );
                verify()?;
                crate::run::emit(
                    "e1-frame-trigger",
                    json!({"phase":phase, "trigger":trigger}),
                )?;
                let mut mailbox = OpenOptions::new()
                    .append(true)
                    .access_mode((FILE_APPEND_DATA | SYNCHRONIZE).0)
                    .open(self.mailbox)?;
                mailbox.write_all(format!("{trigger}\n").as_bytes())?;
                let deadline = Instant::now() + FRAME_WAIT;
                loop {
                    verify()?;
                    let observed = registry_trigger()?;
                    if observed == trigger {
                        break;
                    }
                    ensure!(
                        observed == previous_trigger && Instant::now() < deadline,
                        "The protected parent did not acknowledge the pinned IddCx frame trigger"
                    );
                    thread::sleep(POLL);
                }
                worker
                    .send(&format!("match {phase} {trigger}"))
                    .with_context(|| format!("Request E1 cue worker phase {phase} frame match"))?;
                let frame: Frame =
                    serde_json::from_str(&worker.read(Reply::Matched(phase), &verify)?)
                        .context("Decode the cue worker's IddCx frame evidence")?;
                ensure!(
                    frame.phase == phase
                        && frame.trigger == trigger
                        && frame.sha256.len() == 64
                        && frame.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()),
                    "The frame evidence did not match the requested phase and trigger"
                );
                if let Some(previous) = frames.last() {
                    ensure!(
                        frame.target == previous.target
                            && frame.frame_number > previous.frame_number
                            && frame.sha256 != previous.sha256,
                        "Expected a newer distinct frame from the same IddCx swap chain"
                    );
                }
                ensure!(
                    registry_trigger()? == trigger,
                    "The IddCx trigger changed during frame matching"
                );
                #[cfg(feature = "e1-doctor")]
                if let Some(observer) = doctor.as_mut() {
                    worker.read(Reply::Holding(phase), &verify)?;
                    let verify_phase = || {
                        verify()?;
                        ensure!(
                            registry_trigger()? == trigger,
                            "The IddCx trigger changed during doctor"
                        );
                        Ok(())
                    };
                    let mut evidence = observer.observe(phase, trigger, &frame, &verify_phase)?;
                    let mut release = config.as_os_str().to_owned();
                    release.push(format!(".release-{phase}"));
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(release)?;
                    let held = worker.read(Reply::Held(phase), &verify)?;
                    let ticks: u32 = held
                        .strip_prefix("held ")
                        .context("Missing cue repaint count")?
                        .parse()?;
                    ensure!(ticks >= 2, "The matched cue did not repaint during doctor");
                    verify_phase()?;
                    evidence["paintedTicks"] = json!(ticks);
                    evidence["matchedCue"] = json!(frame);
                    crate::run::emit("e1-frame-doctor", evidence)?;
                }
                frames.push(frame);
                previous_trigger = trigger;
            }
            worker.close(&verify)?;
            verify()?;
            Ok(frames)
        })();
        #[cfg(feature = "e1-doctor")]
        if let Some(observer) = doctor {
            match (result, observer.close()) {
                (result, Ok(())) => return result,
                (Ok(_), Err(cleanup)) => return Err(cleanup),
                (Err(error), Err(cleanup)) => {
                    return Err(error.context(format!("Doctor cleanup failed: {cleanup:#}")));
                }
            }
        }
        result
    }
}

struct CueWorker {
    child: Child,
    input: ChildStdin,
    output: Receiver<std::io::Result<String>>,
}

impl CueWorker {
    fn start(script: &Path, config: &Path) -> Result<Self> {
        let mut system = [0u16; 260];
        let count = unsafe { GetSystemDirectoryW(Some(&mut system)) } as usize;
        ensure!(
            count > 0 && count < system.len(),
            "Could not resolve native Windows PowerShell"
        );
        let program = std::path::PathBuf::from(String::from_utf16(&system[..count])?)
            .join("WindowsPowerShell/v1.0/powershell.exe");
        let mut child = Command::new(program)
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-ExecutionPolicy",
                "RemoteSigned",
                "-File",
            ])
            .arg(script)
            .args(["-Phase", "Cue", "-ConfigPath"])
            .arg(config)
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Keep startup progress and PowerShell errors in the probe's stderr log.
            .stderr(Stdio::inherit())
            .spawn()
            .context("Start the unelevated E1 pattern worker")?;
        let input = child.stdin.take().expect("piped cue input");
        let output = child.stdout.take().expect("piped cue output");
        let (sender, receiver) = mpsc::sync_channel(1);
        thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            output: receiver,
        })
    }

    fn send(&mut self, command: &str) -> Result<()> {
        writeln!(self.input, "{command}").context("Send cue worker command")
    }

    fn read(&mut self, reply: Reply, verify: impl Fn() -> Result<()>) -> Result<String> {
        wait_for_reply(
            reply,
            &self.output,
            || Ok(self.child.try_wait()?.map(|status| status.to_string())),
            verify,
        )
    }

    fn close(&mut self, verify: impl Fn() -> Result<()>) -> Result<()> {
        self.send("close")?;
        let deadline = Instant::now() + FRAME_WAIT;
        loop {
            verify()?;
            if let Some(status) = self.child.try_wait()? {
                ensure!(status.success(), "The cue worker exited with {status}");
                return Ok(());
            }
            ensure!(Instant::now() < deadline, "The cue worker did not close");
            thread::sleep(POLL);
        }
    }
}

impl Drop for CueWorker {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
