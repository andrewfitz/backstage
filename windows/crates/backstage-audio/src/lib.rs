//! Scoped WASAPI session mute. Drive `Audio::guard` repeatedly on a dedicated
//! MTA thread while an app is guarded. Call `Audio::restore` before releasing
//! that app's ownership or terminating it, and again during recovery with
//! authority over any surviving managed processes.
#![cfg(any(windows, test))]

mod journal;
#[cfg(windows)]
mod native;
#[cfg(windows)]
pub use native::Audio;

use backstage_launch::ProcessIdentity;
use journal::{Entry, Journal, Key};
use std::io;

use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::SyncSender,
};

struct NotificationQueue<T> {
    items: SyncSender<T>,
    wake: Option<SyncSender<()>>,
    lost: AtomicBool,
}

impl<T> NotificationQueue<T> {
    fn new(items: SyncSender<T>, wake: Option<SyncSender<()>>) -> Self {
        Self {
            items,
            wake,
            lost: AtomicBool::new(false),
        }
    }

    fn queue(&self, item: T, single_process: bool) {
        if self.items.try_send(item).is_err() {
            self.lost.store(true, Ordering::Relaxed);
            return;
        }
        if single_process && let Some(wake) = &self.wake {
            let _ = wake.try_send(());
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Journal(io::Error),
    #[cfg(windows)]
    Wasapi(windows::core::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Journal(error) => write!(f, "audio mute journal: {error}"),
            #[cfg(windows)]
            Self::Wasapi(error) => write!(f, "WASAPI: {error}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Journal(error)
    }
}

#[cfg(windows)]
impl From<windows::core::Error> for Error {
    fn from(error: windows::core::Error) -> Self {
        Self::Wasapi(error)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    /// Eligible sessions observed muted or successfully muted in this pass.
    pub muted: usize,
    /// Eligible sessions whose mute value changed outside Backstage.
    pub changed: usize,
    /// Shared sessions whose reported creator PID matches the requested PID.
    /// WASAPI does not expose every participant of other shared sessions.
    pub shared: usize,
    /// Whether notification delivery was incomplete since this controller opened.
    pub notifications_lost: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestoreReport {
    pub restored: usize,
    pub changed: usize,
    /// Journal entries kept for retry because the exact session and its live
    /// owned process could not be validated.
    pub pending: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PeakPolicy {
    #[default]
    Disabled,
    /// Opt into instantaneous samples with unverified behavior under mute.
    Experimental,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Peak {
    Disabled,
    Unavailable,
    /// Maximum sampled reading across qualifying sessions. Zero is a meter
    /// reading and does not establish silence or absence of render activity.
    Unverified {
        maximum: f32,
        sessions: usize,
    },
}

trait Session {
    fn creator(&self) -> ProcessIdentity;

    fn current(
        &self,
        entry: &Entry,
        authority: &impl Fn(ProcessIdentity) -> bool,
    ) -> Result<Option<bool>>;

    /// Compare and write after rechecking the exact owner and expected mute.
    /// WASAPI exposes separate GetMute and SetMute calls.
    fn change(
        &self,
        entry: &Entry,
        expected: bool,
        value: bool,
        authority: &impl Fn(ProcessIdentity) -> bool,
    ) -> Result<Change>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Applied,
    Changed,
    Unavailable,
}

fn guard_session(
    journal: &mut Journal,
    session: &impl Session,
    key: Key,
    process: ProcessIdentity,
    authority: &impl Fn(ProcessIdentity) -> bool,
    report: &mut Coverage,
) -> Result<()> {
    if session.creator() != process || journal.is_historical(&key) {
        return Ok(());
    }
    let entry = Entry {
        key,
        process,
        before: false,
        written: true,
        pinned_creator: true,
    };
    match session.current(&entry, authority)? {
        Some(true) => report.muted += 1,
        Some(false) if journal.contains(&entry.key) => report.changed += 1,
        Some(false) => {
            journal.insert(entry.clone())?;
            match session.change(&entry, entry.before, entry.written, authority)? {
                Change::Applied => report.muted += 1,
                Change::Changed => {
                    journal.remove(&entry.key)?;
                    report.changed += 1;
                }
                Change::Unavailable => journal.remove(&entry.key)?,
            }
        }
        None => {}
    }
    Ok(())
}

fn restore_session(
    journal: &mut Journal,
    entry: &Entry,
    session: Option<&impl Session>,
    authority: &impl Fn(ProcessIdentity) -> bool,
    report: &mut RestoreReport,
) -> Result<()> {
    let change = match session {
        Some(session) if entry.pinned_creator && session.creator() == entry.process => {
            session.change(entry, entry.written, entry.before, authority)?
        }
        _ => Change::Unavailable,
    };
    match change {
        Change::Unavailable => report.pending += 1,
        Change::Applied => {
            journal.remove(&entry.key)?;
            report.restored += 1;
        }
        Change::Changed => {
            journal.remove(&entry.key)?;
            report.changed += 1;
        }
    }
    Ok(())
}

fn recover_batch<S: Session>(
    journal: &mut Journal,
    limit: usize,
    mut find_session: impl FnMut(&Entry) -> Result<Option<S>>,
) -> Result<RestoreReport> {
    let mut report = RestoreReport::default();
    let mut first_error = None;
    for _ in 0..limit.min(journal.recovery_count()) {
        let Some(entry) = journal.next_recovery() else {
            break;
        };
        let result = find_session(&entry).and_then(|session| {
            restore_session(
                journal,
                &entry,
                session.as_ref(),
                &|process| process == entry.process,
                &mut report,
            )
        });
        journal.advance_recovery();
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(report), Err)
}

#[cfg(test)]
mod tests;
