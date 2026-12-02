use super::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

const PROCESS: ProcessIdentity = ProcessIdentity {
    pid: 500,
    created_at: 1000,
};

fn key() -> Key {
    Key {
        endpoint: "render endpoint".into(),
        instance: "session instance".into(),
    }
}

struct StateDirectory(PathBuf);

impl StateDirectory {
    fn new() -> Self {
        static NEXT_TEST: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "backstage-audio-test-{}-{}",
            std::process::id(),
            NEXT_TEST.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> PathBuf {
        self.0.join("mute.json")
    }

    fn open(&self) -> Journal {
        Journal::open(&self.path()).unwrap()
    }
}

impl Drop for StateDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct FakeSession {
    creator: ProcessIdentity,
    mute: Cell<bool>,
    writes: RefCell<Vec<bool>>,
    fail_write: Cell<bool>,
}

impl Default for FakeSession {
    fn default() -> Self {
        Self {
            creator: PROCESS,
            mute: Cell::default(),
            writes: RefCell::default(),
            fail_write: Cell::default(),
        }
    }
}

impl Session for FakeSession {
    fn creator(&self) -> ProcessIdentity {
        self.creator
    }

    fn current(
        &self,
        entry: &Entry,
        authority: &impl Fn(ProcessIdentity) -> bool,
    ) -> Result<Option<bool>> {
        Ok(authority(entry.process).then(|| self.mute.get()))
    }

    fn change(
        &self,
        entry: &Entry,
        expected: bool,
        value: bool,
        authority: &impl Fn(ProcessIdentity) -> bool,
    ) -> Result<Change> {
        let Some(current) = self.current(entry, authority)? else {
            return Ok(Change::Unavailable);
        };
        if current != expected {
            return Ok(Change::Changed);
        }
        self.writes.borrow_mut().push(value);
        self.mute.set(value);
        if self.fail_write.get() {
            return Err(io::Error::other("simulated failure after write").into());
        }
        Ok(Change::Applied)
    }
}

fn guard(journal: &mut Journal, session: &FakeSession) -> Result<Coverage> {
    let mut report = Coverage::default();
    guard_session(
        journal,
        session,
        key(),
        PROCESS,
        &|id| id == PROCESS,
        &mut report,
    )?;
    Ok(report)
}

fn restore(
    journal: &mut Journal,
    session: Option<&FakeSession>,
    authority: impl Fn(ProcessIdentity) -> bool,
) -> RestoreReport {
    let mut report = RestoreReport::default();
    let entry = journal.entries()[0].clone();
    restore_session(journal, &entry, session, &authority, &mut report).unwrap();
    report
}

#[test]
fn recovery_after_uncertain_mute_write_uses_durable_previous_value() {
    let directory = StateDirectory::new();
    let mut journal = directory.open();
    let session = FakeSession::default();
    session.fail_write.set(true);
    assert!(guard(&mut journal, &session).is_err());
    assert!(session.mute.get());

    drop(journal);
    session.fail_write.set(false);
    let mut journal = directory.open();
    assert_eq!(
        restore(&mut journal, Some(&session), |id| id == PROCESS).restored,
        1
    );
    assert_eq!(*session.writes.borrow(), [true, false]);
    drop(journal);
    assert!(directory.open().entries().is_empty());
}

#[test]
fn guard_and_restore_respect_user_mute_changes() {
    let directory = StateDirectory::new();
    let mut journal = directory.open();
    let session = FakeSession::default();
    session.mute.set(true);
    assert_eq!(guard(&mut journal, &session).unwrap().muted, 1);
    assert!(journal.entries().is_empty());

    session.mute.set(false);
    assert_eq!(guard(&mut journal, &session).unwrap().muted, 1);
    session.mute.set(false);
    assert_eq!(guard(&mut journal, &session).unwrap().changed, 1);
    assert_eq!(restore(&mut journal, Some(&session), |_| true).changed, 1);
    assert_eq!(*session.writes.borrow(), [true]);
    assert!(journal.entries().is_empty());
}

#[test]
fn recovery_requires_live_authority_for_the_exact_entry() {
    let directory = StateDirectory::new();
    let mut journal = directory.open();
    let session = FakeSession::default();
    guard(&mut journal, &session).unwrap();
    assert_eq!(restore(&mut journal, None, |_| true).pending, 1);
    let replacement = ProcessIdentity {
        created_at: 2000,
        ..PROCESS
    };
    assert_eq!(
        restore(&mut journal, Some(&session), |id| id == replacement).pending,
        1
    );
    assert_eq!(journal.entries()[0].process, PROCESS);
    assert_eq!(*session.writes.borrow(), [true]);
}

#[test]
fn journal_failure_prevents_mute_write() {
    let directory = StateDirectory::new();
    let mut journal = directory.open();
    std::fs::create_dir(directory.0.join("mute.json.tmp")).unwrap();
    let session = FakeSession::default();
    assert!(guard(&mut journal, &session).is_err());
    assert!(session.writes.borrow().is_empty());
    assert!(journal.entries().is_empty());
}

#[test]
fn journal_has_one_writer_and_fails_closed_on_invalid_data() {
    let directory = StateDirectory::new();
    let journal = directory.open();
    assert!(Journal::open(&directory.path()).is_err());
    drop(journal);
    std::fs::write(directory.path(), b"[invalid").unwrap();
    assert!(Journal::open(&directory.path()).is_err());
}

#[test]
fn a_stale_session_cannot_be_claimed_by_a_new_birth_of_the_same_pid() {
    let directory = StateDirectory::new();
    let mut journal = directory.open();
    let old_session = FakeSession::default();
    let replacement = ProcessIdentity {
        created_at: 2000,
        ..PROCESS
    };
    let mut coverage = Coverage::default();
    guard_session(
        &mut journal,
        &old_session,
        key(),
        replacement,
        &|id| id == replacement,
        &mut coverage,
    )
    .unwrap();
    assert_eq!(coverage, Coverage::default());
    assert!(journal.entries().is_empty());
    assert!(old_session.writes.borrow().is_empty());
}

#[test]
fn release_only_authority_can_restore_after_mutation_authority_is_revoked() {
    let directory = StateDirectory::new();
    let mut journal = directory.open();
    let session = FakeSession::default();
    guard(&mut journal, &session).unwrap();
    assert_eq!(restore(&mut journal, Some(&session), |_| false).pending, 1);

    let reused_pid_session = FakeSession {
        creator: ProcessIdentity {
            created_at: 2000,
            ..PROCESS
        },
        ..FakeSession::default()
    };
    assert_eq!(
        restore(&mut journal, Some(&reused_pid_session), |id| id == PROCESS).pending,
        1
    );
    assert!(reused_pid_session.writes.borrow().is_empty());

    assert_eq!(
        restore(&mut journal, Some(&session), |id| id == PROCESS).restored,
        1
    );
    assert_eq!(*session.writes.borrow(), [true, false]);
}

#[test]
fn unproven_journal_entries_remain_pending() {
    let directory = StateDirectory::new();
    let mut journal = directory.open();
    let session = FakeSession::default();
    session.mute.set(true);
    journal
        .insert(Entry {
            key: key(),
            process: PROCESS,
            before: false,
            written: true,
            pinned_creator: false,
        })
        .unwrap();
    assert_eq!(restore(&mut journal, Some(&session), |_| true).pending, 1);
    assert!(session.writes.borrow().is_empty());
}
