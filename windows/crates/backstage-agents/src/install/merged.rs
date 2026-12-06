//! Backstage entries merged into a user's own file other than a `hooks.<event>` group:
//! Antigravity's top-level `backstage` hook, and the `[[hooks]]` table in Mistral Vibe's
//! `hooks.toml` and Kimi Code's `config.toml`. `installed.json` records exactly what was
//! added, so uninstall removes that and nothing the user wrote.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

use super::hook_config::{read_object, write_object};
use super::{FileId, Format, Result, path_error};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct KeyOwnership {
    value: Value,
    created_file: bool,
}

impl KeyOwnership {
    pub(super) fn new(value: Value) -> Self {
        Self {
            value,
            created_file: false,
        }
    }
}

/// Add, replace or remove Backstage's top-level key in a JSON object file.
pub(super) fn edit_json_key(
    file: FileId,
    path: &Path,
    before: Option<&[u8]>,
    previous: Option<&KeyOwnership>,
    desired: Option<KeyOwnership>,
) -> Result<(Option<Vec<u8>>, Option<KeyOwnership>)> {
    let Format::JsonKey(key) = file.format() else {
        unreachable!("{file:?} is not a JSON key");
    };
    let unchanged = || before.map(<[u8]>::to_vec);
    let mut root = read_object(path, before)?;
    let current = root.get(key);
    let owned = previous.is_some_and(|previous| current == Some(&previous.value));

    if let Some(mut desired) = desired {
        desired.created_file =
            previous.is_some_and(|previous| previous.created_file) || before.is_none();
        if current.is_some() && !owned {
            return Err(path_error(
                path,
                format!("a \"{key}\" entry is under the user's control"),
            ));
        }
        if owned && previous.is_some_and(|previous| previous.value == desired.value) {
            return Ok((unchanged(), Some(desired)));
        }
        // An existing key keeps its place; a new one goes last.
        root.insert(key.into(), desired.value.clone());
        return Ok((Some(write_object(path, root, before)?), Some(desired)));
    }

    let Some(previous) = previous.filter(|_| owned) else {
        return Ok((unchanged(), None));
    };
    root.shift_remove(key);
    let after = if previous.created_file && root.is_empty() {
        None
    } else {
        Some(write_object(path, root, before)?)
    };
    Ok((after, None))
}

const TOML_BEGIN: &str = "# >>> backstage hook (managed by `backstage install`) >>>";
const TOML_END: &str = "# <<< backstage hook <<<";
const BOM: &str = "\u{feff}";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct TomlOwnership {
    /// The added lines, `\n`-terminated; written with the file's own line endings.
    block: String,
    /// The line breaks added before the block to end the user's last line and leave a blank one.
    separator: String,
    created_file: bool,
}

pub(super) enum TomlValue<'a> {
    String(&'a str),
    Integer(i64),
}

impl TomlOwnership {
    /// One `[[hooks]]` table between the same marker comments the Mac writes.
    pub(super) fn new(table: &[(&str, TomlValue<'_>)]) -> Self {
        let mut block = format!("{TOML_BEGIN}\n[[hooks]]\n");
        for (key, value) in table {
            let value = match value {
                // A JSON string is a TOML basic string: the executable path has no control
                // characters (see `binary_path`), so only `"` and `\` are escaped.
                TomlValue::String(text) => {
                    serde_json::to_string(text).expect("a string serializes to JSON")
                }
                TomlValue::Integer(number) => number.to_string(),
            };
            block.push_str(&format!("{key} = {value}\n"));
        }
        block.push_str(TOML_END);
        block.push('\n');
        Self {
            block,
            separator: String::new(),
            created_file: false,
        }
    }

    fn command_line(&self) -> Option<&str> {
        self.block
            .lines()
            .find(|line| line.starts_with("command = "))
    }
}

/// Add, replace or remove Backstage's `[[hooks]]` table, editing the TOML as text so the
/// user's comments, layout and line endings are kept.
pub(super) fn edit_toml_table(
    path: &Path,
    before: Option<&[u8]>,
    previous: Option<&TomlOwnership>,
    desired: Option<TomlOwnership>,
) -> Result<(Option<Vec<u8>>, Option<TomlOwnership>)> {
    let unchanged = || before.map(<[u8]>::to_vec);
    let source = std::str::from_utf8(before.unwrap_or_default())
        .map_err(|_| path_error(path, "expected UTF-8 TOML"))?;
    let (bom, source) = match source.strip_prefix(BOM) {
        Some(rest) => (BOM, rest),
        None => ("", source),
    };
    let crlf = source.contains("\r\n");
    let render = |text: &str| {
        if crlf {
            text.replace('\n', "\r\n")
        } else {
            text.to_owned()
        }
    };

    let found = match previous {
        Some(previous) => {
            let block = render(&previous.block);
            match source.match_indices(&block).count() {
                0 => None,
                1 => {
                    let end = source.find(&block).expect("counted match");
                    let separator = render(&previous.separator);
                    let start = if source[..end].ends_with(&separator) {
                        end - separator.len()
                    } else {
                        end
                    };
                    Some((start, end + block.len()))
                }
                _ => {
                    return Err(path_error(path, "multiple entries match the recorded hook"));
                }
            }
        }
        None => None,
    };
    let rest = match found {
        Some((start, end)) => format!("{}{}", &source[..start], &source[end..]),
        None => source.to_owned(),
    };

    let Some(mut desired) = desired else {
        let (Some(previous), Some(_)) = (previous, found) else {
            return Ok((unchanged(), None));
        };
        let after = if previous.created_file && rest.trim().is_empty() {
            None
        } else {
            Some(format!("{bom}{rest}").into_bytes())
        };
        return Ok((after, None));
    };

    desired.created_file =
        previous.is_some_and(|previous| previous.created_file) || before.is_none();
    if let Some(previous) = previous
        && found.is_some()
        && previous.block == desired.block
    {
        desired.separator = previous.separator.clone();
        return Ok((unchanged(), Some(desired)));
    }
    check_toml_conflicts(path, &rest, &desired)?;
    desired.separator = separator(&rest).to_owned();
    let after = format!(
        "{bom}{rest}{}{}",
        render(&desired.separator),
        render(&desired.block)
    );
    Ok((Some(after.into_bytes()), Some(desired)))
}

/// A `[[hooks]]` table can't join an inline `hooks = [...]` or a `[hooks]` table, and the same
/// command added by the user is theirs to keep.
fn check_toml_conflicts(path: &Path, text: &str, desired: &TomlOwnership) -> Result<()> {
    let mut top_level = true;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            top_level = false;
            let header = line.trim_start_matches('[').trim_start();
            if !line.starts_with("[[")
                && (header.starts_with("hooks]") || header.starts_with("hooks."))
            {
                return Err(path_error(
                    path,
                    "has a [hooks] table; add Backstage's hook by hand or use [[hooks]] tables",
                ));
            }
        } else if top_level
            && line
                .strip_prefix("hooks")
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        {
            return Err(path_error(
                path,
                "sets hooks inline (`hooks = [...]`); add Backstage's hook by hand or use [[hooks]] tables",
            ));
        }
        if desired
            .command_line()
            .is_some_and(|command| line == command)
        {
            return Err(path_error(
                path,
                "an equivalent hook is under the user's control",
            ));
        }
    }
    Ok(())
}

/// What ends the user's last line and leaves one blank line before the added table.
fn separator(text: &str) -> &'static str {
    if text.is_empty() {
        return "";
    }
    if !text.ends_with('\n') {
        return "\n\n";
    }
    let last_line = text[..text.len() - 1].rsplit('\n').next().unwrap_or("");
    if last_line.trim().is_empty() {
        ""
    } else {
        "\n"
    }
}
