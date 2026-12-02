use crate::activation_policy::parse_mac;
use crate::desktop::emit;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::RPC_E_TOO_LATE;
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_ROW2};
use windows::Win32::System::Com::*;
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VT_EMPTY, VT_NULL};
use windows::Win32::System::Wmi::*;
use windows::core::{BSTR, PCWSTR, w};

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

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

#[derive(Default)]
struct Counts {
    adapters: u32,
    matches: u32,
}

fn wmi_counts(expected: &[u8; 6]) -> Result<Counts> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let _apartment = Apartment;
    if let Err(error) = unsafe {
        CoInitializeSecurity(
            None,
            -1,
            None,
            None,
            RPC_C_AUTHN_LEVEL_DEFAULT,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
            None,
        )
    } {
        ensure!(
            error.code() == RPC_E_TOO_LATE,
            "initialize probe COM security: {error}"
        );
    }

    let locator: IWbemLocator =
        unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)? };
    let empty = BSTR::new();
    let services = unsafe {
        locator.ConnectServer(
            &BSTR::from(r"ROOT\CIMV2"),
            &empty,
            &empty,
            &empty,
            WBEM_FLAG_CONNECT_USE_MAX_WAIT.0,
            &empty,
            None::<&IWbemContext>,
        )
    }
    .context("connect to the local CIMV2 namespace")?;
    unsafe {
        CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )?
    };
    let enumeration = unsafe {
        services.ExecQuery(
            &BSTR::from("WQL"),
            &BSTR::from("SELECT MACAddress FROM Win32_NetworkAdapter"),
            WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0),
            None::<&IWbemContext>,
        )
    }
    .context("query local network adapter addresses")?;

    let mut counts = Counts::default();
    let started = Instant::now();
    loop {
        ensure!(
            started.elapsed() < Duration::from_secs(5),
            "adapter enumeration deadline expired"
        );
        let mut row = [None];
        let mut returned = 0;
        let result = unsafe { enumeration.Next(400, &mut row, &mut returned) };
        result
            .ok()
            .context("enumerate the local network adapter provider")?;
        if returned == 1 {
            let adapter = row[0]
                .as_ref()
                .context("adapter enumeration returned an empty row")?;
            counts.adapters += 1;
            ensure!(
                counts.adapters <= 512,
                "adapter enumeration exceeded its bound"
            );
            let mut property = VARIANT::default();
            unsafe { adapter.Get(w!("MACAddress"), 0, &mut property, None, None)? };
            if let Some(address) = adapter_mac(&property)? {
                counts.matches += u32::from(&address == expected);
            }
        } else {
            ensure!(
                returned == 0,
                "adapter enumeration returned too many objects"
            );
        }
        if result.0 == WBEM_S_FALSE.0 {
            return Ok(counts);
        }
        ensure!(
            result.0 == WBEM_S_NO_ERROR.0 || result.0 == WBEM_S_TIMEDOUT.0,
            "unexpected network adapter enumeration status"
        );
        ensure!(
            returned == 1 || result.0 == WBEM_S_TIMEDOUT.0,
            "network adapter enumeration made no progress"
        );
    }
}

fn adapter_mac(property: &VARIANT) -> Result<Option<[u8; 6]>> {
    let value = unsafe { &property.Anonymous.Anonymous };
    match value.vt {
        VT_EMPTY | VT_NULL => Ok(None),
        VT_BSTR => {
            let text = unsafe { &value.Anonymous.bstrVal }.to_string();
            Ok(parse_mac(&text))
        }
        _ => bail!("local WMI adapter returned an unexpected MACAddress type"),
    }
}
