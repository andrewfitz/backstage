use crate::desktop::emit;
use crate::guest_adapter::wmi_counts;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::mpsc;
use std::time::Duration;
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_ROW2};

pub fn verify(expected: [u8; 6]) -> Result<()> {
    // The IP Helper interface table contains a different set of records from the
    // protected runner's adapter provider. Keep its counts for diagnosis.
    let ip_helper = ip_helper_counts(&expected);
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("activation-nic-proof".into())
        .spawn(move || {
            let _ = send.send(wmi_counts(&expected));
        })
        .context("start local adapter query")?;
    match receive.recv_timeout(Duration::from_secs(7)) {
        Ok(Ok(counts)) => {
            emit(json!({
                "event":"native-activation-nic-proof","provider":"ROOT\\CIMV2:Win32_NetworkAdapter",
                "adapters":counts.adapters,"matchingAdapters":counts.matches,"ipHelper":ip_helper
            }))?;
            ensure!(
                counts.matches == 1,
                "owned activation requires exactly one matching WMI guest adapter"
            );
            Ok(())
        }
        Ok(Err(error)) => {
            emit(
                json!({"event":"native-activation-nic-proof","provider":"ROOT\\CIMV2:Win32_NetworkAdapter",
                "outcome":"query-failed","ipHelper":ip_helper}),
            )?;
            Err(error).context("verify the pinned guest MAC using local WMI")
        }
        Err(error) => {
            emit(
                json!({"event":"native-activation-nic-proof","provider":"ROOT\\CIMV2:Win32_NetworkAdapter",
                "outcome":"query-incomplete","ipHelper":ip_helper}),
            )?;
            Err(error).context("local adapter proof did not finish within seven seconds")
        }
    }
}

fn ip_helper_counts(expected: &[u8; 6]) -> Value {
    let mut table = std::ptr::null_mut();
    let status = unsafe { GetIfTable2(&mut table) };
    if status.0 != 0 || table.is_null() {
        return json!({"status":status.0,"tableAvailable":false});
    }
    let mut current = BTreeSet::new();
    let mut hardware_current = BTreeSet::new();
    let mut hardware_permanent = BTreeSet::new();
    let mut raw_current = 0;
    let total = unsafe { (*table).NumEntries as usize };
    let rows: &[MIB_IF_ROW2] =
        unsafe { std::slice::from_raw_parts(std::ptr::addr_of!((*table).Table).cast(), total) };
    for row in rows {
        if row.PhysicalAddressLength != 6 {
            continue;
        }
        let luid = unsafe { row.InterfaceLuid.Value };
        // HardwareInterface is bit zero of InterfaceAndOperStatusFlags.
        let hardware = row.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
        if &row.PhysicalAddress[..6] == expected {
            raw_current += 1;
            if luid != 0 {
                current.insert(luid);
                if hardware {
                    hardware_current.insert(luid);
                }
            }
        }
        if hardware && luid != 0 && &row.PermanentPhysicalAddress[..6] == expected {
            hardware_permanent.insert(luid);
        }
    }
    unsafe { FreeMibTable(table.cast()) };
    json!({
        "interfaces":total,"matchingCurrentRows":raw_current,"matchingCurrentLuids":current.len(),
        "matchingHardwareCurrentLuids":hardware_current.len(),"matchingHardwarePermanentLuids":hardware_permanent.len()
    })
}
