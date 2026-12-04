use std::{
    fs,
    os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    process::Child,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use backstage_audio::{Audio, RestoreReport};
use backstage_launch::ProcessIdentity;
use serde::Deserialize;
use serde_json::{Value, json};
use windows::Win32::{
    Foundation::{FILETIME, HANDLE, WAIT_TIMEOUT},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        },
        Threading::{GetProcessTimes, WaitForSingleObject},
    },
};

use crate::{Result, emit, qpc, sessions::Session};

pub struct FixtureJob {
    job: OwnedHandle,
    process: OwnedHandle,
    identity: ProcessIdentity,
}

impl FixtureJob {
    pub fn identity(&self) -> ProcessIdentity {
        self.identity
    }

    pub fn own(child: &Child) -> Result<Self> {
        let native = unsafe { CreateJobObjectW(None, None)? };
        let job = unsafe { OwnedHandle::from_raw_handle(native.0) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        let process = child.as_handle().try_clone_to_owned()?;
        unsafe {
            SetInformationJobObject(
                native,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )?;
            AssignProcessToJobObject(native, HANDLE(process.as_raw_handle()))?;
            GetProcessTimes(
                HANDLE(process.as_raw_handle()),
                &mut created,
                &mut exit,
                &mut kernel,
                &mut user,
            )?;
        }
        let created_at =
            u64::from(created.dwLowDateTime) | (u64::from(created.dwHighDateTime) << 32);
        let owned = Self {
            job,
            process,
            identity: ProcessIdentity {
                pid: child.id(),
                created_at,
            },
        };
        if created_at == 0 || !owned.authorizes(owned.identity) {
            return Err("could not verify the owned fixture process in its job".into());
        }
        Ok(owned)
    }

    fn authorizes(&self, identity: ProcessIdentity) -> bool {
        if identity != self.identity {
            return false;
        }
        let process = HANDLE(self.process.as_raw_handle());
        let mut member = windows_core::BOOL(0);
        unsafe {
            IsProcessInJob(process, Some(HANDLE(self.job.as_raw_handle())), &mut member).is_ok()
                && member.as_bool()
                && WaitForSingleObject(process, 0) == WAIT_TIMEOUT
        }
    }
}

pub struct Guard {
    stop: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<std::result::Result<RestoreReport, String>>>,
    first_mute: mpsc::Receiver<GuardPass>,
    journal: PathBuf,
    identity: ProcessIdentity,
}

pub struct GuardPass {
    pub qpc: [i64; 2],
    pub trigger: &'static str,
}

#[derive(Deserialize)]
struct JournalEntry {
    key: JournalKey,
    process: ProcessIdentity,
    before: bool,
    written: bool,
    pinned_creator: bool,
}

#[derive(Deserialize)]
struct JournalKey {
    endpoint: String,
    instance: String,
}

impl Guard {
    pub fn start(owner: Arc<FixtureJob>, journal: &Path) -> Result<Self> {
        let identity = owner.identity;
        let (ready, started) = mpsc::sync_channel(1);
        let (stop, stopping) = mpsc::channel();
        let (observed, first_mute) = mpsc::sync_channel(1);
        let (notify, wake) = mpsc::sync_channel(1);
        let journal = journal.to_path_buf();
        let worker_journal = journal.clone();
        let worker = thread::Builder::new()
            .name("e11-product-audio".into())
            .spawn(move || {
                let mut audio = Audio::open_with_session_wake(&worker_journal, Some(notify))
                    .map_err(|error| error.to_string())?;
                let authorize = |identity| owner.authorizes(identity);
                let mut first_refresh = true;
                let mut seen = false;
                let passes = (|| -> Result<()> {
                    let wrong_birth = ProcessIdentity {
                        created_at: identity.created_at ^ 1,
                        ..identity
                    };
                    if audio.arm(wrong_birth, authorize)? {
                        return Err("production arm accepted a stale process birth".into());
                    }
                    let before = qpc()?;
                    if !audio.arm(identity, authorize)? {
                        return Err("production arm refused the exact fixture identity".into());
                    }
                    let after = qpc()?;
                    if worker_journal.exists() {
                        return Err("production arm unexpectedly wrote a mute journal".into());
                    }
                    emit(
                        json!({"event":"product_guard_armed","fixture_pid":identity.pid,
                        "fixture_birth":identity.created_at,"arm_qpc":[before, after],
                        "wrong_birth_rejected":true,"journal_written":false,"refresh_pause_ms":50}),
                    )?;
                    ready.send(())?;
                    loop {
                        // Match the production maintenance loop's signal and fallback.
                        let trigger = match wake.recv_timeout(Duration::from_millis(50)) {
                            Ok(()) => "session_notification",
                            Err(mpsc::RecvTimeoutError::Timeout) => "timer",
                            Err(mpsc::RecvTimeoutError::Disconnected) => {
                                return Err("production audio wake channel disconnected".into());
                            }
                        };
                        if !matches!(stopping.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                            break;
                        }
                        let before = qpc()?;
                        let report = audio.guard(identity, authorize)?;
                        let after = qpc()?;
                        if report.shared != 0
                            || report.changed != 0
                            || report.notifications_lost
                            || report.muted > 1
                        {
                            return Err(
                                "production audio guard reported ambiguous or lost coverage".into(),
                            );
                        }
                        if first_refresh {
                            emit(json!({"event":"product_guard_first_refresh",
                                "guard_qpc":[before, after],"trigger":trigger,"muted":report.muted}))?;
                            first_refresh = false;
                        }
                        if report.muted == 1 && !seen {
                            observed.send(GuardPass { qpc: [before, after], trigger })?;
                            seen = true;
                        }
                    }
                    Ok(())
                })();
                let restored = audio.restore(Some(identity), authorize);
                if let Ok(report) = &restored {
                    let _ = emit(
                        json!({"event":"product_guard_restore","restored":report.restored,
                        "changed":report.changed,"pending":report.pending}),
                    );
                }
                passes.map_err(|error| error.to_string())?;
                restored.map_err(|error| error.to_string())
            })?;
        let mut guard = Self {
            stop,
            worker: Some(worker),
            first_mute,
            journal,
            identity,
        };
        if let Err(error) = started.recv_timeout(Duration::from_secs(2)) {
            guard.finish()?;
            return Err(error.into());
        }
        Ok(guard)
    }

    pub fn observe(&self, session: &Session) -> Result<GuardPass> {
        let pass = self.first_mute.recv_timeout(Duration::from_secs(2))?;
        let [entry]: [JournalEntry; 1] = serde_json::from_slice(&fs::read(&self.journal)?)?;
        if entry.key.endpoint != session.endpoint
            || entry.key.instance != session.instance
            || entry.process != self.identity
            || entry.before
            || !entry.written
            || !entry.pinned_creator
            || !session.muted()?
        {
            return Err(
                "product mute did not match the pinned journal and exact session readback".into(),
            );
        }
        let readback = qpc()?;
        let retained: Value = serde_json::from_slice(&fs::read(&self.journal)?)?;
        emit(
            json!({"event":"product_guard_mute","guard_qpc":pass.qpc,"trigger":pass.trigger,
            "readback_qpc":readback,"mute_readback":true,"journal":retained}),
        )?;
        Ok(pass)
    }

    pub fn finish(&mut self) -> Result<RestoreReport> {
        let _ = self.stop.send(());
        self.worker
            .take()
            .ok_or("missing product guard worker")?
            .join()
            .map_err(|_| "product guard worker panicked")?
            .map_err(Into::into)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.worker.is_some() {
            let _ = self.finish();
        }
    }
}
