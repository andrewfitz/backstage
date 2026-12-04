#[cfg(all(windows, target_arch = "x86_64"))]
fn run() -> anyhow::Result<()> {
    use anyhow::{Context, bail, ensure};
    use backstage_driver_setup::{
        DriverMachineSetup, DriverProgress, PublishedInf, published_store_inf, stage_fresh_package,
    };
    use std::path::Path;
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let [operation, directory, values @ ..] = arguments.as_slice() else {
        bail!("expected a driver setup operation and protected machine directory")
    };
    let directory = Path::new(directory);
    ensure!(
        directory.is_absolute(),
        "machine directory must be absolute"
    );
    let setup = DriverMachineSetup::lock(directory)?;
    let get_published = |value: &std::ffi::OsStr| {
        PublishedInf::new(value.to_str().context("expected a published INF name")?)
    };
    let progress = match (operation.to_str(), values) {
        (Some("current" | "current-started"), []) => {
            let committed = setup.committed_package(operation == "current-started")?;
            println!("{}", committed.as_ref().map_or("none", PublishedInf::name));
            return Ok(());
        }
        (Some("stage"), [inf]) => {
            println!("{}", stage_fresh_package(Path::new(inf))?.name());
            return Ok(());
        }
        (Some("store-inf"), [inf]) => {
            println!("{}", published_store_inf(&get_published(inf)?)?.display());
            return Ok(());
        }
        (Some("install"), [inf]) => setup.install_or_repair(&get_published(inf)?)?,
        (Some("cancel"), [inf]) => {
            setup.cancel_failed_install(&get_published(inf)?)?;
            return Ok(());
        }
        (Some("resume"), [inf]) => setup.resume_install(&get_published(inf)?)?,
        (Some("remove"), [inf]) => setup.remove_exact(&get_published(inf)?)?,
        _ => bail!("invalid driver setup operation or arguments"),
    };
    println!(
        "{}",
        match progress {
            DriverProgress::Complete => "complete",
            DriverProgress::RebootRequired => "reboot-required",
        }
    );
    Ok(())
}

fn main() {
    #[cfg(all(windows, target_arch = "x86_64"))]
    if let Err(error) = run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        eprintln!("the local signing setup bridge requires native x64 Windows");
        std::process::exit(1);
    }
}
