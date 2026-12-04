//! The Backstage CLI-to-daemon protocol. One command per connection.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;

#[cfg(any(windows, test))]
mod stage_grant;
#[cfg(any(windows, test))]
mod stage_query;
#[cfg(windows)]
pub use stage_query::StageQueryReply;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    Cancellation, Client, Responder, Server, Shutdown, StageActivation, StageListener, StageParent,
    StagePipe, current_user_sid, daemon_task_name, process_is_elevated,
};

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// User settings forwarded independently of the launched app's environment.
/// State location and the resolved session travel outside this map.
pub const SETTINGS_ALLOWLIST: &[&str] = &[
    "BACKSTAGE_DISPLAY",
    "BACKSTAGE_DISPLAY_LINGER",
    "BACKSTAGE_EXTRA_DISPLAYS",
    "BACKSTAGE_EXTRA_DISPLAY_GRACE",
    "BACKSTAGE_HEIGHT",
    "BACKSTAGE_HOOK",
    "BACKSTAGE_IDLE_TIMEOUT",
    "BACKSTAGE_LAUNCH_DEADLINE",
    "BACKSTAGE_MODE",
    "BACKSTAGE_RESERVATION_SECONDS",
    "BACKSTAGE_SCALE",
    "BACKSTAGE_SHOW",
    "BACKSTAGE_STRAY_GRACE",
    "BACKSTAGE_SUSPEND_TIMEOUT",
    "BACKSTAGE_TRAY",
    "BACKSTAGE_WIDTH",
];

/// Explicitly named build/runtime variables. Use uppercase keys on the wire.
pub const LAUNCH_ENV_ALLOWLIST: &[&str] = &[
    "CARGO_HOME",
    "JAVA_HOME",
    "NODE_PATH",
    "PATH",
    "PYTHONPATH",
    "RUSTUP_HOME",
    "VIRTUAL_ENV",
];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub protocol: u32,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub settings: BTreeMap<String, String>,
    pub session: String,
    pub session_source: String,
    pub client_pid: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub launch_env: BTreeMap<String, String>,
}

impl Request {
    pub fn validate(&self) -> io::Result<()> {
        if self.protocol != PROTOCOL_VERSION {
            return Err(invalid_data("unsupported Backstage protocol version"));
        }
        if self.argv.first().is_none_or(String::is_empty)
            || self.argv.iter().any(|arg| arg.contains('\0'))
            || !self.cwd.is_absolute()
            || self.cwd.to_string_lossy().contains('\0')
            || self.client_pid == 0
        {
            return Err(invalid_data(
                "invalid Backstage command, directory, or client PID",
            ));
        }
        if [&self.session, &self.session_source]
            .iter()
            .any(|value| value.is_empty() || value.chars().any(char::is_control))
            || matches!(self.session.as_str(), "legacy" | "user")
        {
            return Err(invalid_data("invalid Backstage session"));
        }
        validate_env(&self.settings, SETTINGS_ALLOWLIST)?;
        if !self.launch_env.is_empty() && !matches!(self.argv[0].as_str(), "launch" | "open") {
            return Err(invalid_data("launch environment requires a launch command"));
        }
        validate_env(&self.launch_env, LAUNCH_ENV_ALLOWLIST)
    }
}

fn validate_env(env: &BTreeMap<String, String>, allowlist: &[&str]) -> io::Result<()> {
    if env
        .iter()
        .any(|(key, value)| !allowlist.contains(&key.as_str()) || value.contains('\0'))
    {
        return Err(invalid_data("invalid or unrecognized environment setting"));
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Reply {
    Stdout { data: Vec<u8> },
    Stderr { data: Vec<u8> },
    Exit { code: i32 },
}

pub fn read_frame<T: DeserializeOwned>(mut reader: impl Read) -> io::Result<T> {
    let mut prefix = [0; 4];
    reader.read_exact(&mut prefix)?;
    let length = u32::from_le_bytes(prefix) as usize;
    if !(1..=MAX_FRAME_BYTES).contains(&length) {
        return Err(invalid_data("invalid Backstage frame length"));
    }
    let mut data = vec![0; length];
    reader.read_exact(&mut data)?;
    serde_json::from_slice(&data).map_err(invalid_data)
}

pub fn write_frame<T: Serialize>(mut writer: impl Write, value: &T) -> io::Result<()> {
    writer.write_all(&encode_frame(value)?)
}

/// Encode a complete frame before any transport I/O.
pub fn encode_frame<T: Serialize>(value: &T) -> io::Result<Vec<u8>> {
    let mut frame = FrameBuffer(Vec::from([0; 4]));
    serde_json::to_writer(&mut frame, value).map_err(invalid_data)?;
    let length = (frame.0.len() - 4) as u32;
    frame.0[..4].copy_from_slice(&length.to_le_bytes());
    Ok(frame.0)
}

#[cfg(any(windows, test))]
fn encode_frame_or<T: Serialize>(value: &T, fallback: impl FnOnce() -> T) -> io::Result<Vec<u8>> {
    encode_frame(value).or_else(|_| encode_frame(&fallback()))
}

struct FrameBuffer(Vec<u8>);

impl Write for FrameBuffer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > MAX_FRAME_BYTES + 4 - self.0.len() {
            return Err(invalid_data("Backstage frame exceeds 1 MiB"));
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn invalid_data(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_preserve_binary_output_and_boundaries() {
        let mut wire = Vec::new();
        let replies = [
            Reply::Stdout {
                data: vec![0, 10, 0xff],
            },
            Reply::Exit { code: 9 },
        ];
        for reply in &replies {
            write_frame(&mut wire, reply).unwrap();
        }
        let mut input = &wire[..];
        for reply in replies {
            assert_eq!(read_frame::<Reply>(&mut input).unwrap(), reply);
        }
        assert!(input.is_empty());
    }

    #[test]
    fn rejects_invalid_lengths_and_truncated_or_invalid_json() {
        for length in [0, MAX_FRAME_BYTES as u32 + 1, u32::MAX] {
            assert_eq!(
                read_frame::<Reply>(&length.to_le_bytes()[..])
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
        assert_eq!(
            read_frame::<Reply>(&b"\x02\0\0\0{"[..]).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            read_frame::<Reply>(&b"\x02\0\0\0{}"[..])
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn sends_at_most_one_mib_and_never_writes_a_partial_oversized_frame() {
        let mut wire = Vec::new();
        let max = "x".repeat(MAX_FRAME_BYTES - 2);
        write_frame(&mut wire, &max).unwrap();
        assert_eq!(wire.len(), MAX_FRAME_BYTES + 4);
        assert_eq!(read_frame::<String>(&wire[..]).unwrap(), max);
        wire.clear();
        assert!(write_frame(&mut wire, &(max + "x")).is_err());
        assert!(wire.is_empty());
    }

    #[test]
    fn oversized_reply_uses_a_complete_fallback_frame() {
        type QueryReply = Result<String, String>;

        let overhead = serde_json::to_vec(&QueryReply::Ok(String::new()))
            .unwrap()
            .len();
        let max = "x".repeat(MAX_FRAME_BYTES - overhead);
        let exact =
            encode_frame_or(&QueryReply::Ok(max.clone()), || panic!("at the limit")).unwrap();
        assert_eq!(exact.len(), MAX_FRAME_BYTES + 4);
        assert_eq!(
            read_frame::<QueryReply>(&exact[..]).unwrap(),
            Ok(max.clone())
        );

        let fallback = || QueryReply::Err("query reply exceeds 1 MiB".into());
        let mut wire = encode_frame_or(&QueryReply::Ok(max + "x"), fallback).unwrap();
        write_frame(&mut wire, &QueryReply::Ok("next reply".into())).unwrap();
        let mut wire = &wire[..];
        assert_eq!(read_frame::<QueryReply>(&mut wire).unwrap(), fallback());
        assert_eq!(
            read_frame::<QueryReply>(&mut wire).unwrap(),
            Ok("next reply".into())
        );
        assert!(wire.is_empty());
    }

    #[test]
    fn permits_only_named_settings_and_launch_environment() {
        let mut request = Request {
            protocol: PROTOCOL_VERSION,
            argv: vec!["open".into()],
            cwd: std::env::current_dir().unwrap(),
            settings: [("BACKSTAGE_MODE".into(), "isolated".into())].into(),
            session: "codex:test".into(),
            session_source: "CODEX_THREAD_ID".into(),
            client_pid: 42,
            launch_env: [("PATH".into(), "bin".into())].into(),
        };
        assert!(request.validate().is_ok());
        request.argv[0] = "status".into();
        assert!(request.validate().is_err());
        request.launch_env.clear();
        assert!(request.validate().is_ok());
        request
            .settings
            .insert("BACKSTAGE_UNKNOWN".into(), "x".into());
        assert!(request.validate().is_err());
    }
}
