//! Dedicated MTA worker for journaled WASAPI session effects.

use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use backstage_audio::Audio;
use backstage_backend::{BackendError, BackendResult, ProcessAuthority, ProcessIdentity};
use backstage_launch::{LaunchError, ReleaseEffects};

use crate::windows::display::{AudioScope, ManagedAudio};

const QUEUE_CAPACITY: usize = 16;
const REPLY_TIMEOUT: Duration = Duration::from_secs(2);
const RECOVERY_INTERVAL: Duration = Duration::from_secs(2);
const RECOVERY_BATCH: usize = 8;

#[derive(Clone)]
pub(super) struct AudioAdapter {
    requests: SyncSender<Request>,
}

struct Request {
    operation: Operation,
    identities: Vec<ProcessIdentity>,
    authority: Arc<dyn ProcessAuthority>,
    cancelled: Arc<AtomicBool>,
    reply: SyncSender<BackendResult<()>>,
}

enum Operation {
    Arm,
    Guard,
    Release,
}

struct Attachment {
    adapter: AudioAdapter,
    scope: AudioScope,
    members: Vec<ProcessIdentity>,
    tracked: BTreeSet<ProcessIdentity>,
}

impl AudioAdapter {
    pub(super) fn open(
        journal_path: &Path,
        maintenance_wake: SyncSender<()>,
    ) -> BackendResult<Self> {
        let journal_path = journal_path.to_path_buf();
        let (requests, pending) = mpsc::sync_channel::<Request>(QUEUE_CAPACITY);
        let (ready, startup) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("backstage-wasapi".into())
            .spawn(move || {
                if let Some(parent) = journal_path
                    .parent()
                    .filter(|path| !path.as_os_str().is_empty())
                    && let Err(error) = fs::create_dir_all(parent)
                {
                    let _ = ready.send(Err(audio_error(error)));
                    return;
                }
                let mut audio =
                    match Audio::open_with_session_wake(journal_path, Some(maintenance_wake)) {
                        Ok(audio) => audio,
                        Err(error) => {
                            let _ = ready.send(Err(audio_error(error)));
                            return;
                        }
                    };
                if ready.send(Ok(())).is_err() {
                    return;
                }
                let mut next_recovery = Instant::now();
                let mut last_error = None;
                loop {
                    if Instant::now() >= next_recovery {
                        audio.retire_exited();
                        let error = audio
                            .recover_pending(RECOVERY_BATCH)
                            .err()
                            .map(|error| error.to_string());
                        if error != last_error
                            && let Some(error) = error.as_deref()
                        {
                            let _ = writeln!(io::stderr().lock(), "WASAPI audio recovery: {error}");
                        }
                        last_error = error;
                        next_recovery = Instant::now() + RECOVERY_INTERVAL;
                    }
                    match pending
                        .recv_timeout(next_recovery.saturating_duration_since(Instant::now()))
                    {
                        Ok(request) => {
                            let result = request.run(&mut audio);
                            let _ = request.reply.send(result);
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(audio_error)?;
        startup
            .recv_timeout(REPLY_TIMEOUT)
            .map_err(worker_reply_error)??;
        Ok(Self { requests })
    }

    pub(super) fn attach(&self, scope: AudioScope) -> BackendResult<Box<dyn ManagedAudio>> {
        Ok(Box::new(Attachment {
            adapter: self.clone(),
            members: scope.initial_members.clone(),
            tracked: BTreeSet::new(),
            scope,
        }))
    }

    fn request(
        &self,
        operation: Operation,
        identities: Vec<ProcessIdentity>,
        authority: &Arc<dyn ProcessAuthority>,
    ) -> BackendResult<()> {
        if identities.is_empty() {
            return Ok(());
        }
        let (reply, result) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.requests
            .try_send(Request {
                operation,
                identities,
                authority: Arc::clone(authority),
                cancelled: Arc::clone(&cancelled),
                reply,
            })
            .map_err(|error| {
                BackendError::new(match error {
                    TrySendError::Full(_) => "the WASAPI audio worker is busy",
                    TrySendError::Disconnected(_) => "the WASAPI audio worker stopped",
                })
            })?;
        result.recv_timeout(REPLY_TIMEOUT).map_err(|error| {
            cancelled.store(true, Ordering::Release);
            worker_reply_error(error)
        })?
    }
}

impl Request {
    fn run(&self, audio: &mut Audio) -> BackendResult<()> {
        let authorized = |process: backstage_launch::ProcessIdentity| {
            !self.cancelled.load(Ordering::Acquire)
                && self
                    .authority
                    .check_process(ProcessIdentity {
                        pid: process.pid,
                        birth: process.created_at,
                    })
                    .is_ok()
                && !self.cancelled.load(Ordering::Acquire)
        };
        let mut first_error = None;
        for identity in &self.identities {
            let process = backstage_launch::ProcessIdentity {
                pid: identity.pid,
                created_at: identity.birth,
            };
            if !authorized(process) {
                if matches!(self.operation, Operation::Arm) {
                    return Err(BackendError::new(
                        "the suspended WASAPI process is no longer authorized",
                    ));
                }
                continue;
            }
            match self.operation {
                Operation::Arm => {
                    if !audio.arm(process, authorized).map_err(audio_error)? {
                        return Err(BackendError::new(
                            "could not arm WASAPI for the exact suspended process",
                        ));
                    }
                }
                Operation::Guard => {
                    audio.guard(process, authorized).map_err(audio_error)?;
                }
                Operation::Release => {
                    let result = audio
                        .restore(Some(process), authorized)
                        .map_err(audio_error);
                    let error = match result {
                        Err(error) if authorized(process) => Some(error),
                        Ok(report) if report.pending > 0 && authorized(process) => {
                            Some(BackendError::new(format!(
                                "could not restore all WASAPI sessions for process {}",
                                process.pid
                            )))
                        }
                        Ok(_) | Err(_) => None,
                    };
                    if first_error.is_none() {
                        first_error = error;
                    }
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl Attachment {
    fn guard(&mut self) -> BackendResult<()> {
        // Track before dispatch because a partial guard can change sessions and
        // fail or time out before returning a coverage report.
        self.tracked.extend(self.members.iter().copied());
        self.adapter.request(
            Operation::Guard,
            self.members.clone(),
            &self.scope.authority,
        )
    }
}

impl ManagedAudio for Attachment {
    fn arm(&mut self, owner: ProcessIdentity) -> BackendResult<()> {
        self.tracked.insert(owner);
        self.adapter
            .request(Operation::Arm, vec![owner], &self.scope.authority)
    }

    fn update(&mut self, members: &[ProcessIdentity]) -> BackendResult<()> {
        self.members.clear();
        self.members.extend_from_slice(members);
        self.guard()
    }
}

impl ReleaseEffects for Attachment {
    fn release(&mut self) -> Result<(), LaunchError> {
        self.adapter
            .request(
                Operation::Release,
                self.tracked.iter().copied().collect(),
                &self.scope.restore_authority,
            )
            .map_err(to_launch_error)
    }

    fn restore(&mut self) -> Result<(), LaunchError> {
        self.guard().map_err(to_launch_error)
    }
}

fn worker_reply_error(error: mpsc::RecvTimeoutError) -> BackendError {
    BackendError::new(match error {
        mpsc::RecvTimeoutError::Timeout => "the WASAPI audio worker timed out",
        mpsc::RecvTimeoutError::Disconnected => "the WASAPI audio worker stopped",
    })
}

fn audio_error(error: impl std::fmt::Display) -> BackendError {
    BackendError::new(format!("WASAPI audio: {error}"))
}

fn to_launch_error(error: BackendError) -> LaunchError {
    LaunchError::Invalid(error.error)
}
