#[cfg(windows)]
mod device;
#[cfg(all(any(windows, test), feature = "e1-frames"))]
mod e1_cue_reply;
#[cfg(all(any(windows, test), feature = "e1-doctor"))]
mod e1_direct_frames;
#[cfg(all(windows, feature = "e1-doctor"))]
mod e1_doctor;
#[cfg(all(any(windows, test), feature = "e1-doctor"))]
mod e1_doctor_sample;
#[cfg(all(windows, feature = "e1-frames"))]
mod e1_frames;
#[cfg(all(windows, feature = "e3-probe"))]
mod e3;
#[cfg(all(windows, feature = "e4-signals"))]
mod e4_signals;
#[cfg(any(windows, test))]
mod production;
#[cfg(windows)]
mod root_node;
#[cfg(windows)]
mod run;
#[cfg(any(windows, test))]
mod topology;
#[cfg(windows)]
mod windows_topology;

#[cfg(windows)]
fn main() {
    if let Err(error) = run::execute() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Live display probes require native Windows.");
    std::process::exit(1);
}
