#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("acquire")) || args.next().is_some() {
        eprintln!("usage: backstage-install-guard acquire");
        return std::process::ExitCode::from(2);
    }
    match backstage_win::acquire_install_guard() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err((code, message)) => {
            eprintln!("{message}");
            std::process::ExitCode::from(code)
        }
    }
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("the installer guard requires Windows");
    std::process::ExitCode::FAILURE
}
