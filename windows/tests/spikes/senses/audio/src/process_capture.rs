use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::windows::io::AsRawHandle,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::json;
use windows::Win32::{
    Foundation::{FILETIME, HANDLE},
    System::Threading::GetProcessTimes,
};

use crate::{ChildLines, OwnedChild, Result, emit};

#[derive(Clone, Copy)]
pub struct Target {
    pid: u32,
    birth: u64,
}

impl Target {
    pub fn fixture(child: &Child) -> Result<Self> {
        let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe {
            GetProcessTimes(
                HANDLE(child.as_raw_handle()),
                &mut created,
                &mut exit,
                &mut kernel,
                &mut user,
            )?
        };
        let birth = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        if birth == 0 {
            return Err("missing owned fixture process creation time".into());
        }
        Ok(Self {
            pid: child.id(),
            birth,
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Record {
    ProcessReady {
        pid: u32,
        birth: u64,
        sample_rate: u32,
        started_qpc: i64,
    },
    Packet {
        frames: u32,
        flags: u32,
        sample_rate: u32,
        discontinuity: bool,
    },
    ProcessCapture {
        pid: u32,
        sample_frames: u64,
        windows: u64,
        tone_windows: u64,
        discontinuities: u64,
        peak_tone: f64,
        observed_until_qpc: i64,
    },
    Done,
}

pub struct Capture {
    child: OwnedChild,
    lines: ChildLines,
    raw: File,
    deadline: Instant,
    started: i64,
    name: String,
    target: Target,
    bytes: usize,
    drained: bool,
}

impl Capture {
    pub fn start(exe: &Path, dir: &Path, phase: &str, route: &str, target: Target) -> Result<Self> {
        let name = format!("{phase}-process.jsonl");
        let raw = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(&name))?;
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut child = OwnedChild(
            Command::new(exe)
                .args([
                    "--e11-process-loopback",
                    route,
                    &target.pid.to_string(),
                    &target.birth.to_string(),
                ])
                .stdout(Stdio::piped())
                .spawn()?,
        );
        let lines = ChildLines::new(
            child
                .0
                .stdout
                .take()
                .ok_or("missing process loopback stdout")?,
        );
        let mut capture = Self {
            child,
            lines,
            raw,
            deadline,
            started: 0,
            name,
            target,
            bytes: 0,
            drained: false,
        };
        match capture.read()? {
            Some(Record::ProcessReady {
                pid,
                birth,
                sample_rate: 48000,
                started_qpc,
            }) if pid == target.pid && birth == target.birth && started_qpc > 0 => {
                capture.started = started_qpc;
                Ok(capture)
            }
            _ => Err("process loopback did not confirm exact fixture readiness".into()),
        }
    }

    fn read(&mut self) -> Result<Option<Record>> {
        let Some(line) = self.lines.read_until(self.deadline)? else {
            return Ok(None);
        };
        self.bytes += line.len() + 1;
        if self.bytes > 1024 * 1024 {
            return Err("process loopback exceeded its evidence size bound".into());
        }
        writeln!(self.raw, "{line}")?;
        self.raw.flush()?;
        Ok(Some(serde_json::from_str(&line)?))
    }

    pub fn finish(mut self, dispatch: i64, completed: i64) -> Result<()> {
        self.drain(Some((dispatch, completed)))
    }

    fn drain(&mut self, stimulus: Option<(i64, i64)>) -> Result<()> {
        self.drained = true;
        let mut frames_observed = 0;
        let mut native_discontinuities = 0;
        let mut timestamp_errors = 0usize;
        let mut summary = None;
        let mut done = false;
        while let Some(record) = self.read()? {
            match record {
                Record::Packet {
                    frames,
                    flags,
                    sample_rate: 48000,
                    discontinuity,
                } if summary.is_none()
                    && !done
                    && frames > 0
                    && flags & !7 == 0
                    && discontinuity == (flags & 1 != 0) =>
                {
                    frames_observed += u64::from(frames);
                    native_discontinuities += u64::from(discontinuity);
                    timestamp_errors += usize::from(flags & 4 != 0);
                }
                Record::ProcessCapture {
                    pid,
                    sample_frames,
                    windows,
                    tone_windows,
                    discontinuities,
                    peak_tone,
                    observed_until_qpc,
                } if summary.is_none()
                    && !done
                    && pid == self.target.pid
                    && sample_frames == frames_observed
                    && discontinuities == native_discontinuities
                    && tone_windows <= windows
                    && windows <= sample_frames / 960
                    && peak_tone.is_finite()
                    && peak_tone >= 0.0 =>
                {
                    summary = Some(json!({"sample_frames":sample_frames,"windows":windows,
                        "tone_windows":tone_windows,"peak_tone":peak_tone,"discontinuities":discontinuities,
                        "timestamp_errors":timestamp_errors,"observed_until_qpc":observed_until_qpc}));
                }
                Record::Done if summary.is_some() && !done => done = true,
                _ => return Err("invalid process loopback evidence".into()),
            }
        }
        let exit = loop {
            if let Some(exit) = self.child.0.try_wait()? {
                break exit;
            }
            if Instant::now() >= self.deadline {
                return Err("process loopback exceeded its join deadline".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        self.raw.sync_all()?;
        let summary = summary.ok_or("missing process loopback summary")?;
        let until = summary["observed_until_qpc"]
            .as_i64()
            .ok_or("missing process loopback end")?;
        if !done || !exit.success() || self.started <= 0 || until <= self.started {
            return Err("process loopback did not join with a valid observation interval".into());
        }
        if stimulus
            .is_some_and(|(start, end)| !(self.started < start && start < end && end < until))
        {
            return Err("process loopback did not join around the fixture stimulus".into());
        }
        emit(
            json!({"event":"experimental_process_loopback","recording":self.name,
            "fixture_pid":self.target.pid,"started_qpc":self.started,
            "command_qpc":stimulus.map(|(start, _)| start),
            "completed_qpc":stimulus.map(|(_, end)| end),"summary":summary}),
        )
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // Preserve the independent raw stream when an endpoint or fixture
        // gate rejects the phase before the caller reaches finish.
        if !self.drained
            && self.started > 0
            && let Err(error) = self.drain(None)
        {
            eprintln!("E11 process loopback evidence: {error}");
        }
    }
}
