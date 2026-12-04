use std::path::Path;
use std::sync::{Mutex, mpsc};

use crate::{PreparedUpdate, Staged};

pub const HANDLED: i32 = 1;
pub const REJECTED: i32 = -1; // WINSPARKLE_RETURN_ERROR; zero would allow default execution.
type Outcome = std::result::Result<Staged, String>;

pub struct Session {
    pending: Mutex<Option<(PreparedUpdate, mpsc::Sender<Outcome>)>>,
}

impl Session {
    pub const fn new() -> Self {
        Self {
            pending: Mutex::new(None),
        }
    }

    pub fn begin(&self, update: PreparedUpdate) -> crate::Result<mpsc::Receiver<Outcome>> {
        let mut pending = self
            .pending
            .lock()
            .map_err(|_| "WinSparkle session is unavailable")?;
        if pending.is_some() {
            return Err("WinSparkle session is already active".into());
        }
        let (sender, receiver) = mpsc::channel();
        *pending = Some((update, sender));
        Ok(receiver)
    }

    pub fn installer(&self, path: &Path) -> i32 {
        self.finish(|update| update.stage(path).map_err(|error| error.to_string()))
    }

    pub fn error(&self, message: &'static str) -> i32 {
        self.finish(|_| Err(message.into()))
    }

    fn finish(&self, operation: impl FnOnce(PreparedUpdate) -> Outcome) -> i32 {
        // Hold the lock through verification and publication so dismissal cannot win mid-copy.
        let Ok(mut pending) = self.pending.lock() else {
            return REJECTED;
        };
        let Some((update, sender)) = pending.take() else {
            return REJECTED;
        };
        let result = operation(update);
        let status = if result.is_ok() { HANDLED } else { REJECTED };
        let _ = sender.send(result);
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Architecture, Installer};
    use ed25519_dalek::{Signer, SigningKey};
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::thread;

    fn fixture(directory: &Path) -> (PreparedUpdate, Vec<u8>) {
        let mut bytes = vec![0; 200];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&64_u32.to_le_bytes());
        bytes[64..68].copy_from_slice(b"PE\0\0");
        bytes[68..70].copy_from_slice(&0x8664_u16.to_le_bytes());
        bytes[84..86].copy_from_slice(&112_u16.to_le_bytes());
        bytes[86..88].copy_from_slice(&2_u16.to_le_bytes());
        bytes[88..90].copy_from_slice(&0x020b_u16.to_le_bytes());
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).unwrap();
        let key = SigningKey::from_bytes(&seed);
        let update = PreparedUpdate {
            key: key.verifying_key(),
            installer: Installer {
                architecture: Architecture::X64,
                size: bytes.len() as u64,
                sha256: format!("{:x}", Sha256::digest(&bytes)),
                ed_signature: String::new(),
            },
            signature: key.sign(&bytes),
            staging_dir: directory.to_owned(),
            name: "Backstage-0.2.0-x64.exe".into(),
            version: "0.2.0".into(),
        };
        (update, bytes)
    }

    #[test]
    fn takes_download_ownership_before_the_callback_returns() {
        let directory = tempfile::tempdir().unwrap();
        let (update, bytes) = fixture(directory.path());
        let path = directory.path().join("downloaded.exe");
        fs::write(&path, &bytes).unwrap();
        let session = Session::new();
        assert_eq!(session.installer(&path), REJECTED);
        let result = session.begin(update).unwrap();
        assert!(session.begin(fixture(directory.path()).0).is_err());
        thread::scope(|scope| {
            scope
                .spawn(|| {
                    assert_eq!(session.installer(&path), HANDLED);
                    // A fake WinSparkle can reclaim the file as soon as the callback returns.
                    fs::remove_file(&path).unwrap();
                    assert_eq!(session.error("dismissed afterward"), REJECTED);
                })
                .join()
                .unwrap();
        });
        let staged = result.recv().unwrap().unwrap();
        assert_eq!(fs::read(staged.path).unwrap(), bytes);
        assert_eq!(session.installer(&path), REJECTED);
    }

    #[test]
    fn never_falls_back_on_tampering_or_dismissal() {
        let directory = tempfile::tempdir().unwrap();
        let (update, mut bytes) = fixture(directory.path());
        let path = directory.path().join("downloaded.exe");
        bytes[100] ^= 1;
        fs::write(&path, &bytes).unwrap();

        let session = Session::new();
        let result = session.begin(update).unwrap();
        assert_eq!(session.installer(&path), REJECTED);
        assert!(result.recv().unwrap().err().unwrap().contains("SHA-256"));

        let result = session.begin(fixture(directory.path()).0).unwrap();
        assert_eq!(session.error("dismissed"), REJECTED);
        assert_eq!(result.recv().unwrap().err().unwrap(), "dismissed");
        assert_eq!(session.installer(&path), REJECTED);
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}
