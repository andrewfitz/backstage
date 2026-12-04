mod causal;
mod coverage;
mod guest;
#[path = "../../src/guest_adapter.rs"]
mod guest_adapter;
#[path = "../../src/mac_address.rs"]
mod mac_address;
mod process_capture;
mod product_guard;
mod recording_trace;
mod render_tap;
mod sessions;
mod silent_guard;
mod windows_test;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::core::Interface;

use recording_trace::{RecorderEvent, RecordingTrace};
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
        self.read_until(Instant::now() + Duration::from_secs(8))
    }

    fn read_until(&self, deadline: Instant) -> Result<Option<String>> {
        let now = Instant::now();
        if now >= deadline {
            return Err("recorder deadline expired".into());
        }
        match self.0.recv_timeout(deadline - now) {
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
    deadline: Instant,
    raw_bytes: usize,
    raw: fs::File,
    name: String,
    trace: RecordingTrace,
    marker_writer: Option<(PathBuf, String)>,
    pre_observed: i64,
}

impl Recording {
    fn start(exe: &Path, output: &Path, endpoint: &str, causal: bool) -> Result<Self> {
        let name = output
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or("invalid recording file name")?
            .to_owned();
        let raw = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)?;
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut command = Command::new(exe);
        command.args([if causal { "6" } else { "4" }, "440", endpoint]);
        if causal {
            command.arg("--causal");
        }
        let mut child = OwnedChild(command.stdout(Stdio::piped()).spawn()?);
        let events = ChildLines::new(child.0.stdout.take().ok_or("missing recorder stdout")?);
        let mut trace = RecordingTrace::default();
        if causal {
            trace.causal = Some(causal::CausalTrace::default());
        }
        Ok(Self {
            child,
            events,
            deadline,
            raw_bytes: 0,
            raw,
            name,
            trace,
            marker_writer: causal.then(|| (exe.to_owned(), endpoint.to_owned())),
            pre_observed: 0,
        })
    }

    fn next_line(&mut self) -> Result<Option<String>> {
        let Some(line) = self.events.read_until(self.deadline)? else {
            return Ok(None);
        };
        self.raw_bytes = self.raw_bytes.saturating_add(line.len() + 1);
        if self.raw_bytes > 1024 * 1024 {
            return Err("native recorder exceeded its evidence size bound".into());
        }
        writeln!(self.raw, "{line}")?;
        self.raw.flush()?;
        Ok(Some(line))
    }

    fn drain_and_join(&mut self, frequency: i64) -> Result<std::process::ExitStatus> {
        // Packet validity affects qualification. Continue draining the exact
        // owned recorder and preserve its raw stream and actual exit.
        while let Some(line) = self.next_line()? {
            self.trace.observe(&line, frequency);
        }
        let exit = loop {
            if let Some(exit) = self.child.0.try_wait()? {
                break exit;
            }
            if Instant::now() >= self.deadline {
                return Err("native recorder did not exit before its deadline".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        self.raw.sync_all()?;
        Ok(exit)
    }

    fn write_marker(&self, marker: &str) -> Result<i64> {
        let (exe, endpoint) = self.marker_writer.as_ref().ok_or("missing marker writer")?;
        let requested = qpc()?;
        let mut child = OwnedChild(
            Command::new(exe)
                .args(["--e11-marker", endpoint, marker])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()?,
        );
        let pid = child.0.id();
        while Instant::now() < self.deadline {
            if let Some(exit) = child.0.try_wait()? {
                emit(
                    json!({"event":"causal_marker_writer", "recording":self.name, "marker":marker,
                    "requested_qpc":requested, "pid":pid, "exit":exit.code()}),
                )?;
                if !exit.success() {
                    return Err("endpoint marker writer exited unsuccessfully".into());
                }
                return Ok(requested);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err("endpoint marker writer exceeded the recorder deadline".into())
    }

    fn await_pre_roll(&mut self, frequency: i64) -> Result<i64> {
        let first = self.next_line()?.ok_or("missing recorder readiness")?;
        let RecorderEvent::Ready {
            endpoints: 1,
            tone_hz: 440,
            mmcss_task,
            mmcss_index,
            thread_id,
        } = serde_json::from_str(&first)?
        else {
            return Err("recorder did not confirm baseline endpoint coverage".into());
        };
        if self.marker_writer.is_some() {
            if mmcss_task.as_deref() != Some("Audio")
                || mmcss_index.is_none()
                || thread_id.is_none_or(|id| id == 0)
            {
                return Err("causal recorder did not confirm MMCSS registration".into());
            }
            let mut requested = None;
            while let Some(line) = self.next_line()? {
                self.trace.observe(&line, frequency);
                let trace = self.trace.causal.as_ref().ok_or("missing causal trace")?;
                if trace.fault.is_some() || self.trace.summary.is_some() || self.trace.done {
                    return Err(
                        "recorder ended or reported invalid causal pre-marker evidence".into(),
                    );
                }
                let Some(requested_qpc) = requested else {
                    if let Some(end_frame) = trace.startup_quiet_end() {
                        if self.child.0.try_wait()?.is_some() {
                            return Err("recorder exited before pre-marker authorization".into());
                        }
                        emit(
                            json!({"event":"causal_startup_quiet", "recording":self.name,
                            "end_frame":end_frame, "mmcss_task":mmcss_task,
                            "mmcss_index":mmcss_index, "thread_id":thread_id}),
                        )?;
                        requested = Some(self.write_marker("pre")?);
                    }
                    continue;
                };
                if trace.pre_end != 0 {
                    if trace.pre_dequeue_before < requested_qpc {
                        return Err(
                            "pre-marker was acquired before its writer was requested".into()
                        );
                    }
                    self.pre_observed = qpc()?;
                    if self.child.0.try_wait()?.is_some() {
                        return Err("recorder exited before causal stimulus authorization".into());
                    }
                    emit(
                        json!({"event":"causal_pre_marker_observed", "recording":self.name,
                        "observed_qpc":self.pre_observed, "end_frame":trace.pre_end}),
                    )?;
                    return Ok(self.pre_observed);
                }
            }
            return Err("recorder reached EOF without a verified pre-marker".into());
        }
        while let Some(line) = self.next_line()? {
            self.trace.observe(&line, frequency);
            if self.trace.first_fault.is_some() || self.trace.summary.is_some() || self.trace.done {
                return Err("recorder ended or reported invalid data before pre-roll".into());
            }
            let now = qpc()?;
            if let Some(proof) = self.trace.coverage.pre_roll_at(now, frequency) {
                if self.child.0.try_wait()?.is_some() {
                    return Err("recorder exited before stimulus authorization".into());
                }
                emit(json!({
                    "event":"preroll_ready", "recording":self.name, "qpc_frequency":frequency,
                    "approved_qpc":now, "packet_records":self.trace.packets,
                    "pair_first_position":proof.first_position, "pair_next_position":proof.next_position,
                    "pair_end_100ns":proof.pair_end_100ns, "known_break_end_100ns":proof.break_end_100ns,
                }))?;
                return Ok(now);
            }
        }
        Err("recorder reached EOF without a verified pre-roll".into())
    }

    fn prepare(&mut self, frequency: i64) -> Result<i64> {
        match self.await_pre_roll(frequency) {
            Ok(approved) => Ok(approved),
            Err(error) => {
                let joined = self.drain_and_join(frequency);
                emit(json!({
                    "event":"preroll_failed", "recording":self.name, "stimulus_sent":false,
                    "error":error.to_string(), "qpc_frequency":frequency, "packet_records":self.trace.packets,
                    "first_fault":self.trace.first_fault, "native_summary":self.trace.summary,
                    "causal_fault":self.trace.causal.as_ref().and_then(|trace| trace.fault),
                    "causal_coverage_break":self.trace.causal.as_ref().and_then(|trace| trace.coverage_break.as_ref()),
                    "recorder_done":self.trace.done,
                    "recorder_exit":joined.as_ref().ok().and_then(|exit| exit.code()),
                    "drain_error":joined.err().map(|error| error.to_string()),
                }))?;
                Err(error)
            }
        }
    }

    fn finish(mut self, command_qpc: i64, completed_qpc: i64, frequency: i64) -> Result<Vec<u64>> {
        let post_requested = self
            .marker_writer
            .is_some()
            .then(|| self.write_marker("post"));
        let exit = self.drain_and_join(frequency)?;
        let trace = &self.trace;

        let tone_windows = trace.validated_tone_windows();
        let duration_ok =
            (i128::from(completed_qpc) - i128::from(command_qpc)) * 5 >= i128::from(frequency);
        if let Some(causal) = &trace.causal {
            let witness = post_requested
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .and_then(|requested| {
                    if !exit.success() || !trace.done || trace.summary.is_none() || !duration_ok {
                        return None;
                    }
                    causal.witness(
                        self.pre_observed,
                        command_qpc,
                        completed_qpc,
                        *requested,
                        frequency,
                    )
                });
            emit(
                json!({"event":"experimental_causal_capture_coverage", "recording":self.name,
                "command_qpc":command_qpc, "completed_qpc":completed_qpc, "qpc_frequency":frequency,
                "recorder_exit":exit.code(), "recorder_done":trace.done, "packet_records":trace.packets,
                "native_summary":trace.summary, "native_clock_fault":trace.first_fault,
                "nonmonotonic_packet_records":trace.nonmonotonic_packets, "causal_fault":causal.fault,
                "causal_coverage_break":causal.coverage_break,
                "marker_writer_error":post_requested.as_ref().and_then(|result| result.as_ref().err()).map(ToString::to_string),
                "witness":witness}),
            )?;
            let witness = witness.ok_or("no verified experimental causal sample coverage")?;
            return Ok(vec![witness.tone_windows]);
        }
        let covered = exit.success()
            && tone_windows.is_some()
            && trace.coverage.covers(command_qpc, completed_qpc, frequency);
        emit(json!({
            "event": "capture_coverage", "recording": self.name,
            "command_qpc": command_qpc, "completed_qpc": completed_qpc, "qpc_frequency": frequency,
            "duration_ok": duration_ok, "covered": covered,
            "recorder_exit": exit.code(), "recorder_done": trace.done,
            "packet_records": trace.packets, "nonmonotonic_packet_records": trace.nonmonotonic_packets,
            "clock_setup_records": trace.clock_setup_records,
            "clock_anchor_records": trace.clock_anchor_records,
            "first_fault": trace.first_fault, "native_summary": trace.summary,
            "packet_frames_in_valid_prefix": trace.coverage.frames,
            "discontinuities_in_valid_prefix": trace.coverage.discontinuities,
            "device_position_gaps_in_valid_prefix": trace.coverage.device_position_gaps,
            "qpc_span_count_in_valid_prefix": trace.coverage.span_count(),
            "max_contiguous_packet_timestamp_deviation_100ns_in_valid_prefix":
                trace.coverage.max_contiguous_packet_timestamp_deviation_100ns,
            "endpoint_tone_windows": tone_windows.map(|count| [count]),
        }))?;
        if !exit.success() {
            return Err(
                "native recorder exited unsuccessfully after its evidence was drained".into(),
            );
        }
        if trace.first_fault.is_some() || tone_windows.is_none() {
            return Err(
                "invalid timestamped loopback evidence; native recorder output was retained".into(),
            );
        }
        if !duration_ok || !covered {
            return Err(
                "loopback packets do not cover the complete measured fixture stimulus".into(),
            );
        }
        Ok(vec![tone_windows.ok_or("missing recorder summary")?])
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
    causal: bool,
    target: Option<process_capture::Target>,
) -> Result<Vec<u64>> {
    sessions.assert_same_session(session)?;
    sessions.require_sole_endpoint(&session.endpoint)?;
    let process_read = target
        .map(|target| {
            process_capture::Capture::start(
                recorder,
                output.parent().ok_or("missing output directory")?,
                output
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .ok_or("invalid phase name")?,
                &session.endpoint,
                target,
            )
        })
        .transpose()?;
    let mut recording = Recording::start(recorder, output, &session.endpoint, causal)?;
    let mute = session.muted()?;
    let volume = session.volume()?;
    let meter: Option<IAudioMeterInformation> = session.control.cast().ok();
    let mut peak = None::<f32>;
    let frequency = sessions::qpc_frequency()?;
    let approved = recording.prepare(frequency)?;
    sessions.require_sole_endpoint(&session.endpoint)?;
    let tone = play(pid, &recording.name, frequency, approved)?;
    for _ in 0..30 {
        if let Some(meter) = &meter {
            let reading = unsafe { meter.GetPeakValue()? };
            peak = Some(peak.unwrap_or(0.0).max(reading));
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    let interval = tone.finish()?;
    let command_qpc = interval.dispatch_qpc;
    let completed_qpc = interval.completed_qpc;
    let detections = recording.finish(command_qpc, completed_qpc, frequency);
    let process_result = process_read
        .map(|capture| capture.finish(command_qpc, completed_qpc))
        .transpose();
    let detections = detections?;
    process_result?;
    sessions.assert_same_endpoints()?;
    sessions.assert_same_session(session)?;
    if session.muted()? != mute || session.volume()? != volume {
        return Err("fixture mute or volume changed during capture".into());
    }
    emit(json!({
        "event": "tone", "recording": output.file_name().and_then(|name| name.to_str()), "command_qpc": command_qpc,
        "completed_qpc": completed_qpc,
        "session_peak": peak, "mute": mute, "volume": volume,
        "endpoint_tone_windows": detections
    }))?;
    Ok(detections)
}

fn run(mode: &str, endpoint: &str, output: PathBuf) -> Result<()> {
    let product = mode == "guard-causal-tap";
    let tap = product || mode == "race-causal-tap";
    let causal = tap
        || matches!(
            mode,
            "levels-causal" | "race-causal" | "levels-causal-process"
        );
    let race = tap || matches!(mode, "race" | "race-causal");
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
    let mut fixture_command = Command::new(isolated_fixture);
    let tap_path = output.join("fixture-render-tap.jsonl");
    if tap {
        let evidence = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tap_path)?;
        fixture_command
            .args([
                if product {
                    "--e11-product-render-tap"
                } else {
                    "--e11-render-tap"
                },
                endpoint,
            ])
            .stdout(Stdio::from(evidence));
    } else {
        fixture_command.arg("--e11-audio");
    }
    let mut fixture = OwnedChild(fixture_command.spawn()?);
    let job = product
        .then(|| product_guard::FixtureJob::own(&fixture.0).map(std::sync::Arc::new))
        .transpose()?;
    let pid = fixture.0.id();
    let _ = fixture_window(pid)?;
    let qpc_frequency = sessions::qpc_frequency()?;
    let process_target = (mode == "levels-causal-process")
        .then(|| process_capture::Target::fixture(&fixture.0))
        .transpose()?;
    emit(
        json!({"event": "ready", "mode": mode, "experimental_causal": causal,
        "fixture_pid": pid, "endpoints": sessions.len(), "qpc_frequency": qpc_frequency}),
    )?;

    let notices = sessions.register(pid)?;
    if sessions.find_owned(pid)?.is_some() {
        return Err("fixture created an audio session before the first Play Tone".into());
    }
    let process_read = process_target
        .map(|target| {
            process_capture::Capture::start(&recorder, &output, "first-tone", endpoint, target)
        })
        .transpose()?;
    let mut first = Recording::start(
        &recorder,
        &output.join("first-tone.jsonl"),
        endpoint,
        causal,
    )?;
    let approved = first.prepare(qpc_frequency)?;
    sessions.require_sole_endpoint(endpoint)?;
    if let Some(job) = job {
        let mut guard =
            product_guard::Guard::start(job.clone(), &output.join("product-mute-journal.json"))?;
        if sessions.find_owned(pid)?.is_some() || notices.receiver.try_recv().is_ok() {
            return Err(
                "fixture created a session before the production arm acknowledgement".into(),
            );
        }
        let tone = play(pid, &first.name, qpc_frequency, approved)?;
        let evidence = (|| -> Result<_> {
            let notice = notices.receiver.recv_timeout(Duration::from_secs(2))?;
            let session = sessions.await_owned(pid)?;
            if notice.endpoint_index != session.index
                || notice.instance.is_empty()
                || notice.instance != session.instance
            {
                return Err("product trial did not observe the exact fixture session".into());
            }
            let pass = guard.observe(&session);
            Ok((notice, session, pass))
        })();
        let interval = tone.finish()?;
        let dispatch = interval.dispatch_qpc;
        let completed = interval.completed_qpc;
        let detections = first.finish(dispatch, completed, qpc_frequency);
        let restored = guard.finish();
        let (notice, session, pass) = evidence?;
        let pass = pass?;
        let bracket = pass.qpc;
        if notice.tick < dispatch || bracket[1] < dispatch {
            return Err(
                "product notification or guard completion preceded fixture dispatch".into(),
            );
        }
        emit(
            json!({"event":"product_guard_timing","notification_qpc":notice.tick,
            "guard_qpc":bracket,"command_qpc":dispatch,"completed_qpc":completed,
            "trigger":pass.trigger,
            "guard_completed_before_playback_return":bracket[1] < completed}),
        )?;
        render_tap::report(
            &tap_path,
            dispatch,
            completed,
            bracket,
            qpc_frequency,
            "product_guard_pass",
        )?;
        let restored = restored?;
        sessions.assert_same_session(&session)?;
        if restored.restored != 1
            || restored.pending != 0
            || restored.changed != 0
            || session.muted()?
        {
            return Err("product restore did not return the exact live session to unmuted".into());
        }
        emit(json!({"event":"product_guard_restore_readback","mute":false}))?;
        // A second playback on the restored fixture establishes the detector's
        // positive control even when the first endpoint witness was refused.
        let mut control =
            Recording::start(&recorder, &output.join("restored.jsonl"), endpoint, true)?;
        let approved = control.prepare(qpc_frequency)?;
        sessions.require_sole_endpoint(endpoint)?;
        let played = play(pid, &control.name, qpc_frequency, approved)?.finish()?;
        let control_windows =
            control.finish(played.dispatch_qpc, played.completed_qpc, qpc_frequency);
        render_tap::report_positive_control(
            &tap_path,
            played.dispatch_qpc,
            played.completed_qpc,
            qpc_frequency,
        )?;
        let control_windows = control_windows?;
        sessions.assert_same_session(&session)?;
        if !matches!(control_windows.as_slice(), [count] if *count >= 3) {
            return Err(
                "restored product fixture did not produce a positive endpoint control".into(),
            );
        }
        if notices.receiver.try_recv().is_ok() {
            return Err("product fixture opened an additional audio session".into());
        }
        let detections = detections?;
        emit(
            json!({"event":"product_guard_endpoint","first_tone_windows":detections,
            "restored_tone_windows":control_windows}),
        )?;
        if pass.trigger != "session_notification" {
            return Err(
                "the fixture mute used the timer fallback instead of the production wake".into(),
            );
        }
        sessions.require_sole_endpoint(endpoint)?;
        fixture.stop()?;
        return emit(json!({"event":"done","fixture_exited":true}));
    }
    let tone = play(pid, &first.name, qpc_frequency, approved)?;
    let notice = notices.receiver.recv_timeout(Duration::from_secs(2))?;
    let endpoint_index = notice.endpoint_index;
    let notification_qpc = notice.tick;
    let session = sessions.await_owned(pid)?;
    if endpoint_index != session.index
        || notice.instance.is_empty()
        || notice.instance != session.instance
    {
        return Err("session notification did not identify the exact fixture session".into());
    }
    let original_mute = session.muted()?;
    let original_volume = session.volume()?;
    if original_mute || original_volume < 0.1 {
        return Err("unexpected audio route or inaudible pre-existing fixture baseline".into());
    }

    // Only the exact fixture session is ever written. Discard its capture routing if
    // enumeration changes. The scope guard also restores settings after a failed phase.
    let mut restore = sessions::Restore::new(&sessions, &session, original_mute, original_volume);
    let journal = output.join("mute-journal.json");
    let mute_bracket = if race {
        Journal::write(&journal, &session, pid, original_mute)?;
        restore.mute_written = true;
        let before = qpc()?;
        session.set_mute(true)?;
        let after = qpc()?;
        if !session.muted()? {
            return Err("session mute did not read back during the first-tone race".into());
        }
        let readback = qpc()?;
        emit(
            json!({"event":"race_mute_observed","recording":first.name,"fixture_pid":pid,
            "session_notification_qpc":notification_qpc,"mute_qpc":after,
            "mute_call_qpc":[before, after],"mute_readback_qpc":readback,"mute_readback":true}),
        )?;
        Some([before, after])
    } else {
        None
    };
    let mute_qpc = mute_bracket.map(|[_, after]| after);
    let interval = tone.finish()?;
    let command_qpc = interval.dispatch_qpc;
    let completed_qpc = interval.completed_qpc;
    if notification_qpc < command_qpc
        || mute_bracket.is_some_and(|[before, after]| before < notification_qpc || after < before)
    {
        return Err("first-tone command, notification and mute were not observed in order".into());
    }
    if mute_qpc.is_some_and(|mute| mute >= completed_qpc) {
        return Err("first-tone race mute arrived after fixture playback completed".into());
    }
    let first_detections = first.finish(command_qpc, completed_qpc, qpc_frequency);
    // The fixture's renderer and the endpoint capture observe different
    // streams. Keep their outcomes distinct if endpoint coverage is refused.
    let tap_result = mute_bracket
        .filter(|_| tap)
        .map(|mute| {
            render_tap::report(
                &tap_path,
                command_qpc,
                completed_qpc,
                mute,
                qpc_frequency,
                "direct_mute_call",
            )
        })
        .transpose();
    if let Err(error) = &tap_result {
        emit(json!({"event":"experimental_fixture_render_tap_failed","error":error.to_string()}))?;
    }
    let process_result = process_read
        .map(|capture| capture.finish(command_qpc, completed_qpc))
        .transpose();
    let first_detections = first_detections?;
    tap_result?;
    process_result?;
    sessions.assert_same_endpoints()?;
    sessions.assert_same_session(&session)?;
    emit(json!({
        "event": "first_tone", "command_qpc": command_qpc, "completed_qpc": completed_qpc,
        "session_notification_qpc": notification_qpc, "mute_qpc": mute_qpc,
        "endpoint_index": endpoint_index, "endpoint_tone_windows": first_detections
    }))?;

    if race {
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
            causal,
            process_target,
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
            causal,
            process_target,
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
            causal,
            process_target,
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
        [worker, name, guid, mac, endpoint] if worker == "--silent-render-worker" => {
            require_test_desktop()?;
            verify_pins(name, guid, mac)?;
            silent_guard::worker(endpoint.to_str().ok_or("invalid approved endpoint identifier")?)
        }
        [mode, name, guid, mac, endpoint, output] if mode == "guard-silent" => {
            require_test_desktop()?;
            verify_pins(name, guid, mac)?;
            let approved = endpoint.to_str().ok_or("invalid approved endpoint identifier")?;
            silent_guard::run([name, guid, mac], approved, Path::new(output))
        }
        [mode, name, guid, mac] if mode == "inventory" => {
            require_test_desktop()?;
            verify_pins(name, guid, mac)?;
            let _apartment = Apartment::new()?;
            let sessions = Sessions::new()?;
            emit(json!({"event":"inventory","active_render_endpoints":sessions.endpoint_ids().collect::<Vec<_>>()}))
        }
        [mode, name, guid, mac, endpoint, output]
            if mode == "levels" || mode == "race" || mode == "levels-causal" || mode == "race-causal" || mode == "levels-causal-process" || mode == "race-causal-tap" || mode == "guard-causal-tap" => {
            require_test_desktop()?;
            verify_pins(name, guid, mac)?;
            let approved = endpoint.to_str().ok_or("invalid approved endpoint identifier")?;
            let mode = mode.to_str().ok_or("invalid E11 mode")?;
            run(mode, approved, output.into())
        }
        _ => Err("usage: backstage-e11-audio-probe inventory GUEST MACHINE_GUID MAC\n       backstage-e11-audio-probe (levels|race|levels-causal|race-causal|levels-causal-process|race-causal-tap|guard-causal-tap|guard-silent) GUEST MACHINE_GUID MAC APPROVED_ENDPOINT NEW_OUTPUT_DIRECTORY".into()),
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
