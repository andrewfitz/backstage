use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Value, json};
use std::fmt;
use std::path::Path;

use super::merged::{KeyOwnership, TomlOwnership, TomlValue};
use super::{FileId, Ownership, Result, Surface, path_error};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct HookOwnership {
    matcher: Option<String>,
    entry: Value,
    created_file: bool,
    created_hooks: bool,
    created_event: bool,
    created_version: bool,
}

pub(super) fn configuration(surface: Surface, binary: &str) -> Ownership {
    let host = surface.name();
    let direct = || {
        json!({
            "type": "command", "command": binary,
            "args": ["hook", "pre-tool-use", "--json", "--host", host], "timeout": 5,
        })
    };
    let (matcher, entry) = match surface {
        Surface::Claude => (Some("Bash|PowerShell"), direct()),
        Surface::Codex => {
            let command = power_shell_command(binary, Some(host));
            (
                Some("Bash"),
                json!({
                    "type": "command", "command": command, "commandWindows": command, "timeout": 5,
                }),
            )
        }
        Surface::GrokTerminal => (Some("Bash"), direct()),
        Surface::GrokDesktop => {
            // Nonzero failure lets the shell call proceed. An empty reply with exit 0
            // would be interpreted as an invalid permission response by the desktop app.
            let command = power_shell_command(binary, Some(host)) + "; if (-not $?) { exit 1 }";
            (None, json!({"command": command, "timeout": 5}))
        }
        Surface::OpenCode => return Ownership::Text(open_code_plugin(binary)),
        // The seven agents below answer `--json --host <name>` in the form the build plan
        // (section 9) gives each: JSON on stdout, exit 0, so a PowerShell or cmd wrapper
        // can't turn a deny into a hook failure (PowerShell reports a native exit 2 as 1).
        // Matchers are the Mac's except where section 9 names the Windows shell tool
        // (Copilot `powershell`, Kiro `execute_pwsh`). Which shell each agent runs a hook
        // command through on Windows is not documented; each choice below is an assumption
        // for E12 to confirm on a Windows machine with the agent installed.
        Surface::Antigravity => {
            // Antigravity runs hooks the way Gemini CLI does: through PowerShell on Windows.
            let command = power_shell_command(binary, Some(host));
            return Ownership::JsonKey(KeyOwnership::new(json!({
                "PreToolUse": [{
                    "matcher": "^run_command$",
                    "hooks": [{"type": "command", "command": command, "timeout": 5}],
                }],
            })));
        }
        Surface::Copilot => {
            // The `powershell` field is the command Copilot runs on Windows. Copilot denies
            // the call when a hook fails, so a missing backstage.exe must step aside.
            let command = power_shell_command(binary, Some(host));
            let guard = format!(
                "if (-not (Test-Path -LiteralPath {} -PathType Leaf)) {{ exit 0 }}; {command}",
                power_shell_literal(binary)
            );
            return own_json_file(json!({
                "version": 1,
                "hooks": {"preToolUse": [{
                    "type": "command", "matcher": "powershell", "powershell": guard, "timeoutSec": 5,
                }]},
            }));
        }
        Surface::Kiro => {
            // Kiro's Windows shell tool is PowerShell (`execute_pwsh`); its hooks are assumed
            // to run there too.
            let command = power_shell_command(binary, Some(host));
            return own_json_file(json!({
                "version": "v1",
                "hooks": [{
                    "name": "backstage", "trigger": "PreToolUse", "matcher": "^execute_pwsh$",
                    "action": {"type": "command", "command": command}, "timeout": 5,
                }],
            }));
        }
        Surface::Vibe => {
            // Vibe (Python) is assumed to run the command through a shell, which on Windows
            // is cmd.exe: a quoted path, as cmd and CreateProcess read it.
            let command = quoted_command(binary, host);
            return Ownership::Toml(TomlOwnership::new(&[
                ("name", TomlValue::String("backstage")),
                ("type", TomlValue::String("pre_tool")),
                ("match", TomlValue::String("re:bash|process_start")),
                ("command", TomlValue::String(&command)),
                ("timeout", TomlValue::Integer(5)),
            ]));
        }
        // Qwen Code (a Gemini CLI fork) is assumed to run hooks through PowerShell.
        Surface::Qwen => (
            Some("^run_shell_command$"),
            json!({"type": "command", "command": power_shell_command(binary, Some(host)), "timeout": 5}),
        ),
        Surface::Kimi => {
            // Kimi Code accepts exactly these four keys in a [[hooks]] table. Like Vibe, it is
            // assumed to run the command through cmd.exe. Its Windows shell tool's name is
            // unconfirmed; the matcher is the Mac's.
            let command = quoted_command(binary, host);
            return Ownership::Toml(TomlOwnership::new(&[
                ("event", TomlValue::String("PreToolUse")),
                ("matcher", TomlValue::String("^Bash$")),
                ("command", TomlValue::String(&command)),
                ("timeout", TomlValue::Integer(5)),
            ]));
        }
        Surface::DeepSeek => unreachable!("DeepSeek Harness has no hook"),
    };
    Ownership::Hook(HookOwnership {
        matcher: matcher.map(str::to_owned),
        entry,
        created_file: false,
        created_hooks: false,
        created_event: false,
        created_version: false,
    })
}

/// A single-quoted PowerShell string literal.
fn power_shell_literal(text: &str) -> String {
    let mut literal = String::from("'");
    for ch in text.chars() {
        literal.push(ch);
        if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}') {
            literal.push(ch);
        }
    }
    literal.push('\'');
    literal
}

pub(super) fn power_shell_command(binary: &str, host: Option<&str>) -> String {
    let command = format!("& {} hook pre-tool-use", power_shell_literal(binary));
    if let Some(host) = host {
        format!("{command} --json --host {host}")
    } else {
        command
    }
}

/// The command line as cmd.exe and CreateProcess read it: the path in double quotes, which a
/// Windows path can't contain.
fn quoted_command(binary: &str, host: &str) -> String {
    format!("\"{binary}\" hook pre-tool-use --json --host {host}")
}

/// A hooks file of Backstage's own (Copilot's and Kiro's hooks folders), written whole.
fn own_json_file(document: Value) -> Ownership {
    let mut text = serde_json::to_string_pretty(&document).expect("JSON serializes");
    text.push('\n');
    Ownership::Text(text)
}

fn open_code_plugin(binary: &str) -> String {
    let binary = serde_json::to_string(binary).expect("a string serializes to JSON");
    format!(
        "// Installed by Backstage.\nimport {{ spawnSync }} from \"node:child_process\"\n\nconst BACKSTAGE = {binary}\n\n{}",
        r#"export default {
  id: "backstage-hook",
  async setup(ctx) {
    await ctx.permission.hook("evaluate", (event) => {
      if (event.action !== "shell") return
      for (const command of event.resources ?? []) {
        if (typeof command !== "string") continue
        const result = spawnSync(BACKSTAGE, ["hook", "pre-tool-use"], {
          input: JSON.stringify({ tool_name: "Bash", tool_input: { command } }),
          encoding: "utf8",
          timeout: 5000,
          windowsHide: true,
        })
        if (result.status === 2) {
          event.effect = "deny"
          event.message = result.stderr || "Use backstage launch to open this app."
          return
        }
      }
    })
  },
}
"#
    )
}

pub(super) fn edit_json_hook(
    file: FileId,
    path: &Path,
    before: Option<&[u8]>,
    previous: Option<&HookOwnership>,
    desired: Option<HookOwnership>,
) -> Result<(Option<Vec<u8>>, Option<HookOwnership>)> {
    let event = file.hook_event().expect("a JSON hook has an event name");
    let flat = file == FileId::GrokAppHooks;
    let mut root = read_object(path, before)?;
    let mut hooks = take_object(&mut root, "hooks", path)?;
    let mut entries = take_array(hooks.as_mut(), event, path)?;
    let created_hooks = hooks.is_none();
    let created_event = entries.is_none();
    let created_version = flat && !root.contains_key("version");
    let entries = entries.get_or_insert_with(Vec::new);
    validate_entries(entries, flat, path)?;

    let found = match previous {
        Some(previous) => locate(entries, previous, path)?,
        None => None,
    };

    if let Some(mut desired) = desired {
        if let Some(previous) = previous {
            desired.created_file = previous.created_file || before.is_none();
            desired.created_hooks = previous.created_hooks || created_hooks;
            desired.created_event = previous.created_event || created_event;
            desired.created_version = previous.created_version || created_version;
            if found.is_some() && desired == *previous {
                return Ok((before.map(<[u8]>::to_vec), Some(desired)));
            }
            if found.is_none() && contains_command(entries, previous) {
                return Err(path_error(path, "the recorded hook was edited"));
            }
        } else {
            desired.created_file = before.is_none();
            desired.created_hooks = created_hooks;
            desired.created_event = created_event;
            desired.created_version = created_version;
        }

        if contains_command(entries, &desired)
            && !previous.is_some_and(|p| same_command(&p.entry, &desired.entry) && found.is_some())
        {
            return Err(path_error(
                path,
                "an equivalent hook is under the user's control",
            ));
        }
        match found {
            Some((group, Some(entry))) => entries[group]["hooks"][entry] = desired.entry.clone(),
            Some((entry, None)) => entries[entry] = desired.entry.clone(),
            None => entries.push(desired.group()),
        }
        hooks
            .get_or_insert_with(Map::new)
            .insert(event.into(), Value::Array(std::mem::take(entries)));
        root.insert(
            "hooks".into(),
            Value::Object(hooks.expect("the hook event is present")),
        );
        if created_version {
            root.insert("version".into(), json!(1));
        }
        return Ok((Some(write_object(path, root, before)?), Some(desired)));
    }

    let (Some(previous), Some((group, entry))) = (previous, found) else {
        return Ok((before.map(<[u8]>::to_vec), None));
    };
    if let Some(entry) = entry {
        if entries[group] == previous.group() {
            entries.remove(group);
        } else {
            entries[group]["hooks"]
                .as_array_mut()
                .expect("validated hook group")
                .remove(entry);
        }
    } else {
        entries.remove(group);
    }
    let mut hooks = hooks.expect("a recorded hook was present");
    if !entries.is_empty() || !previous.created_event {
        hooks.insert(event.into(), Value::Array(std::mem::take(entries)));
    }
    if !hooks.is_empty() || !previous.created_hooks {
        root.insert("hooks".into(), Value::Object(hooks));
    }
    if previous.created_version
        && root.get("version") == Some(&json!(1))
        && root
            .get("hooks")
            .and_then(Value::as_object)
            .is_none_or(Map::is_empty)
    {
        root.remove("version");
    }
    let after = if previous.created_file && root.is_empty() {
        None
    } else {
        Some(write_object(path, root, before)?)
    };
    Ok((after, None))
}

impl HookOwnership {
    fn group(&self) -> Value {
        if let Some(matcher) = &self.matcher {
            json!({"matcher": matcher, "hooks": [self.entry]})
        } else {
            self.entry.clone()
        }
    }
}

fn validate_entries(entries: &[Value], flat: bool, path: &Path) -> Result<()> {
    for entry in entries {
        let valid = if flat {
            entry.is_object()
        } else {
            entry
                .get("hooks")
                .and_then(Value::as_array)
                .is_some_and(|hooks| hooks.iter().all(Value::is_object))
        };
        if !valid {
            return Err(path_error(path, "invalid hook entry"));
        }
    }
    Ok(())
}

fn locate(
    entries: &[Value],
    owned: &HookOwnership,
    path: &Path,
) -> Result<Option<(usize, Option<usize>)>> {
    let mut matches = Vec::new();
    for (group_index, group) in entries.iter().enumerate() {
        if let Some(matcher) = &owned.matcher {
            if group.get("matcher").and_then(Value::as_str) != Some(matcher) {
                continue;
            }
            if let Some(hooks) = group.get("hooks").and_then(Value::as_array) {
                matches.extend(hooks.iter().enumerate().filter_map(|(index, entry)| {
                    (*entry == owned.entry).then_some((group_index, Some(index)))
                }));
            }
        } else if *group == owned.entry {
            matches.push((group_index, None));
        }
    }
    if matches.len() > 1 {
        return Err(path_error(path, "multiple entries match the recorded hook"));
    }
    Ok(matches.pop())
}

fn contains_command(entries: &[Value], owned: &HookOwnership) -> bool {
    entries.iter().any(|group| {
        if owned.matcher.is_some() {
            group
                .get("hooks")
                .and_then(Value::as_array)
                .is_some_and(|hooks| hooks.iter().any(|hook| same_command(hook, &owned.entry)))
        } else {
            same_command(group, &owned.entry)
        }
    })
}

fn same_command(first: &Value, second: &Value) -> bool {
    first.get("command") == second.get("command") && first.get("args") == second.get("args")
}

fn take_object(
    root: &mut Map<String, Value>,
    key: &str,
    path: &Path,
) -> Result<Option<Map<String, Value>>> {
    match root.remove(key) {
        Some(Value::Object(value)) => Ok(Some(value)),
        None => Ok(None),
        _ => Err(path_error(path, format!("{key} must be an object"))),
    }
}

fn take_array(
    root: Option<&mut Map<String, Value>>,
    key: &str,
    path: &Path,
) -> Result<Option<Vec<Value>>> {
    match root.and_then(|root| root.remove(key)) {
        Some(Value::Array(value)) => Ok(Some(value)),
        None => Ok(None),
        _ => Err(path_error(path, format!("{key} must be an array"))),
    }
}

const BOM: &[u8] = b"\xef\xbb\xbf";

pub(super) fn read_object(path: &Path, bytes: Option<&[u8]>) -> Result<Map<String, Value>> {
    let Some(bytes) = bytes else {
        return Ok(Map::new());
    };
    match serde_json::from_slice::<UniqueJson>(bytes.strip_prefix(BOM).unwrap_or(bytes)) {
        Ok(UniqueJson(Value::Object(root))) => Ok(root),
        Ok(_) => Err(path_error(path, "expected a JSON object")),
        Err(cause) => Err(path_error(path, cause)),
    }
}

pub(super) fn write_object(
    path: &Path,
    root: Map<String, Value>,
    before: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if before.is_some_and(|before| before.starts_with(BOM)) {
        bytes.extend_from_slice(BOM);
    }
    serde_json::to_writer_pretty(&mut bytes, &root).map_err(|cause| path_error(path, cause))?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Refuse ambiguous JSON rather than dropping a user's duplicate setting on rewrite.
struct UniqueJson(Value);

impl<'de> Deserialize<'de> for UniqueJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Visitor;

        impl<'de> de::Visitor<'de> for Visitor {
            type Value = UniqueJson;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("JSON with unique object keys")
            }

            fn visit_bool<E: de::Error>(self, value: bool) -> std::result::Result<Self::Value, E> {
                Ok(UniqueJson(Value::from(value)))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> std::result::Result<Self::Value, E> {
                Ok(UniqueJson(Value::from(value)))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> std::result::Result<Self::Value, E> {
                Ok(UniqueJson(Value::from(value)))
            }
            fn visit_f64<E: de::Error>(self, value: f64) -> std::result::Result<Self::Value, E> {
                Ok(UniqueJson(Value::from(value)))
            }
            fn visit_str<E: de::Error>(self, value: &str) -> std::result::Result<Self::Value, E> {
                Ok(UniqueJson(Value::from(value)))
            }
            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(UniqueJson(Value::Null))
            }

            fn visit_seq<A: de::SeqAccess<'de>>(
                self,
                mut items: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut array = Vec::new();
                while let Some(UniqueJson(value)) = items.next_element()? {
                    array.push(value);
                }
                Ok(UniqueJson(Value::Array(array)))
            }

            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut items: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut map = Map::new();
                while let Some((key, UniqueJson(value))) =
                    items.next_entry::<String, UniqueJson>()?
                {
                    if map.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate object key"));
                    }
                }
                Ok(UniqueJson(Value::Object(map)))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}
