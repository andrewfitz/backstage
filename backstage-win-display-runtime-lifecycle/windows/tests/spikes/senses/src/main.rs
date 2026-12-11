#[cfg(windows)]
mod activation;
#[cfg(windows)]
mod activation_nic;
#[cfg(any(windows, test))]
mod activation_policy;
#[cfg(windows)]
mod capture;
#[cfg(any(windows, test))]
mod capture_baseline;
#[cfg(any(windows, test))]
mod capture_worker;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod guest_adapter;
#[cfg(windows)]
mod input;
#[cfg(any(windows, test))]
mod mac_address;
#[cfg(windows)]
mod run;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    match run::run(std::env::args_os().skip(1).collect()) {
        Ok(code) => std::process::ExitCode::from(code),
        Err(error) => {
            eprintln!("senses-probe: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("senses-probe requires the dedicated Windows test desktop");
    std::process::exit(1);
}
