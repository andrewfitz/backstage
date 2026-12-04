#[cfg(windows)]
mod native;

#[cfg(any(windows, test))]
mod protocol;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    native::run().into()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("Backstage Setup requires Windows.");
    std::process::ExitCode::FAILURE
}
