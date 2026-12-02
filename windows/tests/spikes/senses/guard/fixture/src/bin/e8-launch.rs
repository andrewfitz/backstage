#[cfg(windows)]
#[path = "../desktop.rs"]
mod desktop;
#[cfg(windows)]
mod launcher;
#[cfg(windows)]
#[path = "../protocol.rs"]
mod protocol;

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    launcher::run()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("The E8 launcher requires native Windows.");
    std::process::ExitCode::FAILURE
}
