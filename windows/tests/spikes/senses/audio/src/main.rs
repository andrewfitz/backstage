mod coverage;
mod guest;
#[path = "../../src/guest_adapter.rs"]
mod guest_adapter;
#[path = "../../src/mac_address.rs"]
mod mac_address;
mod sessions;
mod windows_test;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::core::Interface;

use coverage::Coverage;
use sessions::{Apartment, Session, Sessions, qpc};
use windows_test::{fixture_window, play, require_test_desktop, verify_worker_parent};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const ATTENUATION: f32 = 0.00001;

struct OwnedChild(Child);

impl OwnedChild {
    fn stop(&mut self) -> Result<()> {
        if self.0.try_wait()?.is_none() {
            self.0.kill()?;
        }
        self.0.wait()?;
        Ok(())
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum RecorderEvent {
    Ready {
        endpoints: usize,
        tone_hz: u32,
    },
    Packet {
        position: u64,
        qpc_100ns: u64,
        frames: u32,
        sample_rate: u32,
        timestamp_valid: bool,
        discontinuity: bool,
    },
    Endpoint {
        index: usize,
        sample_frames: u64,
        windows: u64,
        tone_windows: u64,
        discontinuities: u64,
        peak_tone: f64,
    },
    Done,
}

struct ChildLines(Receiver<std::io::Result<String>>);

impl ChildLines {
    fn new(stdout: ChildStdout) -> Self {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self(receiver)
    }

    fn read(&self) -> Result<Option<String>> {
        match self.0.recv_timeout(Duration::from_secs(8)) {
            Ok(line) => Ok(Some(line?)),
            Err(mpsc::RecvTimeoutError::Disconnected) => Ok(None),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err("child did not report within the observation window".into())
            }
        }
    }
}

struct Recording {
    child: OwnedChild,
    events: ChildLines,
    inventory: usize,
    raw: fs::File,
}

impl Recording {
    fn start(exe: &Path, output: &Path, endpoint: &str) -> Result<Self> {
        let raw = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)?;
        let mut child = OwnedChild(
            Command::new(exe)
                .args(["4", "440", endpoint])
                .stdout(Stdio::piped())
                .spawn()?,
        );
        let events = ChildLines::new(child.0.stdout.take().ok_or("missing recorder stdout")?);
        let mut recording = Self {
            child,
            events,
            inventory: 1,
            raw,
        };
        match recording.next()? {
            Some(RecorderEvent::Ready {
                endpoints: 1,
                tone_hz: 440,
            }) => Ok(recording),
            _ => Err("recorder did not confirm baseline endpoint coverage".into()),
        }
    }

    fn next(&mut self) -> Result<Option<RecorderEvent>> {
        let Some(line) = self.events.read()? else {
            return Ok(None);
        };
        writeln!(self.raw, "{line}")?;
        self.raw.flush()?;
        Ok(Some(serde_json::from_str(&line)?))
    }

    fn finish(mut self, command_qpc: i64, completed_qpc: i64, frequency: i64) -> Result<Vec<u64>> {
        let mut coverage = Coverage::default();
        let mut detections = vec![None; self.inventory];
        loop {
            match self.next()? {
                Some(RecorderEvent::Packet {
                    position,
                    qpc_100ns,
                    frames,
                    sample_rate,
                    timestamp_valid: true,
                    discontinuity,
                }) if detections[0].is_none() => {
                    coverage
                        .packet(position, qpc_100ns, frames, sample_rate, discontinuity)
                        .ok_or("invalid timestamped loopback packet")?;
                }
                Some(RecorderEvent::Endpoint {
                    index,
                    sample_frames,
                    windows,
                    tone_windows,
                    discontinuities,
                    peak_tone,
                }) if index < self.inventory
                    && discontinuities == coverage.discontinuities
                    && windows > 0
                    && sample_frames == coverage.frames
                    && tone_windows <= windows
                    && windows <= sample_frames
                    && peak_tone.is_finite()
                    && peak_tone >= 0.0
                    && detections[index].is_none() =>
                {
                    detections[index] = Some(tone_windows);
                }
                Some(RecorderEvent::Done) => break,
                _ => return Err("missing, empty, or discontinuous recorder evidence".into()),
            }
        }
        if self.next()?.is_some() || !self.child.0.wait()?.success() {
            return Err("recorder completed with extra data or a failure".into());
        }
        // The fixture's synchronous command plays a 200 ms WAV. A nominal
        // success that returned before that duration does not prove stimulus.
        if (i128::from(completed_qpc) - i128::from(command_qpc)) * 5 < i128::from(frequency)
            || !coverage.covers(command_qpc, completed_qpc, frequency)
        {
            return Err(
                "loopback packets do not cover the complete measured fixture stimulus".into(),
            );
        }
        detections
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| "recorder did not report every active endpoint".into())
    }
}

#[derive(Deserialize, Serialize)]
struct Journal {
    pid: u32,
    endpoint: String,
    instance: String,
    original_mute: bool,
    written_mute: bool,
}

impl Journal {
    fn write(path: &Path, session: &Session, pid: u32, original_mute: bool) -> Result<()> {
        let entry = Self {
            pid,
            endpoint: session.endpoint.clone(),
            instance: session.instance.clone(),
            original_mute,
            written_mute: true,
        };
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        serde_json::to_writer(&mut file, &entry)?;
        file.sync_all()?;
        Ok(())
    }

    fn read(path: &Path) -> Result<Self> {
        let entry: Self = serde_json::from_reader(fs::File::open(path)?)?;
        if entry.original_mute || !entry.written_mute {
            return Err("invalid E11 mute journal".into());
        }
        Ok(entry)
    }

    fn session(&self, sessions: &Sessions) -> Result<Session> {
        let session = sessions.await_owned(self.pid)?;
        if session.endpoint != self.endpoint || session.instance != self.instance {
            return Err("audio session changed since journal was written".into());
        }
        Ok(session)
    }
}

fn emit(value: Value) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, &value)?;
    writeln!(stdout)?;
    stdout.flush()?;
    Ok(())
}

fn mute_worker(path: &Path) -> Result<()> {
    let entry = Journal::read(path)?;
    let fixture_path = path.with_file_name("BackstageWin32Fixture.exe");
    verify_worker_parent(entry.pid, &fixture_path)?;
    let _ = fixture_window(entry.pid)?;
    let _apartment = Apartment::new()?;
    let sessions = Sessions::new()?;
    let session = entry.session(&sessions)?;
    if session.muted()? != entry.original_mute {
        return Err("session changed before worker could apply experiment mute".into());
    }
    session.set_mute(entry.written_mute)?;
    let mute_qpc = qpc()?;
    if session.muted()? != entry.written_mute {
        return Err("session mute did not read back".into());
    }
    emit(json!({"event": "worker_muted", "mute_qpc": mute_qpc}))?;
    std::thread::sleep(Duration::from_secs(30));
    Err("controller did not terminate the mute worker".into())
}

fn lose_worker(path: &Path, session: &Session, pid: u32) -> Result<Value> {
    Journal::write(path, session, pid, session.muted()?)?;
    let mut child = OwnedChild(
        Command::new(std::env::current_exe()?)
            .arg("--mute-worker")
            .arg(path)
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let stdout = child.0.stdout.take().ok_or("missing mute worker stdout")?;
    let line = ChildLines::new(stdout)
        .read()?
        .ok_or("mute worker exited without a result")?;
    let event: Value = serde_json::from_str(&line)?;
    if event["event"] != "worker_muted" {
        return Err("mute worker did not confirm its write".into());
    }
    child.0.kill()?;
    if child.0.wait()?.success() {
        return Err("mute worker did not exit by termination".into());
    }
    Ok(event)
}

fn measure(
    sessions: &Sessions,
    session: &Session,
    pid: u32,
    recorder: &Path,
    output: &Path,
) -> Result<Vec<u64>> {
    sessions.assert_same_session(session)?;
    sessions.require_sole_endpoint(&session.endpoint)?;
    let recording = Recording::start(recorder, output, &session.endpoint)?;
    let mute = session.muted()?;
    let volume = session.volume()?;
    let meter: Option<IAudioMeterInformation> = session.control.cast().ok();
    let mut peak = None::<f32>;
    sessions.require_sole_endpoint(&session.endpoint)?;
    let tone = play(pid)?;
    let command_qpc = tone.start_qpc;
    for _ in 0..30 {
        if let Some(meter) = &meter {
            let reading = unsafe { meter.GetPeakValue()? };
            peak = Some(peak.unwrap_or(0.0).max(reading));
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    let completed_qpc = tone.finish()?;
    let detections = recording.finish(command_qpc, completed_qpc, sessions::qpc_frequency()?)?;
    sessions.assert_same_endpoints()?;
    sessions.assert_same_session(session)?;
    if session.muted()? != mute || session.volume()? != volume {
        return Err("fixture mute or volume changed during capture".into());
    }
    emit(json!({
        "event": "tone", "recording": output.file_name(), "command_qpc": command_qpc,
        "completed_qpc": completed_qpc,
        "session_peak": peak, "mute": mute, "volume": volume,
        "endpoint_tone_windows": detections
    }))?;
    Ok(detections)
}

fn run(mode: &str, endpoint: &str, output: PathBuf) -> Result<()> {
    let controller = std::env::current_exe()?;
    let fixture = controller.with_file_name("BackstageWin32Fixture.exe");
    let recorder = controller.with_file_name("audio.exe");
    if !fs::symlink_metadata(&fixture)?.file_type().is_file()
        || !fs::symlink_metadata(&recorder)?.file_type().is_file()
    {
        return Err(
            "stage the pinned native fixture and recorder beside the E11 controller".into(),
        );
    }
    let _apartment = Apartment::new()?;
    let sessions = Sessions::new()?;
    sessions.require_sole_endpoint(endpoint)?;
    fs::create_dir(&output)?;
    let output = output.canonicalize()?;
    let isolated_fixture = output.join("BackstageWin32Fixture.exe");
    fs::copy(fixture, &isolated_fixture)?;
    let mut fixture = OwnedChild(Command::new(isolated_fixture).arg("--e11-audio").spawn()?);
    let pid = fixture.0.id();
    let _ = fixture_window(pid)?;
    let qpc_frequency = sessions::qpc_frequency()?;
    emit(
        json!({"event": "ready", "mode": mode, "fixture_pid": pid, "endpoints": sessions.len(), "qpc_frequency": qpc_frequency}),
    )?;

    let notices = sessions.register(pid)?;
    if sessions.find_owned(pid)?.is_some() {
        return Err("fixture created an audio session before the first Play Tone".into());
    }
    let first = Recording::start(&recorder, &output.join("first-tone.jsonl"), endpoint)?;
    sessions.require_sole_endpoint(endpoint)?;
    let tone = play(pid)?;
    let command_qpc = tone.start_qpc;
    let (endpoint_index, notification_qpc) =
        notices.receiver.recv_timeout(Duration::from_secs(2))?;
    let session = sessions.await_owned(pid)?;
    let original_mute = session.muted()?;
    let original_volume = session.volume()?;
    if endpoint_index != session.index || original_mute || original_volume < 0.1 {
        return Err("unexpected audio route or inaudible pre-existing fixture baseline".into());
    }

    // Only the exact fixture session is ever written. Discard its capture routing if
    // enumeration changes. The scope guard also restores settings after a failed phase.
    let mut restore = sessions::Restore::new(&sessions, &session, original_mute, original_volume);
    let journal = output.join("mute-journal.json");
    if mode == "race" {
        Journal::write(&journal, &session, pid, original_mute)?;
        restore.mute_written = true;
        session.set_mute(true)?;
    }
    let mute_qpc = if mode == "race" { Some(qpc()?) } else { None };
    if notification_qpc < command_qpc || mute_qpc.is_some_and(|mute| mute < notification_qpc) {
        return Err("first-tone command, notification and mute were not observed in order".into());
    }
    if mode == "race" && !session.muted()? {
        return Err("session mute did not read back during the first-tone race".into());
    }
    let completed_qpc = tone.finish()?;
    if mute_qpc.is_some_and(|mute| mute >= completed_qpc) {
        return Err("first-tone race mute arrived after fixture playback completed".into());
    }
    let first_detections = first.finish(command_qpc, completed_qpc, qpc_frequency)?;
    sessions.assert_same_endpoints()?;
    sessions.assert_same_session(&session)?;
    emit(json!({
        "event": "first_tone", "command_qpc": command_qpc, "completed_qpc": completed_qpc,
        "session_notification_qpc": notification_qpc, "mute_qpc": mute_qpc,
        "endpoint_index": endpoint_index, "endpoint_tone_windows": first_detections
    }))?;

    if mode == "race" {
        restore.restore()?;
    } else {
        if first_detections[endpoint_index] < 3
            || first_detections
                .iter()
                .enumerate()
                .any(|(index, &count)| index != endpoint_index && count != 0)
        {
            return Err(
                "positive control did not detect the tone on exactly the owned route".into(),
            );
        }

        restore.mute_written = true;
        let worker = lose_worker(&journal, &session, pid)?;
        let restarted = Sessions::new()?;
        let renewed = Journal::read(&journal)?.session(&restarted)?;
        if !renewed.muted()? {
            return Err("mute did not survive worker termination".into());
        }
        emit(worker)?;
        let muted = measure(
            &sessions,
            &renewed,
            pid,
            &recorder,
            &output.join("muted.jsonl"),
        )?;
        if muted.iter().any(|&count| count != 0) {
            return Err("fixture tone reached a render endpoint while session mute was set".into());
        }

        restore.restore_mute(&restarted)?;
        emit(json!({"event": "restored", "mute": renewed.muted()?}))?;

        restore.volume_written = true;
        renewed.set_volume(ATTENUATION)?;
        let observed = renewed.volume()?;
        if (observed - ATTENUATION).abs() > f32::EPSILON {
            return Err("requested amplitude scalar did not read back".into());
        }
        let attenuated = measure(
            &sessions,
            &renewed,
            pid,
            &recorder,
            &output.join("attenuated.jsonl"),
        )?;
        if attenuated.iter().any(|&count| count != 0) {
            return Err(
                "fixture tone exceeded the endpoint recorder threshold at attenuation".into(),
            );
        }
        restore.restore()?;
        let after = measure(
            &sessions,
            &renewed,
            pid,
            &recorder,
            &output.join("restored.jsonl"),
        )?;
        if after[endpoint_index] < 3
            || after
                .iter()
                .enumerate()
                .any(|(index, &count)| index != endpoint_index && count != 0)
        {
            return Err("restored session did not reproduce the audible control route".into());
        }
    }
    if notices.receiver.try_recv().is_ok() {
        return Err("fixture opened an additional audio session during the run".into());
    }
    sessions.require_sole_endpoint(endpoint)?;
    fixture.stop()?;
    emit(json!({"event":"done", "fixture_exited":true}))
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [worker, journal] if worker == "--mute-worker" => mute_worker(Path::new(journal)),
        [mode, name, guid, mac] if mode == "inventory" => {
            require_test_desktop()?;
            verify_pins(name, guid, mac)?;
            let _apartment = Apartment::new()?;
            let sessions = Sessions::new()?;
            emit(json!({"event":"inventory","active_render_endpoints":sessions.endpoint_ids().collect::<Vec<_>>()}))
        }
        [mode, name, guid, mac, endpoint, output] if mode == "levels" || mode == "race" => {
            require_test_desktop()?;
            verify_pins(name, guid, mac)?;
            let approved = endpoint.to_str().ok_or("invalid approved endpoint identifier")?;
            run(mode.to_str().unwrap(), approved, output.into())
        }
        _ => Err("usage: backstage-e11-audio-probe inventory GUEST MACHINE_GUID MAC\n       backstage-e11-audio-probe (levels|race) GUEST MACHINE_GUID MAC APPROVED_ENDPOINT NEW_OUTPUT_DIRECTORY".into()),
    }
}

fn verify_pins(
    name: &std::ffi::OsStr,
    guid: &std::ffi::OsStr,
    mac: &std::ffi::OsStr,
) -> Result<()> {
    guest::verify(
        name.to_str().ok_or("invalid guest name")?,
        guid.to_str().ok_or("invalid guest MachineGuid")?,
        mac.to_str().ok_or("invalid guest MAC address")?,
    )
}
