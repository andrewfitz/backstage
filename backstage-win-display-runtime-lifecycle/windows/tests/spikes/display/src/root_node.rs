//! Elevated half of E2. The surrounding test stages and verifies the signed
//! package, creates the admin-controlled run directory, and retains it until
//! the device, package and test trust have all been removed.

use crate::device::{GuestPin, Session};
use anyhow::{Context, Result, ensure};
use backstage_driver_setup::{INSTANCE_ID, PublishedInf, RootDeviceSetup};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

const OWNERSHIP_FILE: &str = "ws2-root-ownership.txt";
const PENDING_FILE: &str = "ws2-root-registration-pending.txt";

fn verify_environment(guest: &GuestPin, directory: &Path) -> Result<Session> {
    guest.verify().context("Verify the root-device guest")?;
    let session = Session::read().context("Read the root-device process session")?;
    ensure!(session.elevated, "Root-device test needs elevation");
    ensure!(
        directory.is_absolute(),
        "Use the absolute protected run directory"
    );
    let metadata = fs::symlink_metadata(directory).context("Read the protected run directory")?;
    ensure!(
        metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0,
        "Use the protected run directory without a reparse point"
    );
    Ok(session)
}

pub fn preflight(guest: &GuestPin, directory: &Path) -> Result<Value> {
    let session = verify_environment(guest, directory)?;
    let state = RootDeviceSetup::read_state().context("Read the exact Backstage root inventory")?;
    let node = state.map(|node| {
        json!({
            "publishedInf": node.published_inf.as_ref().map(PublishedInf::name),
            "started": node.started,
            "problem": node.problem,
        })
    });
    Ok(json!({
        "session": session,
        "instanceId": INSTANCE_ID,
        "node": node,
        "ownershipRecordPresent": directory.join(OWNERSHIP_FILE).try_exists().context("Inspect the trial ownership record")?,
        "pendingRecordPresent": directory.join(PENDING_FILE).try_exists().context("Inspect the trial registration record")?,
    }))
}

pub fn exercise(command: &str, guest: &GuestPin, directory: &Path, inf: &str) -> Result<()> {
    verify_environment(guest, directory)?;
    let requested = PublishedInf::new(inf).context("Validate the trial OEM INF name")?;
    let setup = RootDeviceSetup::lock(directory)?;
    let marker = directory.join(OWNERSHIP_FILE);
    let pending = directory.join(PENDING_FILE);
    let expected = format!("{INSTANCE_ID}\n{}\n", requested.name());

    if command == "node-create" {
        ensure!(
            setup
                .state()
                .context("Check the root inventory before creation")?
                .is_none(),
            "Refusing an existing Backstage node"
        );
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&pending)
            .context("record pending test registration")?;
        file.write_all(expected.as_bytes())
            .context("Write the pending registration record")?;
        file.sync_all()
            .context("Flush the pending registration record")?;
        drop(file);
        let installed = setup
            .install_or_repair(&requested, None)
            .context("Install the trial root device")?;
        ensure!(
            installed.created,
            "registration ownership unconfirmed; retain the pending journal"
        );
        fs::rename(&pending, &marker).context("Promote the confirmed registration record")?;
        ensure!(
            installed.created && installed.changed && !installed.reboot_required,
            "Expected a newly installed, running root device: {installed:?}"
        );
        let repaired = setup
            .install_or_repair(&requested, Some(&requested))
            .context("Replay the trial root binding")?;
        ensure!(
            !repaired.created && !repaired.changed && !repaired.reboot_required,
            "Idempotent repair changed the tested root device: {repaired:?}"
        );
        let state = setup
            .state()
            .context("Read the installed root binding")?
            .context("installed devnode missing")?;
        ensure!(
            state.started && state.published_inf == Some(requested),
            "incorrect root binding"
        );
        println!("Root device installed, verified and repaired: {INSTANCE_ID}");
    } else {
        if !marker
            .try_exists()
            .context("Inspect the trial ownership record")?
        {
            ensure!(
                fs::read_to_string(&pending).context("Read the pending registration record")?
                    == expected
                    && setup
                        .state()
                        .context("Check the inventory for the pending registration")?
                        .is_none(),
                "registration ownership unconfirmed; retain the pending journal and inspect the node"
            );
            fs::remove_file(&pending).context("Remove the verified empty registration record")?;
            return Ok(());
        }
        ensure!(
            fs::read_to_string(&marker).context("Read the trial ownership record")? == expected,
            "test device ownership record mismatch"
        );
        ensure!(
            setup
                .remove(&requested)
                .context("Remove the owned root device")?
                != Some(true),
            "removal needs a reboot"
        );
        ensure!(
            setup
                .state()
                .context("Verify the root inventory after removal")?
                .is_none(),
            "root removal incomplete"
        );
        fs::remove_file(&marker).context("Remove the completed trial ownership record")?;
        println!("Verified removal of {INSTANCE_ID}");
    }
    Ok(())
}
