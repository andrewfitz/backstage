#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let mut args = std::env::args_os().skip(1);
    use backstage_win::MachinePathAction;
    let command = args.next().and_then(|arg| arg.into_string().ok());
    let result = match (command.as_deref(), args.next()) {
        (Some("acquire"), None) => backstage_win::acquire_install_guard(),
        (Some("register-path"), None) => {
            backstage_win::update_machine_path(MachinePathAction::Register)
        }
        (Some("remove-path"), None) => {
            backstage_win::update_machine_path(MachinePathAction::Remove)
        }
        _ => {
            eprintln!("usage: backstage-install-guard acquire|register-path|remove-path");
            return std::process::ExitCode::from(2);
        }
    };
    match result {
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
