use std::ffi::OsStr;

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Install {
        elevated: bool,
        silent: bool,
        machine_path: bool,
    },
    CleanupUser,
}

pub fn action(args: &[&OsStr]) -> Option<Action> {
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
    let mut guard = None;
    let mut applied = false;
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
            applied = false;
        } else if message == b"BACKSTAGE_SETUP_APPLIED" && guard == Some(0) {
            applied = true;
        }
    }
    match (process_exit, guard, applied) {
        (0, Some(0), true) => 0,
        (24, Some(0), false) if machine_path => 24,
        (2..=8, Some(20 | 23), false) => guard.unwrap(),
        _ => 1,
    }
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
}
