//! Per-profile Backstage skill and hook installation.

mod files;
mod hook_config;
mod merged;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use files::{Change, Paths, read_regular};
use hook_config::{HookOwnership, edit_json_hook};
use merged::{KeyOwnership, TomlOwnership, edit_json_key, edit_toml_table};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Agent {
    Claude,
    Codex,
    Grok,
    OpenCode,
    Antigravity,
    Copilot,
    Kiro,
    Vibe,
    Qwen,
    Kimi,
    DeepSeek,
}

impl Agent {
    /// The `install`/`uninstall` flag that selects the agent, without its dashes.
    pub const FLAGS: [(&'static str, Agent); 11] = [
        ("claude", Agent::Claude),
        ("codex", Agent::Codex),
        ("grok", Agent::Grok),
        ("opencode", Agent::OpenCode),
        ("antigravity", Agent::Antigravity),
        ("copilot", Agent::Copilot),
        ("kiro", Agent::Kiro),
        ("vibe", Agent::Vibe),
        ("qwen", Agent::Qwen),
        ("kimi", Agent::Kimi),
        ("deepseek", Agent::DeepSeek),
    ];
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
    Antigravity,
    Copilot,
    Kiro,
    Vibe,
    Qwen,
    Kimi,
    DeepSeek,
}

const SURFACES: [Surface; 12] = [
    Surface::Claude,
    Surface::Codex,
    Surface::GrokTerminal,
    Surface::GrokDesktop,
    Surface::OpenCode,
    Surface::Antigravity,
    Surface::Copilot,
    Surface::Kiro,
    Surface::Vibe,
    Surface::Qwen,
    Surface::Kimi,
    Surface::DeepSeek,
];

impl Surface {
    fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::GrokTerminal => "grok",
            Self::GrokDesktop => "grok-app",
            Self::OpenCode => "opencode",
            Self::Antigravity => "antigravity",
            Self::Copilot => "copilot",
            Self::Kiro => "kiro",
            Self::Vibe => "vibe",
            Self::Qwen => "qwen",
            Self::Kimi => "kimi",
            Self::DeepSeek => "deepseek",
        }
    }

    fn agent(self) -> Agent {
        match self {
            Self::Claude => Agent::Claude,
            Self::Codex => Agent::Codex,
            Self::GrokTerminal | Self::GrokDesktop => Agent::Grok,
            Self::OpenCode => Agent::OpenCode,
            Self::Antigravity => Agent::Antigravity,
            Self::Copilot => Agent::Copilot,
            Self::Kiro => Agent::Kiro,
            Self::Vibe => Agent::Vibe,
            Self::Qwen => Agent::Qwen,
            Self::Kimi => Agent::Kimi,
            Self::DeepSeek => Agent::DeepSeek,
        }
    }

    /// The agent's folder under `%USERPROFILE%`. The seven agents added with the Mac's 1.5.2
    /// use their Mac home folders under the Windows profile (build plan, section 9):
    /// Antigravity `.gemini\config` (its app and `agy` CLI share it; not `.gemini`, so a Gemini
    /// CLI profile alone isn't taken for Antigravity), Kimi Code `.kimi-code` and DeepSeek
    /// Harness `.dsh`. That these agents use the same folders on Windows is an assumption
    /// until each is checked on a Windows machine (E12).
    fn root(self) -> &'static str {
        match self {
            Self::Claude => ".claude",
            Self::Codex => ".codex",
            Self::GrokTerminal => ".grok",
            Self::GrokDesktop => ".cursor",
            Self::OpenCode => ".config/opencode",
            Self::Antigravity => ".gemini/config",
            Self::Copilot => ".copilot",
            Self::Kiro => ".kiro",
            Self::Vibe => ".vibe",
            Self::Qwen => ".qwen",
            Self::Kimi => ".kimi-code",
            Self::DeepSeek => ".dsh",
        }
    }

    fn skill(self) -> FileId {
        match self {
            Self::Claude => FileId::ClaudeSkill,
            Self::Codex => FileId::CodexSkill,
            Self::GrokTerminal => FileId::GrokSkill,
            Self::GrokDesktop => FileId::GrokAppSkill,
            Self::OpenCode => FileId::OpenCodeSkill,
            Self::Antigravity => FileId::AntigravitySkill,
            Self::Copilot => FileId::CopilotSkill,
            Self::Kiro => FileId::KiroSkill,
            Self::Vibe => FileId::VibeSkill,
            Self::Qwen => FileId::QwenSkill,
            Self::Kimi => FileId::KimiSkill,
            Self::DeepSeek => FileId::DeepSeekSkill,
        }
    }

    /// DeepSeek Harness reads skills but has no hook of its own.
    fn hook(self) -> Option<FileId> {
        Some(match self {
            Self::Claude => FileId::ClaudeHooks,
            Self::Codex => FileId::CodexHooks,
            Self::GrokTerminal => FileId::GrokHooks,
            Self::GrokDesktop => FileId::GrokAppHooks,
            Self::OpenCode => FileId::OpenCodePlugin,
            Self::Antigravity => FileId::AntigravityHooks,
            Self::Copilot => FileId::CopilotHooks,
            Self::Kiro => FileId::KiroHooks,
            Self::Vibe => FileId::VibeHooks,
            Self::Qwen => FileId::QwenHooks,
            Self::Kimi => FileId::KimiConfig,
            Self::DeepSeek => return None,
        })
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
    AntigravitySkill,
    CopilotSkill,
    KiroSkill,
    VibeSkill,
    QwenSkill,
    KimiSkill,
    #[serde(rename = "deepseek-skill")]
    DeepSeekSkill,
    AntigravityHooks,
    CopilotHooks,
    KiroHooks,
    VibeHooks,
    QwenHooks,
    KimiConfig,
}

/// How Backstage owns a file: whole, or as one entry merged into the user's own file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Format {
    /// A file of Backstage's own, removed on uninstall while unchanged.
    Text,
    /// A hook group under `hooks.<event>`.
    JsonHook(&'static str),
    /// A top-level key of a JSON object.
    JsonKey(&'static str),
    /// A `[[hooks]]` table added to a TOML file.
    TomlTable,
}

impl FileId {
    fn relative(self) -> &'static str {
        match self {
            Self::ClaudeSkill => ".claude/skills/backstage/SKILL.md",
            Self::CodexSkill => ".codex/skills/backstage/SKILL.md",
            Self::GrokSkill => ".grok/skills/backstage/SKILL.md",
            Self::GrokAppSkill => ".cursor/skills/backstage/SKILL.md",
            Self::OpenCodeSkill => ".config/opencode/skills/backstage/SKILL.md",
            Self::AntigravitySkill => ".gemini/config/skills/backstage/SKILL.md",
            Self::CopilotSkill => ".copilot/skills/backstage/SKILL.md",
            Self::KiroSkill => ".kiro/skills/backstage/SKILL.md",
            Self::VibeSkill => ".vibe/skills/backstage/SKILL.md",
            Self::QwenSkill => ".qwen/skills/backstage/SKILL.md",
            Self::KimiSkill => ".kimi-code/skills/backstage/SKILL.md",
            Self::DeepSeekSkill => ".dsh/skills/backstage/SKILL.md",
            Self::ClaudeHooks => ".claude/settings.json",
            Self::CodexHooks => ".codex/hooks.json",
            Self::GrokHooks => ".grok/hooks/backstage.json",
            Self::GrokAppHooks => ".cursor/hooks.json",
            Self::OpenCodePlugin => ".config/opencode/plugins/backstage.js",
            Self::AntigravityHooks => ".gemini/config/hooks.json",
            Self::CopilotHooks => ".copilot/hooks/backstage.json",
            Self::KiroHooks => ".kiro/hooks/backstage.json",
            Self::VibeHooks => ".vibe/hooks.toml",
            Self::QwenHooks => ".qwen/settings.json",
            Self::KimiConfig => ".kimi-code/config.toml",
            Self::CodexRule => ".codex/rules/backstage.rules",
            Self::Manifest => "installed.json",
        }
    }

    fn format(self) -> Format {
        match self {
            Self::ClaudeHooks | Self::CodexHooks | Self::GrokHooks | Self::QwenHooks => {
                Format::JsonHook("PreToolUse")
            }
            Self::GrokAppHooks => Format::JsonHook("beforeShellExecution"),
            Self::AntigravityHooks => Format::JsonKey("backstage"),
            Self::VibeHooks | Self::KimiConfig => Format::TomlTable,
            _ => Format::Text,
        }
    }

    fn hook_event(self) -> Option<&'static str> {
        match self.format() {
            Format::JsonHook(event) => Some(event),
            _ => None,
        }
    }

    /// The user's own file with a Backstage entry merged in: a link to it is followed.
    fn merged(self) -> bool {
        self.format() != Format::Text
    }

    fn accepts(self, content: &Ownership) -> bool {
        matches!(
            (self.format(), content),
            (Format::Text, Ownership::Text(_))
                | (Format::JsonHook(_), Ownership::Hook(_))
                | (Format::JsonKey(_), Ownership::JsonKey(_))
                | (Format::TomlTable, Ownership::Toml(_))
        )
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
    JsonKey(KeyOwnership),
    Toml(TomlOwnership),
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

        let previous = existing.map(|file| &file.content);
        let mismatch = || path_error(&target, "invalid hook ownership");
        let (after, content) = match desired {
            Ownership::Text(text) => {
                if let Some(bytes) = &before
                    && !matches!(previous, Some(Ownership::Text(installed)) if installed.as_bytes() == bytes)
                {
                    return Err(path_error(&target, "this file is under the user's control"));
                }
                (Some(text.as_bytes().to_vec()), Ownership::Text(text))
            }
            Ownership::Hook(hook) => {
                let previous = match previous {
                    Some(Ownership::Hook(previous)) => Some(previous),
                    Some(_) => return Err(mismatch()),
                    None => None,
                };
                let (after, ownership) =
                    edit_json_hook(file, &target, before.as_deref(), previous, Some(hook))?;
                (
                    after,
                    Ownership::Hook(ownership.expect("install records hook ownership")),
                )
            }
            Ownership::JsonKey(entry) => {
                let previous = match previous {
                    Some(Ownership::JsonKey(previous)) => Some(previous),
                    Some(_) => return Err(mismatch()),
                    None => None,
                };
                let (after, ownership) =
                    edit_json_key(file, &target, before.as_deref(), previous, Some(entry))?;
                (
                    after,
                    Ownership::JsonKey(ownership.expect("install records key ownership")),
                )
            }
            Ownership::Toml(table) => {
                let previous = match previous {
                    Some(Ownership::Toml(previous)) => Some(previous),
                    Some(_) => return Err(mismatch()),
                    None => None,
                };
                let (after, ownership) =
                    edit_toml_table(&target, before.as_deref(), previous, Some(table))?;
                (
                    after,
                    Ownership::Toml(ownership.expect("install records table ownership")),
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
            Ownership::JsonKey(entry) => {
                edit_json_key(file, &target, Some(bytes), Some(&entry), None)?.0
            }
            Ownership::Toml(table) => edit_toml_table(&target, Some(bytes), Some(&table), None)?.0,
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
            if let Some(hook) = surface.hook() {
                entry["hook"] = edits
                    .add(hook, hook_config::configuration(surface, &binary))?
                    .into();
                entry["hookFile"] = json!(profile.join(hook.relative()));
            } else {
                entry["hook"] = "skill only: DeepSeek Harness has no hook of its own".into();
            }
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
            "no agent config directories found. Pass --claude, --codex, --grok, --opencode, \
             --antigravity, --copilot, --kiro, --vibe, --qwen, --kimi or --deepseek",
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
        let recorded = |file: Option<FileId>| {
            file.is_some_and(|file| edits.manifest.files.contains_key(&file))
        };
        if agents.is_empty()
            && !recorded(Some(surface.skill()))
            && !recorded(surface.hook())
            && !(surface == Surface::Codex && recorded(Some(FileId::CodexRule)))
        {
            continue;
        }
        let mut entry = json!({});
        if let Some(hook) = surface.hook() {
            entry["hook"] = edits.remove(hook)?.into();
        }
        entry["skill"] = edits.remove(surface.skill())?.into();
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
