#[cfg(not(windows))]
use crate::classifier::Shell;
use crate::classifier::{Executable, classify};
#[cfg(not(windows))]
use std::path::Path;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::Resolver;

#[cfg(not(windows))]
pub(crate) struct Resolver;

#[cfg(not(windows))]
impl Resolver {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn resolve(
        &self,
        _word: &str,
        _shell: Shell,
        _cwd: Option<&Path>,
    ) -> Option<Executable> {
        None
    }
}

pub fn classify_native(command: &str) -> Option<String> {
    let resolver = Resolver::new();
    classify(command, None, &|word, shell| {
        resolver.resolve(word, shell, None)
    })
}

#[cfg(any(windows, test))]
fn pe_subsystem(mut input: impl std::io::Read + std::io::Seek) -> Option<Executable> {
    use std::io::SeekFrom;

    const EXECUTABLE_IMAGE: u16 = 0x0002;
    const DLL: u16 = 0x2000;
    const SUBSYSTEM_OFFSET: usize = 24 + 68;

    let mut dos = [0; 64];
    input.read_exact(&mut dos).ok()?;
    if !dos.starts_with(b"MZ") {
        return None;
    }
    let offset = u32::from_le_bytes(dos[60..64].try_into().ok()?);
    if offset < dos.len() as u32 {
        return None;
    }
    input.seek(SeekFrom::Start(u64::from(offset))).ok()?;
    let mut header = [0; SUBSYSTEM_OFFSET + 2];
    input.read_exact(&mut header).ok()?;
    let word = |start| u16::from_le_bytes([header[start], header[start + 1]]);
    if !header.starts_with(b"PE\0\0")
        || word(20) < 70
        || word(22) & (EXECUTABLE_IMAGE | DLL) != EXECUTABLE_IMAGE
        || !matches!(word(24), 0x10b | 0x20b)
    {
        return None;
    }
    match word(SUBSYSTEM_OFFSET) {
        2 => Some(Executable::Gui),
        3 => Some(Executable::Console),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    pub(super) fn pe(magic: u16, subsystem: u16) -> Vec<u8> {
        let mut bytes = vec![0; 512];
        bytes[0..2].copy_from_slice(b"MZ");
        bytes[60..64].copy_from_slice(&128_u32.to_le_bytes());
        bytes[128..132].copy_from_slice(b"PE\0\0");
        bytes[148..150].copy_from_slice(&240_u16.to_le_bytes());
        bytes[150..152].copy_from_slice(&2_u16.to_le_bytes());
        bytes[152..154].copy_from_slice(&magic.to_le_bytes());
        bytes[220..222].copy_from_slice(&subsystem.to_le_bytes());
        bytes
    }

    #[test]
    fn pe_classifies_executables_for_pe32_and_pe32_plus() {
        for magic in [0x10b, 0x20b] {
            assert_eq!(
                pe_subsystem(Cursor::new(pe(magic, 2))),
                Some(Executable::Gui)
            );
            assert_eq!(
                pe_subsystem(Cursor::new(pe(magic, 3))),
                Some(Executable::Console)
            );
            assert_eq!(pe_subsystem(Cursor::new(pe(magic, 1))), None);
        }
    }

    #[test]
    fn pe_rejects_truncated_invalid_and_dll_headers() {
        let mut bytes = pe(0x20b, 2);
        assert_eq!(pe_subsystem(Cursor::new(&bytes[..221])), None);
        bytes[150..152].copy_from_slice(&0x2002_u16.to_le_bytes());
        assert_eq!(pe_subsystem(Cursor::new(&bytes)), None);
        bytes[60..64].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(pe_subsystem(Cursor::new(&bytes)), None);
        assert_eq!(pe_subsystem(Cursor::new(pe(0x107, 2))), None);
    }
}
