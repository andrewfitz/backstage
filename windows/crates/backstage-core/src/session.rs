use std::{collections::BTreeMap, error::Error, fmt};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const SESSION_VARIABLES: [(&str, &str); 4] = [
    ("claude", "CLAUDE_CODE_SESSION_ID"),
    ("codex", "CODEX_THREAD_ID"),
    ("grok", "GROK_SESSION_ID"),
    ("opencode", "OPENCODE_SESSION_ID"),
];
/// The Mac's `Session.knownAgents`, in its order.
const AGENTS: &[&str] = &[
    "claude",
    "codex",
    "grok",
    "agy",
    "antigravity",
    "gemini",
    "copilot",
    "kiro",
    "vibe",
    "qwen",
    "kimi",
    "dsh",
    "opencode",
    "aider",
    "amp",
    "goose",
];
const INTERPRETERS: &[&str] = &["node", "python", "bun", "deno"];
const SHELLS_AND_WRAPPERS: &[&str] = &[
    "cmd",
    "powershell",
    "pwsh",
    "wscript",
    "cscript",
    "zsh",
    "bash",
    "sh",
    "fish",
    "dash",
    "env",
    "sudo",
    "login",
    "nohup",
    "timeout",
    "xargs",
    "make",
    "gmake",
    "script",
    "tmux",
    "screen",
    "backstage",
    "herdr-zsh",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub birth: u64,
}

impl ProcessIdentity {
    pub fn is_valid(self) -> bool {
        self.pid > 0 && self.birth > 0
    }

    pub fn matches_birth(self, birth: Option<u64>) -> bool {
        self.is_valid() && Some(self.birth) == birth
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSnapshot {
    #[serde(flatten)]
    pub identity: ProcessIdentity,
    #[serde(default)]
    pub parent_pid: Option<u32>,
    pub name: String,
    #[serde(default, rename = "argv")]
    pub args: Vec<String>,
    /// Only session-related variables, if the provider could read them.
    #[serde(default, rename = "env")]
    pub environment: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub source: String,
}

impl Session {
    /// Preserve byte-exact owner matching while keeping path components safe on Windows.
    pub fn file_key(id: &str) -> String {
        let safe: String = id
            .chars()
            .take(40)
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || "._-".contains(ch) {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        // The fixed prefix also avoids Windows device names such as "CON.txt".
        let hash = Sha256::digest(id.as_bytes());
        let suffix: String = hash[..6].iter().map(|byte| format!("{byte:02x}")).collect();
        format!("session-{safe}-{suffix}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionError(String);

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for SessionError {}

/// Follow the caller's parent links against a process snapshot. A parent born at or
/// after the child could be a reused PID and ends the chain.
pub fn derive_session(
    env: &BTreeMap<String, String>,
    caller: ProcessIdentity,
    snapshot: &impl Fn(u32) -> Option<ProcessSnapshot>,
    console_shell: Option<ProcessIdentity>,
) -> Result<Session, SessionError> {
    if let Some(explicit) = explicit_session(env) {
        return explicit;
    }
    let Some(child) = snapshot(caller.pid).filter(|p| p.identity == caller && caller.is_valid())
    else {
        return derive_verified_session(env, &[], None);
    };
    let mut ancestors = Vec::new();
    let mut parent_pid = child.parent_pid;
    let mut child_birth = caller.birth;
    for _ in 0..32 {
        let Some(pid) = parent_pid else {
            break;
        };
        let Some(parent) = snapshot(pid).filter(|p| {
            p.identity.pid == pid && p.identity.is_valid() && p.identity.birth < child_birth
        }) else {
            break;
        };
        parent_pid = parent.parent_pid;
        child_birth = parent.identity.birth;
        ancestors.push(parent);
    }
    let console_shell = console_shell.filter(|shell| {
        *shell != caller
            && shell.is_valid()
            && shell.birth < caller.birth
            && snapshot(shell.pid).is_some_and(|p| p.identity == *shell)
    });
    derive_verified_session(env, &ancestors, console_shell)
}

/// Apply owner selection to a nearest-first chain of verified ancestors.
pub fn derive_verified_session(
    env: &BTreeMap<String, String>,
    ancestors: &[ProcessSnapshot],
    console_shell: Option<ProcessIdentity>,
) -> Result<Session, SessionError> {
    if let Some(explicit) = explicit_session(env) {
        return explicit;
    }
    if let Some((ancestor, kind)) = ancestors
        .iter()
        .find_map(|p| agent(p).map(|kind| (p, kind)))
    {
        if let Some((_, key)) = SESSION_VARIABLES.iter().find(|(name, _)| *name == kind)
            && let Some(id) = nonempty(env, key)
            && nonempty(&ancestor.environment, key) != Some(id)
            && (*key != "CLAUDE_CODE_SESSION_ID"
                || environment_value(env, "CLAUDE_PID")
                    .is_none_or(|pid| pid.parse() == Ok(ancestor.identity.pid)))
        {
            return Ok(named_session(format!("{kind}:{id}"), key));
        }
        return Ok(process_session(kind, ancestor.identity, "agent process"));
    }
    if let Some(shell) = console_shell.filter(|shell| shell.is_valid()) {
        return Ok(process_session("console", shell, "console session"));
    }
    if let Some((ancestor, name)) = ancestors.iter().find_map(|p| {
        let name = executable_name(&p.name);
        (!name.is_empty()
            && !name.starts_with('-')
            && !SHELLS_AND_WRAPPERS.contains(&name.as_str()))
        .then_some((p, name))
    }) {
        return Ok(process_session(&name, ancestor.identity, "parent process"));
    }
    if let Some(top) = ancestors.last() {
        return Ok(process_session("process", top.identity, "calling process"));
    }
    let mut found = SESSION_VARIABLES
        .iter()
        .filter_map(|(kind, key)| nonempty(env, key).map(|id| (*kind, *key, id)));
    if let Some((kind, key, id)) = found.next()
        && found.next().is_none()
    {
        return Ok(named_session(format!("{kind}:{id}"), key));
    }
    Err(SessionError(
        "can't work out the backstage session from the calling process. Set BACKSTAGE_SESSION=<name> on each command.".into(),
    ))
}

fn explicit_session(env: &BTreeMap<String, String>) -> Option<Result<Session, SessionError>> {
    let name = nonempty(env, "BACKSTAGE_SESSION")?;
    let error = match name {
        "legacy" => {
            Some("BACKSTAGE_SESSION=legacy is reserved for apps launched before sessions existed")
        }
        "user" => Some("BACKSTAGE_SESSION=user is reserved for apps the user sent backstage"),
        name if name.chars().any(char::is_control) => {
            Some("BACKSTAGE_SESSION must not contain control characters")
        }
        _ => None,
    };
    Some(match error {
        Some(message) => Err(SessionError(message.into())),
        None => Ok(named_session(name.into(), "BACKSTAGE_SESSION")),
    })
}

fn environment_value<'a>(env: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    env.get(key).map(String::as_str).or_else(|| {
        env.iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_str())
    })
}

fn nonempty<'a>(env: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    environment_value(env, key).filter(|value| !value.is_empty())
}

fn named_session(id: String, source: &str) -> Session {
    Session {
        id,
        source: source.into(),
    }
}

fn process_session(kind: &str, p: ProcessIdentity, source: &str) -> Session {
    named_session(format!("{kind}:{}-{}", p.pid, p.birth), source)
}

fn executable_name(name: &str) -> String {
    let name = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_owned()
}

fn agent_name(name: &str) -> Option<&'static str> {
    let name = executable_name(name);
    AGENTS.iter().copied().find(|agent| {
        name.strip_prefix(agent)
            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(['-', '.']))
    })
}

fn agent(p: &ProcessSnapshot) -> Option<&'static str> {
    let name = executable_name(&p.name);
    agent_name(&name).or_else(|| {
        if !INTERPRETERS.iter().any(|runtime| {
            name.strip_prefix(runtime)
                .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(['3', '-']))
        }) {
            return None;
        }
        p.args
            .iter()
            .skip(1)
            .take(4)
            .filter(|arg| !arg.starts_with('-'))
            .flat_map(|arg| arg.split(['/', '\\']))
            .find_map(agent_name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_parent_pid_does_not_supply_agent() {
        let caller = ProcessIdentity { pid: 10, birth: 20 };
        let snapshot = |pid| match pid {
            10 => Some(ProcessSnapshot {
                identity: caller,
                parent_pid: Some(9),
                name: "backstage.exe".into(),
                args: vec![],
                environment: BTreeMap::new(),
            }),
            9 => Some(ProcessSnapshot {
                identity: ProcessIdentity { pid: 9, birth: 30 },
                parent_pid: None,
                name: "codex.exe".into(),
                args: vec![],
                environment: BTreeMap::new(),
            }),
            _ => None,
        };
        assert!(derive_session(&BTreeMap::new(), caller, &snapshot, None).is_err());
    }

    #[test]
    fn nearest_agent_does_not_take_an_id_it_inherited() {
        let env = BTreeMap::from([("CODEX_THREAD_ID".to_owned(), "outer".to_owned())]);
        let node = ProcessSnapshot {
            identity: ProcessIdentity { pid: 9, birth: 10 },
            parent_pid: None,
            name: "node.EXE".into(),
            args: vec!["node".into(), r"C:\tools\@openai\codex\cli.js".into()],
            environment: env.clone(),
        };
        assert_eq!(
            derive_verified_session(&env, &[node], None).unwrap().id,
            "codex:9-10"
        );
    }
}
