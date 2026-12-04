#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn run() -> std::io::Result<()> {
    use backstage_ipc::StageActivation;
    use backstage_stage::Stage;

    let mut args = std::env::args_os().skip(1);
    let flag = args.next();
    let run = args.next();
    let Some(run) = run
        .as_deref()
        .and_then(std::ffi::OsStr::to_str)
        .filter(|_| {
            flag.as_deref() == Some(std::ffi::OsStr::new("--await-invitation"))
                && args.next().is_none()
        })
    else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "stage requires a verified child activation",
        ));
    };
    let activation = StageActivation::connect(run)?;
    Stage::run(activation, &|| false)
}

#[cfg(not(windows))]
fn run() -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "the isolated stage requires Windows",
    ))
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Backstage stage: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}
