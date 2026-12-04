//! Ownership of a single native Backstage entry in the machine PATH.

#[cfg(windows)]
#[path = "machine_path_registry.rs"]
mod registry;

#[cfg(windows)]
pub use registry::update;

#[derive(Clone, Copy)]
pub enum Action {
    Register,
    Remove,
}

#[derive(Debug, PartialEq, Eq)]
struct Change {
    path: String,
    owned: bool,
}

const PROGRAM_FILES_ALIAS: &str = r"%ProgramFiles%\Backstage";

fn same_directory(entry: &str, installed: &str, expandable: bool) -> bool {
    let entry = entry.trim();
    let entry = entry
        .strip_prefix('"')
        .and_then(|entry| entry.strip_suffix('"'))
        .unwrap_or(entry);
    let normalized = entry.trim_end_matches(['\\', '/']).replace('/', r"\");
    normalized.eq_ignore_ascii_case(installed)
        || (expandable && normalized.eq_ignore_ascii_case(PROGRAM_FILES_ALIAS))
}

fn plan(
    action: Action,
    current: &str,
    installed: &str,
    expandable: bool,
    owned: bool,
) -> Result<Change, &'static str> {
    if installed.contains([';', '%', '"', '\0']) || !installed.ends_with(r"\Backstage") {
        return Err("the install directory cannot be represented as a machine PATH entry");
    }

    let mut entries: Vec<&str> = current.split(';').collect();
    let mut exact = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| **entry == installed);
    let first = exact.next().map(|(index, _)| index);
    if owned && first.is_some() && exact.next().is_some() {
        return Err("more than one exact PATH entry matches the Backstage ownership record");
    }

    if matches!(action, Action::Remove) {
        if let (true, Some(index)) = (owned, first) {
            entries.remove(index);
        }
        return Ok(Change {
            path: entries.join(";"),
            owned: false,
        });
    }
    if entries
        .iter()
        .any(|entry| same_directory(entry, installed, expandable))
    {
        return Ok(Change {
            path: current.to_owned(),
            owned: owned && first.is_some(),
        });
    }

    let path = if current.is_empty() {
        installed.to_owned()
    } else {
        format!("{current};{installed}")
    };
    if path.encode_utf16().count() >= 32_767 {
        return Err("the machine PATH is too long to add Backstage");
    }
    Ok(Change { path, owned: true })
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = r"C:\Program Files\Backstage";

    #[test]
    fn register_and_remove_preserve_original_path_text() {
        for original in ["", r"%SystemRoot%\System32", "A;;B;", ";A"] {
            let added = plan(Action::Register, original, APP, true, false).unwrap();
            assert!(added.owned);
            assert_eq!(
                plan(Action::Remove, &added.path, APP, true, true).unwrap(),
                Change {
                    path: original.into(),
                    owned: false
                }
            );
        }
    }

    #[test]
    fn never_claims_preexisting_paths() {
        for path in [
            APP,
            "\"c:/program files/backstage/\";Other",
            r"%ProgramFiles%\Backstage;",
        ] {
            let state = Change {
                path: path.into(),
                owned: false,
            };
            assert_eq!(
                plan(Action::Register, path, APP, true, false).unwrap(),
                state
            );
            assert_eq!(plan(Action::Remove, path, APP, true, false).unwrap(), state);
        }
        assert!(
            plan(Action::Register, PROGRAM_FILES_ALIAS, APP, false, false)
                .unwrap()
                .owned
        );
    }

    #[test]
    fn repair_is_idempotent_and_preserves_external_edits() {
        let path = format!("D;A;{APP};Other");
        assert_eq!(
            plan(Action::Register, &path, APP, true, true).unwrap(),
            Change {
                path: path.clone(),
                owned: true
            }
        );
        assert_eq!(
            plan(Action::Remove, &path, APP, true, true).unwrap(),
            Change {
                path: "D;A;Other".into(),
                owned: false
            }
        );

        let renamed = APP.to_ascii_lowercase();
        for action in [Action::Register, Action::Remove] {
            assert_eq!(
                plan(action, &renamed, APP, true, true).unwrap(),
                Change {
                    path: renamed.clone(),
                    owned: false
                }
            );
            assert!(plan(action, &format!("{APP};{APP}"), APP, true, true).is_err());
        }
    }
}
