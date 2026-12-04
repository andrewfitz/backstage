//! Shared Windows platform requirements.

#[cfg(any(windows, test))]
mod machine_launch_gate;
#[cfg(windows)]
pub use machine_launch_gate::{MachineLaunchGate, MachineLaunchGateError};

#[cfg(any(test, all(windows, feature = "wgc")))]
mod wgc;
#[cfg(all(windows, feature = "wgc"))]
pub use wgc::try_get_next_frame;

#[cfg(windows)]
mod run_entry;
#[cfg(windows)]
pub use run_entry::set_start_at_login;

#[cfg(windows)]
mod install_guard;
#[cfg(windows)]
pub use install_guard::{
    InstalledMachine, acquire_install_guard, create_setup_directory, known_folder,
    pin_installed_image, prune_empty_install, update_machine_path,
    update_machine_path_under_install_guard,
};

#[cfg(any(windows, test))]
#[path = "../../../installer/machine_path.rs"]
mod machine_path;
#[cfg(windows)]
pub use machine_path::Action as MachinePathAction;

/// Windows 11 24H2 is the oldest supported release.
pub const MINIMUM_WINDOWS_BUILD: u32 = 26_100;

pub const X64_TARGET: &str = "x86_64-pc-windows-msvc";
pub const ARM64_TARGET: &str = "aarch64-pc-windows-msvc";

/// Append one UTF-16 argument using the Windows C runtime quoting rules.
pub fn quote_argument(arg: &[u16], output: &mut Vec<u16>) {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    output.push(QUOTE);
    let mut slashes = 0;
    for &unit in arg {
        if unit == SLASH {
            slashes += 1;
            continue;
        }
        output.extend(std::iter::repeat_n(SLASH, slashes));
        if unit == QUOTE {
            output.extend(std::iter::repeat_n(SLASH, slashes + 1));
        }
        slashes = 0;
        output.push(unit);
    }
    output.extend(std::iter::repeat_n(SLASH, slashes * 2));
    output.push(QUOTE);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_backslashes_next_to_quotes_and_the_argument_end() {
        for (input, expected) in [
            ("", "\"\""),
            (r"C:\has spaces\", r#""C:\has spaces\\""#),
            (r#"a\"b"#, r#""a\\\"b""#),
        ] {
            let mut output = Vec::new();
            quote_argument(&input.encode_utf16().collect::<Vec<_>>(), &mut output);
            assert_eq!(String::from_utf16(&output).unwrap(), expected);
        }
    }
}
