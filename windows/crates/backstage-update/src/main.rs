use std::env;
use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod appcast;
mod installer_version;
#[cfg(any(windows, test))]
mod sparkle_session;
#[cfg(windows)]
mod winsparkle;

const RELEASE_PUBLIC_KEY: &str = env!("BACKSTAGE_SPARKLE_PUBLIC_KEY");
const MAX_INSTALLER_BYTES: u64 = 128 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_KEY_OR_SIGNATURE_BYTES: u64 = 256;

const COMMANDS: &str = "Usage:\n  backstage-update stage <bundle-dir> <staging-dir>\n  backstage-update stage-fixture <test-public-key> <bundle-dir> <staging-dir>";
#[cfg(windows)]
const PLATFORM_USAGE: &str = "\n  backstage-update sparkle-stage <bundle-dir> <staging-dir>";
#[cfg(not(windows))]
const PLATFORM_USAGE: &str = "\nAppend x64 or arm64 to either command on this platform.";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Architecture {
    X64,
    Arm64,
}

impl fmt::Display for Architecture {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::X64 => "x64",
            Self::Arm64 => "arm64",
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    version: String,
    installers: Vec<Installer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Installer {
    architecture: Architecture,
    size: u64,
    sha256: String,
    ed_signature: String,
}

#[derive(Serialize)]
struct Staged {
    version: String,
    architecture: Architecture,
    sha256: String,
    path: String,
}

fn main() -> ExitCode {
    match run(env::args_os().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Update staging failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<OsString>) -> Result<()> {
    if args == ["--help"] {
        println!("{COMMANDS}{PLATFORM_USAGE}");
        return Ok(());
    }
    let usage = || format!("{COMMANDS}{PLATFORM_USAGE}");
    let args = args.as_slice();
    #[cfg(windows)]
    let architecture = native_architecture()?;
    #[cfg(not(windows))]
    let (architecture, args) = match args.split_last() {
        Some((architecture, args)) if architecture == "x64" => (Architecture::X64, args),
        Some((architecture, args)) if architecture == "arm64" => (Architecture::Arm64, args),
        _ => return Err(usage().into()),
    };

    #[cfg(windows)]
    if let [command, bundle, stage] = args
        && command == "sparkle-stage"
    {
        let key = VerifyingKey::from_bytes(&decode_base64(RELEASE_PUBLIC_KEY)?)?;
        let update = prepare_update(
            key,
            Path::new(bundle),
            Path::new(stage),
            architecture,
            false,
        )?;
        let staged = winsparkle::manual_stage(update, architecture)?;
        println!("{}", serde_json::to_string(&staged)?);
        return Ok(());
    }

    let (public_key, bundle, stage, fixture) = match args {
        [command, bundle, stage] if command == "stage" => {
            (RELEASE_PUBLIC_KEY.to_owned(), bundle, stage, false)
        }
        [command, key, bundle, stage] if command == "stage-fixture" => {
            let bytes = read_bounded(Path::new(key), MAX_KEY_OR_SIGNATURE_BYTES)?;
            (
                std::str::from_utf8(&bytes)?.trim().to_owned(),
                bundle,
                stage,
                true,
            )
        }
        _ => return Err(usage().into()),
    };
    let key = VerifyingKey::from_bytes(&decode_base64(&public_key)?)?;
    let update = prepare_update(
        key,
        Path::new(bundle),
        Path::new(stage),
        architecture,
        fixture,
    )?;
    let staged = update.stage(&Path::new(bundle).join(&update.name))?;
    println!("{}", serde_json::to_string(&staged)?);
    Ok(())
}

#[cfg(windows)]
fn native_architecture() -> Result<Architecture> {
    use windows_sys::Win32::System::{
        SystemInformation::{IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64},
        Threading::{GetCurrentProcess, IsWow64Process2},
    };

    let mut process_machine = 0;
    let mut native_machine = 0;
    if unsafe {
        IsWow64Process2(
            GetCurrentProcess(),
            &mut process_machine,
            &mut native_machine,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    match native_machine {
        IMAGE_FILE_MACHINE_AMD64 => Ok(Architecture::X64),
        IMAGE_FILE_MACHINE_ARM64 => Ok(Architecture::Arm64),
        _ => Err("unsupported native Windows architecture".into()),
    }
}

struct PreparedUpdate {
    key: VerifyingKey,
    installer: Installer,
    signature: Signature,
    staging_dir: PathBuf,
    name: String,
    version: String,
}

fn prepare_update(
    key: VerifyingKey,
    bundle: &Path,
    staging_dir: &Path,
    architecture: Architecture,
    fixture: bool,
) -> Result<PreparedUpdate> {
    let manifest_bytes = read_bounded(&bundle.join("manifest.json"), MAX_MANIFEST_BYTES)?;
    let manifest_sig = read_bounded(
        &bundle.join("manifest.json.sig"),
        MAX_KEY_OR_SIGNATURE_BYTES,
    )?;
    let signature =
        Signature::from_bytes(&decode_base64(std::str::from_utf8(&manifest_sig)?.trim())?);
    key.verify_strict(&manifest_bytes, &signature)
        .map_err(|_| "manifest signature is invalid")?;
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)?;

    if manifest.schema != 1 {
        return Err("unsupported update manifest schema".into());
    }
    if parse_version(&manifest.version)? <= parse_version(env!("CARGO_PKG_VERSION"))? {
        return Err("update version must be newer than the updater version".into());
    }

    // Reject ambiguous entries before opening any installer.
    let mut selected = None;
    let mut seen = Vec::new();
    for installer in manifest.installers {
        if seen.contains(&installer.architecture) {
            return Err("manifest has duplicate architecture entries".into());
        }
        seen.push(installer.architecture);
        if installer.architecture == architecture {
            selected = Some(installer);
        }
    }
    let installer = selected.ok_or("manifest has no installer for this architecture")?;
    if !(1..=MAX_INSTALLER_BYTES).contains(&installer.size) {
        return Err("manifest installer size is out of range".into());
    }
    if installer.sha256.len() != 64
        || !installer
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("manifest installer SHA-256 is invalid".into());
    }
    let appcast_bytes = read_bounded(&bundle.join("appcast-windows.xml"), appcast::MAX_BYTES)?;
    let name = format!("Backstage-{}-{architecture}.exe", manifest.version);
    appcast::check(
        &appcast_bytes,
        &manifest.version,
        architecture,
        installer.size,
        &installer.ed_signature,
        fixture.then_some(name.as_str()),
    )?;
    let signature = Signature::from_bytes(&decode_base64(&installer.ed_signature)?);
    Ok(PreparedUpdate {
        key,
        installer,
        signature,
        staging_dir: staging_dir.canonicalize()?,
        name,
        version: manifest.version,
    })
}

impl PreparedUpdate {
    fn stage(&self, source: &Path) -> Result<Staged> {
        let installer = &self.installer;
        let installer_bytes = read_bounded(source, installer.size)?;
        if installer_bytes.len() as u64 != installer.size {
            return Err("installer size does not match the manifest".into());
        }
        let digest = format!("{:x}", Sha256::digest(&installer_bytes));
        if digest != installer.sha256 {
            return Err("installer SHA-256 does not match the manifest".into());
        }
        self.key
            .verify_strict(&installer_bytes, &self.signature)
            .map_err(|_| "installer signature is invalid")?;
        validate_pe(&installer_bytes, installer.architecture, false)?;
        installer_version::require(&installer_bytes, parse_version(&self.version)?)?;

        // Publish only the bytes we verified, atomically and without replacing another file.
        let path = self.staging_dir.join(&self.name);
        let display_path = path.to_str().ok_or("staging path must be valid Unicode")?;
        let mut temporary = tempfile::NamedTempFile::new_in(&self.staging_dir)?;
        temporary.write_all(&installer_bytes)?;
        temporary.as_file().sync_all()?;
        temporary.persist_noclobber(&path)?;
        Ok(Staged {
            version: self.version.clone(),
            architecture: installer.architecture,
            sha256: digest,
            path: display_path.to_owned(),
        })
    }
}

fn read_bounded(path: &Path, max: u64) -> Result<Vec<u8>> {
    read_bounded_file(&File::open(path)?, path, max)
}

fn read_bounded_file(file: &File, path: &Path, max: u64) -> Result<Vec<u8>> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(format!("{} must be a regular file", path.display()).into());
    }
    if metadata.len() > max {
        return Err(format!("{} exceeds its size limit", path.display()).into());
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(format!("{} exceeds its size limit", path.display()).into());
    }
    Ok(bytes)
}

fn decode_base64<const N: usize>(text: &str) -> Result<[u8; N]> {
    STANDARD
        .decode(text)?
        .try_into()
        .map_err(|_| "Ed25519 key or signature has the wrong length".into())
}

fn parse_version(version: &str) -> Result<[u16; 3]> {
    let mut components = version.split('.');
    let mut parsed = [0; 3];
    for value in &mut parsed {
        let digits = components
            .next()
            .ok_or("expected a major.minor.patch version")?;
        if !digits.bytes().all(|byte| byte.is_ascii_digit())
            || (digits.starts_with('0') && digits.len() > 1)
        {
            return Err("version must use canonical decimal components".into());
        }
        *value = digits.parse()?;
    }
    if components.next().is_some() {
        return Err("expected a major.minor.patch version".into());
    }
    Ok(parsed)
}

fn validate_pe(bytes: &[u8], architecture: Architecture, dll: bool) -> Result<()> {
    if bytes.get(0..2) != Some(b"MZ") {
        return Err("installer is missing the DOS executable header".into());
    }
    let offset = bytes
        .get(0x3c..0x40)
        .ok_or("truncated DOS executable header")?;
    let offset = u32::from_le_bytes(offset.try_into()?) as usize;
    let header = bytes
        .get(offset..)
        .filter(|header| offset >= 64 && header.len() >= 26 && header.starts_with(b"PE\0\0"))
        .ok_or("installer is missing the PE header")?;
    let machine = match architecture {
        Architecture::X64 => 0x8664,
        Architecture::Arm64 => 0xaa64,
    };
    if u16::from_le_bytes(header[4..6].try_into()?) != machine {
        return Err("installer PE architecture does not match the manifest".into());
    }
    let optional_size = u16::from_le_bytes(header[20..22].try_into()?) as usize;
    let characteristics = u16::from_le_bytes(header[22..24].try_into()?);
    let expected_flags = if dll { 0x2002 } else { 0x0002 };
    if optional_size < 112
        || 24 + optional_size > header.len()
        || characteristics & 0x2002 != expected_flags
        || &header[24..26] != b"\x0b\x02"
    {
        return Err("installer is not a PE32+ executable".into());
    }
    Ok(())
}
