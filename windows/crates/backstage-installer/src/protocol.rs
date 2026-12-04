use std::ffi::OsStr;

pub const UNINSTALL_RECEIPT_INCOMPLETE: u8 = 27;

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Install {
        elevated: bool,
        silent: bool,
        machine_path: bool,
    },
    Uninstall {
        elevated: bool,
        silent: bool,
    },
    CleanupUser,
}

pub fn action(args: &[&OsStr]) -> Option<Action> {
    let uninstall = |options: &[&OsStr], elevated| match options {
        [] => Some(Action::Uninstall {
            elevated,
            silent: false,
        }),
        [flag] if *flag == "/VERYSILENT" => Some(Action::Uninstall {
            elevated,
            silent: true,
        }),
        _ => None,
    };
    match args {
        [operation, options @ ..] if *operation == "--uninstall-app-files" => {
            return uninstall(options, false);
        }
        [operation, options @ ..] if *operation == "__machine-uninstall" => {
            return uninstall(options, true);
        }
        _ => {}
    }
    let elevated = args.first() == Some(&OsStr::new("__machine-install"));
    let args = if elevated { &args[1..] } else { args };
    if let [operation, flags @ ..] = args
        && *operation == OsStr::new("/APPFILES=1")
    {
        let mut silent = false;
        let mut machine_path = false;
        for &flag in flags {
            if flag == "/VERYSILENT" && !silent {
                silent = true;
            } else if flag == "/MACHINEPATH=1" && !machine_path {
                machine_path = true;
            } else {
                return None;
            }
        }
        Some(Action::Install {
            elevated,
            silent,
            machine_path,
        })
    } else if !elevated && args == [OsStr::new("--cleanup-user")] {
        Some(Action::CleanupUser)
    } else {
        None
    }
}

fn log_message(line: &[u8]) -> Option<&[u8]> {
    // Inno emits a local timestamp, milliseconds and three spaces before Log's message.
    let (stamp, message) = line.split_at_checked(26)?;
    let pattern = b"0000-00-00 00:00:00.000   ";
    stamp
        .iter()
        .zip(pattern)
        .all(|(actual, expected)| {
            if *expected == b'0' {
                actual.is_ascii_digit()
            } else {
                actual == expected
            }
        })
        .then_some(message)
}

pub fn installation_exit(process_exit: u32, log: &[u8], machine_path: bool) -> u8 {
    operation_exit(process_exit, log, b"BACKSTAGE_SETUP_APPLIED", machine_path)
}

pub fn uninstallation_exit(process_exit: u32, log: &[u8]) -> u8 {
    let footer = log
        .strip_suffix(b"\n")
        .and_then(|body| body.rsplit(|byte| *byte == b'\n').next())
        .and_then(|line| log_message(line.strip_suffix(b"\r").unwrap_or(line)));
    if footer != Some(b"Log closed.") {
        return if process_exit == 0 {
            UNINSTALL_RECEIPT_INCOMPLETE
        } else {
            1
        };
    }
    operation_exit(process_exit, log, b"BACKSTAGE_UNINSTALL_APPLIED", false)
}

fn operation_exit(process_exit: u32, log: &[u8], applied_marker: &[u8], machine_path: bool) -> u8 {
    let mut guard = None;
    let mut applied = 0u32;
    let mut incomplete = false;
    for line in log.split(|b| *b == b'\n') {
        let Some(message) = log_message(line.strip_suffix(b"\r").unwrap_or(line)) else {
            continue;
        };
        if let Some(result) = message.strip_prefix(b"BACKSTAGE_SETUP_RESULT ") {
            guard = match result {
                b"0" => Some(0),
                b"20" => Some(20),
                b"23" => Some(23),
                _ => None,
            };
        } else if message == applied_marker {
            applied = applied.saturating_add(1);
            incomplete |= guard != Some(0);
        } else if message.starts_with(b"BACKSTAGE_UNINSTALL_INCOMPLETE") {
            incomplete = true;
        }
    }
    match (process_exit, guard, applied, incomplete) {
        (0, Some(0), 1, false) => 0,
        (24, Some(0), 0, false) if machine_path => 24,
        (1..=8, Some(code @ (20 | 23)), 0, false) => code,
        _ => 1,
    }
}

pub fn uninstall_diagnostic(log: &[u8]) -> Option<String> {
    let failure = log
        .split(|byte| *byte == b'\n')
        .filter_map(|line| log_message(line.strip_suffix(b"\r").unwrap_or(line)))
        .find_map(|message| message.strip_prefix(b"BACKSTAGE_UNINSTALL_INCOMPLETE "))?;
    let failure = &failure[..failure.len().min(512)];
    Some(
        String::from_utf8_lossy(failure)
            .chars()
            .filter(|character| !character.is_control())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permits_only_fixed_operations_and_modes() {
        let parse = |args: &[&str]| action(&args.iter().map(OsStr::new).collect::<Vec<_>>());
        assert_eq!(
            parse(&["/APPFILES=1", "/VERYSILENT"]),
            Some(Action::Install {
                elevated: false,
                silent: true,
                machine_path: false,
            })
        );
        assert_eq!(parse(&["--cleanup-user"]), Some(Action::CleanupUser));
        assert_eq!(
            parse(&["__machine-install", "/APPFILES=1"]),
            Some(Action::Install {
                elevated: true,
                silent: false,
                machine_path: false,
            })
        );
        assert_eq!(
            parse(&[
                "__machine-install",
                "/APPFILES=1",
                "/MACHINEPATH=1",
                "/VERYSILENT"
            ]),
            Some(Action::Install {
                elevated: true,
                silent: true,
                machine_path: true,
            })
        );
        for args in [
            vec![],
            vec!["/APPFILES=1", "/LOG=elsewhere"],
            vec!["/APPFILES=1", "/DIR=elsewhere"],
            vec!["/APPFILES=1", "/APPFILES=1"],
            vec!["/APPFILES=1", "/MACHINEPATH=0"],
            vec!["/APPFILES=1", "/MACHINEPATH=1", "/MACHINEPATH=1"],
            vec!["/APPFILES=1", "/VERYSILENT", "/VERYSILENT"],
            vec!["__machine-install", "--cleanup-user"],
        ] {
            assert_eq!(parse(&args), None);
        }
    }

    fn setup_log(markers: &[&str]) -> Vec<u8> {
        markers
            .iter()
            .map(|marker| format!("2026-12-03 20:15:48.167   {marker}\r\n"))
            .collect::<String>()
            .into_bytes()
    }

    #[test]
    fn completion_requires_both_the_process_result_and_the_expected_markers() {
        let exit = |code, log: &[u8]| installation_exit(code, log, false);
        let success = setup_log(&["BACKSTAGE_SETUP_RESULT 0", "BACKSTAGE_SETUP_APPLIED"]);
        assert_eq!(exit(0, &success), 0);
        assert_eq!(exit(1, &success), 1);
        assert_eq!(exit(24, &success), 1);
        assert_eq!(exit(0, b"BACKSTAGE_SETUP_APPLIED"), 1);
        assert_eq!(
            exit(
                0,
                &setup_log(&["BACKSTAGE_SETUP_APPLIED", "BACKSTAGE_SETUP_RESULT 0"])
            ),
            1
        );
        for (marker, expected) in [
            ("BACKSTAGE_SETUP_RESULT 20", 20),
            ("BACKSTAGE_SETUP_RESULT 23", 23),
        ] {
            let log = setup_log(&[marker]);
            assert_eq!(exit(7, &log), expected);
            assert_eq!(exit(0, &log), 1);
            assert_eq!(exit(24, &log), 1);
        }
        let partial = setup_log(&["BACKSTAGE_SETUP_RESULT 0"]);
        assert_eq!(exit(24, &partial), 1);
        assert_eq!(exit(0, &partial), 1);
        assert_eq!(installation_exit(24, &partial, true), 24);
    }

    #[test]
    fn uninstall_accepts_only_its_own_single_complete_receipt() {
        let guard = "BACKSTAGE_SETUP_RESULT 0";
        let applied = "BACKSTAGE_UNINSTALL_APPLIED";
        let closed = "Log closed.";
        assert_eq!(
            uninstallation_exit(0, &setup_log(&[guard, applied, closed])),
            0
        );
        assert_eq!(
            uninstallation_exit(0, &setup_log(&[guard, applied])),
            UNINSTALL_RECEIPT_INCOMPLETE
        );
        assert_eq!(
            uninstallation_exit(0, &setup_log(&[guard, applied, closed, "Still running"])),
            UNINSTALL_RECEIPT_INCOMPLETE
        );
        for mut markers in [
            vec![applied],
            vec![guard, "BACKSTAGE_SETUP_APPLIED"],
            vec![guard, applied, applied],
            vec![applied, guard, applied],
            vec![guard, "BACKSTAGE_UNINSTALL_INCOMPLETE PATH", applied],
        ] {
            markers.push(closed);
            assert_eq!(uninstallation_exit(0, &setup_log(&markers)), 1);
        }
        assert_eq!(
            uninstall_diagnostic(&setup_log(&[
                "BACKSTAGE_UNINSTALL_INCOMPLETE PATH remains."
            ])),
            Some("PATH remains.".into())
        );
        let parse = |args: &[&str]| action(&args.iter().map(OsStr::new).collect::<Vec<_>>());
        assert_eq!(
            parse(&["--uninstall-app-files", "/VERYSILENT"]),
            Some(Action::Uninstall {
                elevated: false,
                silent: true
            }),
        );
        assert_eq!(parse(&["--uninstall-app-files", "C:\\other.exe"]), None);
        assert_eq!(parse(&["__machine-uninstall", "/MACHINEPATH=1"]), None);
    }
}
