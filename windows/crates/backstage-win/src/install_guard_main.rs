#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let mut args = std::env::args_os().skip(1);
    use backstage_win::MachinePathAction;
    let args: Vec<_> = args.by_ref().collect();
    let parse = |index: usize| args.get(index).and_then(|argument| argument.to_str());
    let result = match (parse(0), args.len()) {
        (Some("acquire"), 1) => backstage_win::acquire_install_guard().map(|[owner, gate]| {
            println!("BACKSTAGE_LEASE {owner} {gate}");
        }),
        (Some("prune-empty-install"), 1) => backstage_win::prune_empty_install(),
        (Some("register-path" | "remove-path"), 1 | 3) => {
            let action = if parse(0) == Some("register-path") {
                MachinePathAction::Register
            } else {
                MachinePathAction::Remove
            };
            if args.len() == 1 {
                backstage_win::update_machine_path(action)
            } else if let (Some(owner), Some(gate)) = (
                parse(1).and_then(|value| value.parse().ok()),
                parse(2).and_then(|value| value.parse().ok()),
            ) {
                backstage_win::update_machine_path_under_install_guard(action, owner, gate)
            } else {
                Err((2, "invalid installer lease handles".into()))
            }
        }
        _ => {
            eprintln!(
                "usage: backstage-install-guard acquire|register-path|remove-path|prune-empty-install"
            );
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
