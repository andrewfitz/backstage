#[cfg(any(windows, test))]
mod commands;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod native;
#[cfg(any(windows, test))]
mod protocol;
#[cfg(any(windows, test))]
mod test_input;

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    native::run()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("The E8 fixture requires native Windows.");
    std::process::ExitCode::FAILURE
}
