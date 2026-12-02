//! Per-profile Backstage skill and hook installation.

mod files;
mod hook_config;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use files::{Change, Paths, read_regular};
use hook_config::{HookOwnership, edit_json_hook};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Agent {
    Claude,
    Codex,
    Grok,
    OpenCode,
}

#[derive(Debug)]
pub struct InstallError(String);

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for InstallError {}

type Result<T> = std::result::Result<T, InstallError>;

fn error(message: impl Into<String>) -> InstallError {
    InstallError(message.into())
}

fn path_error(path: &Path, cause: impl fmt::Display) -> InstallError {
    error(format!("{}: {cause}", path.display()))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Surface {
    Claude,
    Codex,
    GrokTerminal,
    GrokDesktop,
    OpenCode,
}

const SURFACES: [Surface; 5] = [
    Surface::Claude,
    Surface::Codex,
    Surface::GrokTerminal,
    Surface::GrokDesktop,
    Surface::OpenCode,
];

impl Surface {
    fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::GrokTerminal => "grok",
            Self::GrokDesktop => "grok-app",
            Self::OpenCode => "opencode",
        }
    }

    fn agent(self) -> Agent {
        match self {
            Self::Claude => Agent::Claude,
            Self::Codex => Agent::Codex,
            Self::GrokTerminal | Self::GrokDesktop => Agent::Grok,
            Self::OpenCode => Agent::OpenCode,
        }
    }

    fn root(self) -> &'static str {
        match self {
            Self::Claude => ".claude",
            Self::Codex => ".codex",
            Self::GrokTerminal => ".grok",
            Self::GrokDesktop => ".cursor",
            Self::OpenCode => ".config/opencode",
        }
    }

    fn skill(self) -> FileId {
        match self {
            Self::Claude => FileId::ClaudeSkill,
            Self::Codex => FileId::CodexSkill,
            Self::GrokTerminal => FileId::GrokSkill,
            Self::GrokDesktop => FileId::GrokAppSkill,
            Self::OpenCode => FileId::OpenCodeSkill,
        }
    }

    fn hook(self) -> FileId {
        match self {
            Self::Claude => FileId::ClaudeHooks,
            Self::Codex => FileId::CodexHooks,
            Self::GrokTerminal => FileId::GrokHooks,
            Self::GrokDesktop => FileId::GrokAppHooks,
            Self::OpenCode => FileId::OpenCodePlugin,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
enum FileId {
    ClaudeSkill,
    CodexSkill,
    GrokSkill,
    GrokAppSkill,
    OpenCodeSkill,
    ClaudeHooks,
    CodexHooks,
    GrokHooks,
    GrokAppHooks,
    OpenCodePlugin,
    CodexRule,
    Manifest,
}

impl FileId {
    fn relative(self) -> &'static str {
        match self {
            Self::ClaudeSkill => ".claude/skills/backstage/SKILL.md",
            Self::CodexSkill => ".codex/skills/backstage/SKILL.md",
            Self::GrokSkill => ".grok/skills/backstage/SKILL.md",
            Self::GrokAppSkill => ".cursor/skills/backstage/SKILL.md",
            Self::OpenCodeSkill => ".config/opencode/skills/backstage/SKILL.md",
            Self::ClaudeHooks => ".claude/settings.json",
            Self::CodexHooks => ".codex/hooks.json",
            Self::GrokHooks => ".grok/hooks/backstage.json",
            Self::GrokAppHooks => ".cursor/hooks.json",
            Self::OpenCodePlugin => ".config/opencode/plugins/backstage.js",
            Self::CodexRule => ".codex/rules/backstage.rules",
            Self::Manifest => "installed.json",
        }
    }

    fn hook_event(self) -> Option<&'static str> {
        match self {
            Self::ClaudeHooks | Self::CodexHooks | Self::GrokHooks => Some("PreToolUse"),
            Self::GrokAppHooks => Some("beforeShellExecution"),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Manifest {
    version: u8,
    profile: PathBuf,
    files: BTreeMap<FileId, OwnedFile>,
    directories: BTreeSet<PathBuf>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct OwnedFile {
    target: PathBuf,
    content: Ownership,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Ownership {
    Text(String),
    Hook(HookOwnership),
}

struct Edits<'a> {
    paths: &'a Paths,
    manifest: Manifest,
    changes: Vec<Change>,
}

impl Edits<'_> {
    fn add(&mut self, file: FileId, desired: Ownership) -> Result<&'static str> {
        let target = self.paths.target(file)?;
        let before = read_regular(&target)?;
        if self
            .manifest
            .files
            .iter()
            .any(|(id, owned)| *id != file && owned.target == target)
        {
            return Err(path_error(
                &target,
                "multiple agent configurations point to the same file",
            ));
        }
        let existing = self.manifest.files.get(&file);
        if existing.is_some_and(|owned| owned.target != target) {
            return Err(path_error(&target, "the installed path has changed"));
        }

        let (after, content) = match desired {
            Ownership::Text(text) => {
                if let Some(bytes) = &before
                    && !matches!(existing.map(|file| &file.content), Some(Ownership::Text(installed)) if installed.as_bytes() == bytes)
                {
                    return Err(path_error(&target, "this file is under the user's control"));
                }
                (Some(text.as_bytes().to_vec()), Ownership::Text(text))
            }
            Ownership::Hook(hook) => {
                let previous = match existing.map(|file| &file.content) {
                    Some(Ownership::Hook(previous)) => Some(previous),
                    Some(Ownership::Text(_)) => {
                        return Err(path_error(&target, "invalid hook ownership"));
                    }
                    None => None,
                };
                let (after, ownership) =
                    edit_json_hook(file, &target, before.as_deref(), previous, Some(hook))?;
                (
                    after,
                    Ownership::Hook(ownership.expect("install records hook ownership")),
                )
            }
        };

        let status = if before == after {
            "already installed"
        } else if existing.is_some() {
            "updated"
        } else {
            "added"
        };
        self.manifest.files.insert(
            file,
            OwnedFile {
                target: target.clone(),
                content,
            },
        );
        if before != after {
            self.changes.push(Change {
                file,
                target,
                before,
                after,
            });
        }
        Ok(status)
    }

    fn remove(&mut self, file: FileId) -> Result<&'static str> {
        let Some(owned) = self.manifest.files.remove(&file) else {
            return Ok("no Backstage entry recorded");
        };
        let target = self.paths.target(file)?;
        if target != owned.target {
            return Ok("preserved changed path");
        }
        let before = read_regular(&target)?;
        let Some(bytes) = before.as_deref() else {
            return Ok("already absent");
        };
        let after = match owned.content {
            Ownership::Text(text) if text.as_bytes() == bytes => None,
            Ownership::Text(_) => return Ok("preserved modified file"),
            Ownership::Hook(hook) => {
                edit_json_hook(file, &target, Some(bytes), Some(&hook), None)?.0
            }
        };
        if after == before {
            return Ok("preserved configuration");
        }
        self.changes.push(Change {
            file,
            target,
            before,
            after,
        });
        Ok("removed")
    }
}

/// Install for the selected agents, or for existing profiles when no agent is selected.
pub fn install(
    profile: &Path,
    state: &Path,
    binary: &Path,
    agents: &[Agent],
    hooks: bool,
    host_rule: bool,
) -> Result<Value> {
    if host_rule && !agents.contains(&Agent::Codex) {
        return Err(error("--host-rule requires --codex"));
    }
    let binary = binary_path(binary)?;
    let (paths, _locks) =
        Paths::open(profile, state, true)?.expect("install creates its state directory");
    let (mut edits, manifest_bytes) = paths.read_manifest()?;
    let mut report = Map::new();
    for surface in SURFACES {
        if agents.is_empty() {
            if !paths.profile.join(surface.root()).is_dir() {
                continue;
            }
        } else if !agents.contains(&surface.agent()) {
            continue;
        }
        edits.add(surface.skill(), Ownership::Text(crate::SKILL.to_owned()))?;
        let mut entry = json!({"skill": profile.join(surface.skill().relative())});
        if hooks {
            let hook = surface.hook();
            entry["hook"] = edits
                .add(hook, hook_config::configuration(surface, &binary))?
                .into();
            entry["hookFile"] = json!(profile.join(hook.relative()));
        }
        if surface == Surface::Codex && host_rule {
            let path = serde_json::to_string(&binary).expect("a string serializes to JSON");
            let rule = format!("prefix_rule(pattern = [{path}], decision = \"allow\")\n");
            edits.add(FileId::CodexRule, Ownership::Text(rule))?;
            entry["hostRule"] = json!(profile.join(FileId::CodexRule.relative()));
        }
        report.insert(surface.name().into(), entry);
    }
    if report.is_empty() {
        return Err(error(
            "no agent config directories found. Pass --claude, --codex, --grok or --opencode",
        ));
    }
    paths.commit(edits, manifest_bytes)?;

    let mut result = json!({"ok": true, "installed": report});
    if hooks {
        result["hookCommand"] = hook_config::power_shell_command(&binary, None).into();
        result["note"] = "Restart running agent sessions to load the hooks. Codex asks you to trust a new or changed hook.".into();
    } else if host_rule {
        result["note"] = "Installed the skills and the Codex host rule. Add --hooks to check commands that would open apps on your screen.".into();
    } else {
        result["note"] =
            "Skills only. Add --hooks to check commands that would open apps on your screen."
                .into();
    }
    Ok(result)
}

/// Uninstall only entries recorded for this profile and selected agents.
pub fn uninstall(profile: &Path, state: &Path, agents: &[Agent]) -> Result<Value> {
    let Some((paths, _locks)) = Paths::open(profile, state, false)? else {
        return Ok(json!({"ok": true, "uninstalled": {}}));
    };
    let (mut edits, manifest_bytes) = paths.read_manifest()?;
    let mut report = Map::new();
    for surface in SURFACES {
        if !agents.is_empty() && !agents.contains(&surface.agent()) {
            continue;
        }
        if agents.is_empty()
            && !edits.manifest.files.contains_key(&surface.skill())
            && !edits.manifest.files.contains_key(&surface.hook())
            && !(surface == Surface::Codex && edits.manifest.files.contains_key(&FileId::CodexRule))
        {
            continue;
        }
        let mut entry = json!({
            "hook": edits.remove(surface.hook())?,
            "skill": edits.remove(surface.skill())?,
        });
        if surface == Surface::Codex && edits.manifest.files.contains_key(&FileId::CodexRule) {
            entry["hostRule"] = edits.remove(FileId::CodexRule)?.into();
        }
        report.insert(surface.name().into(), entry);
    }
    paths.commit(edits, manifest_bytes)?;
    Ok(json!({"ok": true, "uninstalled": report}))
}

fn binary_path(path: &Path) -> Result<String> {
    if !path.is_absolute() {
        return Err(path_error(
            path,
            "the Backstage executable path must be absolute",
        ));
    }
    let path = path
        .to_str()
        .filter(|value| !value.chars().any(char::is_control))
        .ok_or_else(|| {
            path_error(
                path,
                "the Backstage executable path cannot be represented in an agent config",
            )
        })?;
    #[cfg(windows)]
    let path = if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(path).to_owned()
    };
    #[cfg(not(windows))]
    let path = path.to_owned();
    Ok(path)
}

#[cfg(test)]
mod tests;
