use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows::core::{PCWSTR, w};

use crate::leases::{Records, Store};
use crate::protocol::check_slot;

const FORMAT: u32 = 1;
const MAX_JOURNAL_BYTES: u64 = 65536;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Contents {
    format: u32,
    instance_id: String,
    records: Records,
}

/// The lock inode is never replaced. Only the sealed journal is atomically
/// replaced, so cooperating daemons cannot concurrently claim the same home.
pub(crate) struct Journal {
    _lock: File,
    path: PathBuf,
    entropy: Vec<u8>,
    instance_id: String,
}

impl Journal {
    pub(crate) fn open(home: &Path, instance_id: &str) -> Result<(Self, Records)> {
        fs::create_dir_all(home).context("Create Backstage home")?;
        let home = home.canonicalize().context("Resolve Backstage home")?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(home.join("display-leases.lock"))
            .context("Open Backstage per-home display lock")?;
        lock.try_lock()
            .context("Lock Backstage display leases for this home")?;

        let mut entropy = b"Backstage display lease journal\0".to_vec();
        entropy.extend(home.as_os_str().encode_wide().flat_map(u16::to_le_bytes));
        let journal = Self {
            _lock: lock,
            path: home.join("display-leases.dpapi"),
            entropy,
            instance_id: instance_id.to_owned(),
        };
        let records = journal.load()?;
        Ok((journal, records))
    }

    fn load(&self) -> Result<Records> {
        let file = match File::open(&self.path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Records::new()),
            result => result.context("Open Backstage display lease journal")?,
        };
        let mut sealed = Vec::new();
        file.take(MAX_JOURNAL_BYTES + 1).read_to_end(&mut sealed)?;
        ensure!(
            sealed.len() as u64 <= MAX_JOURNAL_BYTES,
            "Backstage display lease journal is too large"
        );
        let plain = self
            .crypt(&sealed, false)
            .context("Unseal Backstage display lease journal")?;
        let contents: Contents = serde_json::from_slice(plain.as_bytes())
            .map_err(|_| anyhow::anyhow!("Invalid Backstage display lease journal"))?;
        ensure!(
            contents.format == FORMAT,
            "Unsupported Backstage display lease journal format"
        );
        if !contents.instance_id.eq_ignore_ascii_case(&self.instance_id) {
            // An installed replacement devnode cannot own the old devnode's leases.
            return Ok(Records::new());
        }
        for (&slot, record) in &contents.records {
            check_slot(slot)?;
            record.mode.check()?;
            ensure!(
                record.session != 0 && record.lease.0 != [0; 16],
                "Invalid journaled display lease"
            );
        }
        Ok(contents.records)
    }

    fn crypt(&self, data: &[u8], seal: bool) -> Result<LocalBuffer> {
        let input = blob(data)?;
        let entropy = blob(&self.entropy)?;
        let mut output = CRYPT_INTEGER_BLOB::default();
        unsafe {
            if seal {
                CryptProtectData(
                    &input,
                    w!("Backstage display lease journal"),
                    Some(&entropy),
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )?;
            } else {
                CryptUnprotectData(
                    &input,
                    None,
                    Some(&entropy),
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )?;
            }
        }
        ensure!(
            !output.pbData.is_null() && output.cbData != 0,
            "DPAPI returned an empty buffer"
        );
        Ok(LocalBuffer(output))
    }
}

impl Store for Journal {
    fn save(&self, records: &Records) -> Result<()> {
        let plain = serde_json::to_vec(&Contents {
            format: FORMAT,
            instance_id: self.instance_id.clone(),
            records: records.clone(),
        })?;
        let sealed = self
            .crypt(&plain, true)
            .context("Seal Backstage display lease journal for the current user")?;
        let directory = self.path.parent().context("Missing journal directory")?;
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        temp.write_all(sealed.as_bytes())?;
        temp.as_file().sync_all()?;
        // tempfile reopens without delete sharing on some Windows filesystems.
        // into_temp_path closes the handle while retaining cleanup on failure.
        let mut temp = temp.into_temp_path();
        let from = path_wide(temp.as_ref());
        let to = path_wide(&self.path);
        unsafe {
            MoveFileExW(
                PCWSTR(from.as_ptr()),
                PCWSTR(to.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )?;
        }
        temp.disable_cleanup(true);
        Ok(())
    }
}

fn path_wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

// The DPAPI input blobs are read-only despite the pointer type.
fn blob(bytes: &[u8]) -> Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    })
}

struct LocalBuffer(CRYPT_INTEGER_BLOB);

impl LocalBuffer {
    fn as_bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.0.pbData, self.0.cbData as usize) }
    }
}

impl Drop for LocalBuffer {
    fn drop(&mut self) {
        // Clear the returned DPAPI buffer before releasing it to the system heap.
        for offset in 0..self.0.cbData as usize {
            unsafe { self.0.pbData.add(offset).write_volatile(0) };
        }
        let _ = unsafe { LocalFree(Some(HLOCAL(self.0.pbData.cast()))) };
    }
}

#[cfg(test)]
mod tests {
    use super::{Journal, Store, fs};
    use crate::DisplayMode;
    use crate::leases::Record;
    use crate::protocol::Lease;

    #[test]
    fn journal_reopens_atomically_and_only_for_this_home() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let instance = r"ROOT\DISPLAY\0000";
        let (journal, mut records) = Journal::open(home.path(), instance).unwrap();
        assert!(records.is_empty());
        assert!(Journal::open(home.path(), instance).is_err());

        records.insert(
            1,
            Record {
                lease: Lease([19; 16]),
                session: 3,
                mode: DisplayMode {
                    width: 1024,
                    height: 768,
                    scale_percent: 100,
                },
            },
        );
        journal.save(&records).unwrap();
        records.get_mut(&1).unwrap().lease = Lease([23; 16]);
        journal.save(&records).unwrap();
        let ciphertext = fs::read(&journal.path).unwrap();
        assert!(
            !ciphertext
                .windows(12)
                .any(|window| window == b"[23,23,23,23")
        );
        fs::copy(&journal.path, other.path().join("display-leases.dpapi")).unwrap();
        assert!(Journal::open(other.path(), instance).is_err());
        drop(journal);

        let (journal, records) = Journal::open(home.path(), instance).unwrap();
        assert_eq!(records[&1].lease.0, [23; 16]);
        drop(journal);
        let (_, records) = Journal::open(home.path(), r"ROOT\DISPLAY\0001").unwrap();
        assert!(records.is_empty());
    }
}
