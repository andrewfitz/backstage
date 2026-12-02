#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
    if let Err(error) = backstage_daemon::windows::run() {
        eprintln!("backstage-tray: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("backstage-tray runs on Windows");
    std::process::exit(1);
}
