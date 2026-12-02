use backstage_launch::ProcessIdentity;
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::fs::{File, OpenOptions, read};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) struct Key {
    pub endpoint: String,
    pub instance: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub key: Key,
    pub process: ProcessIdentity,
    pub before: bool,
    pub written: bool,
    // Legacy entries without this proof remain pending.
    #[serde(default)]
    pub pinned_creator: bool,
}

pub(super) struct Journal {
    path: PathBuf,
    entries: Vec<Entry>,
    historical: HashSet<Key>,
    recovery: VecDeque<Key>,
    // Lock the sidecar for the entire lifetime, including atomic replacements.
    _lock: File,
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

impl Journal {
    pub fn open(path: &Path) -> io::Result<Self> {
        let path = std::path::absolute(path)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(sibling(&path, ".lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let entries: Vec<Entry> = match read(&path) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        let mut keys = HashSet::new();
        if entries.iter().any(|entry| {
            entry.before
                || !entry.written
                || entry.process.pid == 0
                || entry.process.created_at == 0
                || entry.key.endpoint.is_empty()
                || entry.key.instance.is_empty()
                || !keys.insert(entry.key.clone())
        }) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid audio mute journal",
            ));
        }
        let recovery = entries
            .iter()
            .filter(|entry| entry.pinned_creator)
            .map(|entry| entry.key.clone())
            .collect();
        Ok(Self {
            path,
            entries,
            historical: keys,
            recovery,
            _lock: lock,
        })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn contains(&self, key: &Key) -> bool {
        self.entries.iter().any(|entry| entry.key == *key)
    }

    pub fn is_historical(&self, key: &Key) -> bool {
        self.historical.contains(key)
    }

    pub fn recovery_count(&self) -> usize {
        self.recovery.len()
    }

    pub fn next_recovery(&self) -> Option<Entry> {
        let key = self.recovery.front()?;
        self.entries.iter().find(|entry| entry.key == *key).cloned()
    }

    pub fn advance_recovery(&mut self) {
        if let Some(key) = self.recovery.pop_front()
            && self.historical.contains(&key)
        {
            self.recovery.push_back(key);
        }
    }

    pub fn insert(&mut self, entry: Entry) -> io::Result<()> {
        let mut updated = self.entries.clone();
        updated.push(entry);
        self.save(updated)
    }

    pub fn remove(&mut self, key: &Key) -> io::Result<()> {
        let mut updated = self.entries.clone();
        updated.retain(|entry| entry.key != *key);
        self.save(updated)?;
        self.historical.remove(key);
        Ok(())
    }

    fn save(&mut self, entries: Vec<Entry>) -> io::Result<()> {
        let staged = sibling(&self.path, ".tmp");
        match std::fs::remove_file(&staged) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?;
        serde_json::to_writer(&mut file, &entries)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        replace(&staged, &self.path)?;
        self.entries = entries;
        Ok(())
    }
}

#[cfg(windows)]
fn replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    use windows::core::PCWSTR;

    let from: Vec<_> = from.as_os_str().encode_wide().chain([0]).collect();
    let to: Vec<_> = to.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|error| io::Error::from_raw_os_error(error.code().0 & 0xFFFF))
}

#[cfg(not(windows))]
fn replace(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::rename(from, to)
}
