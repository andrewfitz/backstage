use std::{
    ffi::OsStr,
    fs,
    io::{self, BufRead, Write},
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use serde_json::json;
use windows::{
    Win32::{
        Media::Audio::{
            AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_NOPERSIST,
            IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
        },
        System::{
            Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree},
            JobObjects::IsProcessInJob,
            Threading::GetCurrentProcess,
        },
    },
    core::{GUID, HSTRING},
};

use crate::{
    ChildLines, OwnedChild, Result, emit,
    product_guard::{FixtureJob, Guard},
    qpc,
    sessions::{self, Apartment, Sessions},
};

/// The worker can open only its own session on the pinned endpoint.
/// Every submitted frame carries WASAPI's explicit silence flag.
pub fn worker(endpoint: &str) -> Result<()> {
    let _apartment = Apartment::new()?;
    let sessions = Sessions::new()?;
    sessions.require_sole_endpoint(endpoint)?;
    let mut input = io::stdin().lock();
    emit(json!({"event":"silent_worker_ready"}))?;
    command(&mut input, "start")?;
    let mut member = windows_core::BOOL(0);
    unsafe { IsProcessInJob(GetCurrentProcess(), None, &mut member)? };
    if !member.as_bool() {
        return Err("silent worker is outside its owned job".into());
    }

    let all: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let native_endpoint = unsafe { all.GetDevice(&HSTRING::from(endpoint))? };
    let client: IAudioClient = unsafe { native_endpoint.Activate(CLSCTX_ALL, None)? };
    let private_session = GUID::new()?;
    let format = unsafe { client.GetMixFormat()? };
    let initialized = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_NOPERSIST,
            1_000_000,
            0,
            format,
            Some(&private_session),
        )
    };
    unsafe { CoTaskMemFree(Some(format.cast())) };
    initialized?;
    sessions.require_sole_endpoint(endpoint)?;
    let frames = unsafe { client.GetBufferSize()? };
    if frames == 0 {
        return Err("silent render buffer has zero frames".into());
    }
    let render: IAudioRenderClient = unsafe { client.GetService()? };
    unsafe {
        render.GetBuffer(frames)?;
        render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        client.Start()?;
    }
    emit(json!({"event":"silent_worker_started","silent_frames":frames}))?;
    command(&mut input, "stop")?;
    unsafe { client.Stop()? };
    emit(json!({"event":"silent_worker_stopped"}))
}

fn command(input: &mut impl BufRead, expected: &str) -> Result<()> {
    let mut line = String::new();
    input.read_line(&mut line)?;
    if line.trim_end_matches(['\r', '\n']) != expected {
        return Err("unexpected silent worker command".into());
    }
    Ok(())
}

fn event(lines: &ChildLines, expected: &str) -> Result<()> {
    let line = lines
        .read_until(Instant::now() + Duration::from_secs(2))?
        .ok_or("silent worker exited before its receipt")?;
    let value: serde_json::Value = serde_json::from_str(&line)?;
    if value["event"].as_str() != Some(expected) {
        return Err("unexpected silent worker receipt".into());
    }
    emit(value)
}

pub fn run(pins: [&OsStr; 3], endpoint: &str, output: &Path) -> Result<()> {
    let _apartment = Apartment::new()?;
    let sessions = Sessions::new()?;
    sessions.require_sole_endpoint(endpoint)?;
    fs::create_dir(output)?;
    let mut child = OwnedChild(
        Command::new(std::env::current_exe()?)
            .arg("--silent-render-worker")
            .args(pins)
            .arg(endpoint)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let owner = Arc::new(FixtureJob::own(&child.0)?);
    let identity = owner.identity();
    let pid = identity.pid;
    let frequency = sessions::qpc_frequency()?;
    emit(
        json!({"event":"ready","mode":"guard-silent","fixture_pid":pid,
        "fixture_birth":identity.created_at,"qpc_frequency":frequency,"audio_capture":false}),
    )?;
    let mut input = child.0.stdin.take().ok_or("missing silent worker input")?;
    let lines = ChildLines::new(
        child
            .0
            .stdout
            .take()
            .ok_or("missing silent worker output")?,
    );
    event(&lines, "silent_worker_ready")?;
    let notices = sessions.register(pid)?;
    let mut guard = Guard::start(owner.clone(), &output.join("product-mute-journal.json"))?;
    if sessions.find_owned(pid)?.is_some() || notices.receiver.try_recv().is_ok() {
        return Err("silent worker had a session before its arm acknowledgement".into());
    }

    emit(json!({"event":"silent_guard_ready","fixture_pid":pid,"audio_capture":false}))?;
    sessions.require_sole_endpoint(endpoint)?;
    let dispatch = qpc()?;
    input.write_all(b"start\n")?;
    let notice = notices.receiver.recv_timeout(Duration::from_secs(2))?;
    let session = sessions.await_owned(pid)?;
    if notice.tick < dispatch
        || notice.endpoint_index != session.index
        || notice.instance.is_empty()
        || notice.instance != session.instance
    {
        return Err("notification did not identify the private silent session".into());
    }
    let pass = guard.observe(&session)?;
    if pass.qpc[1] < dispatch {
        return Err("silent session guard returned before worker dispatch".into());
    }
    event(&lines, "silent_worker_started")?;
    emit(json!({"event":"silent_guard_timing","command_qpc":dispatch,
        "notification_qpc":notice.tick,"guard_qpc":pass.qpc,"trigger":pass.trigger}))?;

    let result = guard.finish()?;
    sessions.assert_same_session(&session)?;
    if result.restored != 1 || result.pending != 0 || result.changed != 0 || session.muted()? {
        return Err("the exact silent session did not restore to unmuted".into());
    }
    emit(json!({"event":"product_guard_restore_readback","mute":false}))?;
    if notices.receiver.try_recv().is_ok() {
        return Err("silent worker unexpectedly created a second fixture session".into());
    }
    sessions.require_sole_endpoint(endpoint)?;
    input.write_all(b"stop\n")?;
    event(&lines, "silent_worker_stopped")?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let status = loop {
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            return Err("silent worker did not join before its deadline".into());
        }
        thread::sleep(Duration::from_millis(10));
    };
    if !status.success() || pass.trigger != "session_notification" {
        return Err("silent session did not complete with a real notification wake".into());
    }
    emit(json!({"event":"done","fixture_exited":true,"audio_capture":false}))
}
