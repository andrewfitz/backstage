use std::{io, path::Path};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::state::{read_json, with_lock, write_json};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change<T> {
    pub before: T,
    pub written: T,
}

impl<T: Eq> Change<T> {
    /// Restore only a value that Backstage still owns.
    pub fn restore_value(&self, current: &T) -> Option<&T> {
        (&self.written == current && self.written != self.before).then_some(&self.before)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry<T> {
    pub key: String,
    pub change: Change<T>,
}

/// Store changes in effect order. Restoring from newest to oldest allows recovery
/// after a crash between journalling an update and applying it to a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Journal<T> {
    entries: Vec<JournalEntry<T>>,
}

impl<T> Default for Journal<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<T: Eq + Serialize + DeserializeOwned> Journal<T> {
    pub fn load(path: &Path) -> io::Result<Self> {
        Ok(read_json(path)?.unwrap_or_default())
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Record the intended write before applying it. Serialize the full operation
    /// and all recovery against other Backstage changes to the same device.
    pub fn apply(
        path: &Path,
        key: impl Into<String>,
        change: Change<T>,
        write: impl FnOnce(&T) -> io::Result<()>,
    ) -> io::Result<()> {
        if change.before == change.written {
            return Ok(());
        }
        with_lock(path, || {
            let mut journal = Self::load(path)?;
            journal.entries.push(JournalEntry {
                key: key.into(),
                change,
            });
            write_json(path, &journal)?;
            let entry = journal.entries.last().expect("change just appended");
            write(&entry.change.written)
        })
    }

    /// Recover a journal in reverse write order. A missing value means the
    /// affected object (such as a window or monitor path) is gone. Read or
    /// write errors leave the entry for a later attempt.
    pub fn restore(
        path: &Path,
        mut read: impl FnMut(&str) -> io::Result<Option<T>>,
        mut write: impl FnMut(&str, &T) -> io::Result<()>,
    ) -> io::Result<()> {
        with_lock(path, || {
            let mut journal = Self::load(path)?;
            while let Some(entry) = journal.entries.last() {
                if let Some(current) = read(&entry.key)?
                    && let Some(before) = entry.change.restore_value(&current)
                {
                    write(&entry.key, before)?;
                }
                journal.entries.pop();
                write_json(path, &journal)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn recovery_checks_the_current_value_and_preserves_user_edits() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("layout.json");
        let current = Cell::new(10);
        for (before, written) in [(10, 20), (20, 30)] {
            Journal::apply(&path, "monitor", Change { before, written }, |value| {
                current.set(*value);
                Ok(())
            })
            .unwrap();
        }
        current.set(25);
        Journal::restore(
            &path,
            |_| Ok(Some(current.get())),
            |_, value| {
                current.set(*value);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(current.get(), 25);
        assert!(Journal::<u32>::load(&path).unwrap().is_empty());
    }

    #[test]
    fn recovery_restores_earlier_change_after_interrupted_write() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("layout.json");
        let current = Cell::new(10);
        Journal::apply(
            &path,
            "monitor",
            Change {
                before: 10,
                written: 20,
            },
            |value| {
                current.set(*value);
                Ok(())
            },
        )
        .unwrap();
        assert!(
            Journal::apply(
                &path,
                "monitor",
                Change {
                    before: 20,
                    written: 30
                },
                |_| { Err(io::Error::other("interrupted write")) }
            )
            .is_err()
        );
        Journal::restore(
            &path,
            |_| Ok(Some(current.get())),
            |_, value| {
                current.set(*value);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(current.get(), 10);
    }
}
