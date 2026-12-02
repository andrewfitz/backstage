//! Elevated half of E2. The surrounding test stages and verifies the signed
//! package, creates the admin-controlled run directory, and retains it until
//! the device, package and test trust have all been removed.

use crate::device::{GuestPin, Session};
use anyhow::{Context, Result, ensure};
use backstage_driver_setup::{INSTANCE_ID, PublishedInf, RootDeviceSetup};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

pub fn exercise(command: &str, guest: &GuestPin, directory: &Path, inf: &str) -> Result<()> {
    guest.verify()?;
    ensure!(
        Session::read()?.elevated,
        "Root-device test needs elevation"
    );
    ensure!(
        directory.is_absolute() && directory.is_dir(),
        "Use the protected run directory"
    );
    let requested = PublishedInf::new(inf)?;
    let setup = RootDeviceSetup::lock(directory)?;
    let marker = directory.join("ws2-root-ownership.txt");
    let pending = directory.join("ws2-root-registration-pending.txt");
    let expected = format!("{INSTANCE_ID}\n{}\n", requested.name());

    if command == "node-create" {
        ensure!(
            setup.state()?.is_none(),
            "Refusing an existing Backstage node"
        );
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&pending)
            .context("record pending test registration")?;
        file.write_all(expected.as_bytes())?;
        file.sync_all()?;
        drop(file);
        let installed = setup.install_or_repair(&requested, None)?;
        ensure!(
            installed.created,
            "registration ownership unconfirmed; retain the pending journal"
        );
        fs::rename(&pending, &marker)?;
        ensure!(
            installed.created && installed.changed && !installed.reboot_required,
            "Expected a newly installed, running root device: {installed:?}"
        );
        let repaired = setup.install_or_repair(&requested, Some(&requested))?;
        ensure!(
            !repaired.created && !repaired.changed && !repaired.reboot_required,
            "Idempotent repair changed the tested root device: {repaired:?}"
        );
        let state = setup.state()?.context("installed devnode missing")?;
        ensure!(
            state.started && state.published_inf == Some(requested),
            "incorrect root binding"
        );
        println!("Root device installed, verified and repaired: {INSTANCE_ID}");
    } else {
        if !marker.try_exists()? {
            ensure!(
                fs::read_to_string(&pending)? == expected && setup.state()?.is_none(),
                "registration ownership unconfirmed; retain the pending journal and inspect the node"
            );
            fs::remove_file(&pending)?;
            return Ok(());
        }
        ensure!(
            fs::read_to_string(&marker)? == expected,
            "test device ownership record mismatch"
        );
        ensure!(
            setup.remove(&requested)? != Some(true),
            "removal needs a reboot"
        );
        ensure!(setup.state()?.is_none(), "root removal incomplete");
        fs::remove_file(&marker)?;
        println!("Verified removal of {INSTANCE_ID}");
    }
    Ok(())
}
