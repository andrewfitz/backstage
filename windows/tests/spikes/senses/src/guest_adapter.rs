//! Native local adapter identity query shared by the protected Windows probes.
use crate::mac_address::parse_mac;
use anyhow::{Context, Result, bail, ensure};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::RPC_E_TOO_LATE;
use windows::Win32::System::Com::*;
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VT_EMPTY, VT_NULL};
use windows::Win32::System::Wmi::*;
use windows::core::{BSTR, PCWSTR, w};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

#[derive(Default)]
pub struct Counts {
    pub adapters: u32,
    pub matches: u32,
}

pub fn wmi_counts(expected: &[u8; 6]) -> Result<Counts> {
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
