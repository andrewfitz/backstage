//! Explicit per-home opt-in for the exact build and its sibling DLL.

use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Component, Path, PathBuf},
};

use backstage_fixture_hook::wire::Machine;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_NAME_NORMALIZED, FILE_SHARE_READ, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
};

use super::super::{LaunchError, target::is_dev_path};
use super::QualifiedBuild;

const OPT_IN_FILE: &str = "developer-hooks-v1.json";
const DLL_NAME: &str = "backstage_fixture_hook.dll";
const MAX_OPT_IN: u64 = 64 * 1024;
const MAX_IMAGE: u64 = 128 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OptIn {
    version: u32,
    builds: Vec<Build>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Build {
    project_root: PathBuf,
    executable: PathBuf,
    executable_sha256: String,
    hook_sha256: String,
}

pub(super) struct VerifiedFixture {
    pub(super) machine: Machine,
    pub(super) executable: PathBuf,
    executable_sha256: String,
    hook_sha256: String,
    // Hold the exact images without sharing write or delete access until the
    // fixture has finished. The fixture independently loads its sibling DLL.
    _executable: File,
    _dll: File,
}

impl VerifiedFixture {
    pub(super) fn qualified_build(&self) -> QualifiedBuild {
        QualifiedBuild {
            machine: self.machine,
            executable_sha256: self.executable_sha256.clone(),
            hook_sha256: self.hook_sha256.clone(),
        }
    }
}

pub(super) fn verify(
    home: &Path,
    executable: &Path,
    project_root: &Path,
) -> Result<Option<VerifiedFixture>, LaunchError> {
    let manifest = match File::open(home.join(OPT_IN_FILE)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(LaunchError::System {
                operation: "open developer hook opt-in",
                source,
            });
        }
    };
    let mut bytes = Vec::new();
    manifest
        .take(MAX_OPT_IN + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| LaunchError::System {
            operation: "read developer hook opt-in",
            source,
        })?;
    if bytes.len() as u64 > MAX_OPT_IN {
        return Err(invalid_opt_in());
    }
    let opt_in: OptIn = serde_json::from_slice(&bytes).map_err(|_| invalid_opt_in())?;
    if opt_in.version != 1 {
        return Err(invalid_opt_in());
    }
    let path_error = |source| LaunchError::System {
        operation: "resolve exact developer hook path",
        source,
    };
    let root = project_root.canonicalize().map_err(path_error)?;
    let executable = executable.canonicalize().map_err(path_error)?;
    if !root.join(".git").exists() || !is_dev_path(&executable, &root) {
        return Ok(None);
    }
    let mut builds = opt_in.builds.iter().filter(|build| {
        build.project_root.is_absolute()
            && relative_executable(&build.executable)
            && build
                .project_root
                .canonicalize()
                .is_ok_and(|project| project == root)
            && root.join(&build.executable) == executable
    });
    let Some(build) = builds.next() else {
        return Ok(None);
    };
    if builds.next().is_some()
        || !valid_digest(&build.executable_sha256)
        || !valid_digest(&build.hook_sha256)
    {
        return Err(invalid_opt_in());
    }
    let mut exe = open_artifact(&executable)?;
    let mut dll = open_artifact(&executable.with_file_name(DLL_NAME))?;
    let machine = verify_image(&mut exe, false)?;
    if verify_image(&mut dll, true)? != machine
        || !verify_digest(&mut exe, &build.executable_sha256)?
        || !verify_digest(&mut dll, &build.hook_sha256)?
    {
        return Err(LaunchError::Refused(
            "the opted-in developer hook build no longer matches its verified artifacts",
        ));
    }
    Ok(Some(VerifiedFixture {
        machine,
        executable,
        executable_sha256: build.executable_sha256.to_ascii_lowercase(),
        hook_sha256: build.hook_sha256.to_ascii_lowercase(),
        _executable: exe,
        _dll: dll,
    }))
}

fn invalid_opt_in() -> LaunchError {
    LaunchError::Refused("invalid version 1 developer hook opt-in")
}

fn relative_executable(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|segment| matches!(segment, Component::Normal(_)))
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

fn open_artifact(path: &Path) -> Result<File, LaunchError> {
    let file_error = |source| LaunchError::System {
        operation: "read exact cooperative fixture artifact",
        source,
    };
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(file_error)?;
    let mut resolved = vec![0; 32768];
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            resolved.as_mut_ptr(),
            resolved.len() as u32,
            FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
        )
    } as usize;
    if length == 0 {
        return Err(file_error(io::Error::last_os_error()));
    }
    if length >= resolved.len() || PathBuf::from(OsString::from_wide(&resolved[..length])) != path {
        return Err(LaunchError::Refused(
            "cooperative fixture artifacts must use exact canonical names",
        ));
    }
    let meta = file.metadata().map_err(file_error)?;
    if !meta.is_file() || meta.len() > MAX_IMAGE {
        return Err(LaunchError::Refused(
            "invalid cooperative fixture artifact size",
        ));
    }
    Ok(file)
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn verify_digest(file: &mut File, expected: &str) -> Result<bool, LaunchError> {
    let error = |source| LaunchError::System {
        operation: "verify cooperative fixture digest",
        source,
    };
    file.rewind().map_err(error)?;
    let mut sha = Sha256::new();
    io::copy(file, &mut sha).map_err(error)?;
    Ok(format!("{:x}", sha.finalize()).eq_ignore_ascii_case(expected))
}

fn verify_image(file: &mut (impl Read + Seek), dll: bool) -> Result<Machine, LaunchError> {
    let readable = |source| LaunchError::System {
        operation: "read cooperative fixture PE headers",
        source,
    };
    let invalid = || {
        LaunchError::Refused("the cooperative fixture requires an unsigned native PE32+ artifact")
    };
    file.rewind().map_err(readable)?;
    let mut dos = [0; 64];
    file.read_exact(&mut dos).map_err(readable)?;
    let offset = u64::from(u32::from_le_bytes(dos[60..64].try_into().unwrap()));
    if &dos[..2] != b"MZ" || offset < dos.len() as u64 {
        return Err(invalid());
    }
    file.seek(SeekFrom::Start(offset)).map_err(readable)?;
    let mut header = [0; 24];
    file.read_exact(&mut header).map_err(readable)?;
    let machine = Machine::try_from(u16::from_le_bytes(header[4..6].try_into().unwrap()))
        .map_err(|_| invalid())?;
    let optional_size = usize::from(u16::from_le_bytes(header[20..22].try_into().unwrap()));
    let flags = u16::from_le_bytes(header[22..24].try_into().unwrap());
    if &header[..4] != b"PE\0\0"
        || flags & 0x0002 == 0
        || (flags & 0x2000 != 0) != dll
        || optional_size < 112
    {
        return Err(invalid());
    }
    let mut optional = vec![0; optional_size];
    file.read_exact(&mut optional).map_err(readable)?;
    let directories = u32::from_le_bytes(optional[108..112].try_into().unwrap()) as usize;
    if optional[0..2] != 0x020b_u16.to_le_bytes()
        || directories > (optional_size - 112) / 8
        || (directories >= 5 && optional[144..152].iter().any(|&byte| byte != 0))
    {
        return Err(invalid());
    }
    Ok(machine)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn pe(machine: Machine, dll: bool) -> Vec<u8> {
        let mut bytes = vec![0; 64 + 24 + 152];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60] = 64;
        bytes[64..68].copy_from_slice(b"PE\0\0");
        bytes[68..70].copy_from_slice(&(machine as u16).to_le_bytes());
        bytes[84..86].copy_from_slice(&152_u16.to_le_bytes());
        let flags = 2_u16 | if dll { 0x2000 } else { 0 };
        bytes[86..88].copy_from_slice(&flags.to_le_bytes());
        bytes[88..90].copy_from_slice(&0x020b_u16.to_le_bytes());
        bytes[196] = 5;
        bytes
    }

    #[test]
    fn accepts_only_the_expected_unsigned_native_image_kind() {
        let mut image = pe(Machine::Arm64, true);
        assert_eq!(
            verify_image(&mut Cursor::new(&image), true).unwrap(),
            Machine::Arm64
        );
        assert!(verify_image(&mut Cursor::new(&image), false).is_err());
        assert!(verify_image(&mut Cursor::new(&image[..110]), true).is_err());
        image[232] = 1;
        assert!(verify_image(&mut Cursor::new(&image), true).is_err());
    }

    #[test]
    fn relative_executable_and_fixed_hash_are_required() {
        assert!(relative_executable(Path::new(r"target\fixture.exe")));
        assert!(!relative_executable(Path::new(r"..\fixture.exe")));
        assert!(!relative_executable(Path::new(r"C:\fixture.exe")));
        assert!(!relative_executable(Path::new("fixture.dll")));
        assert!(valid_digest(&"ab".repeat(32)));
        assert!(!valid_digest(&"a".repeat(63)));
        assert!(!valid_digest(&"é".repeat(32)));
    }
}
