//! Verify externally provisioned E11 guest pins before launching a tone fixture.
use crate::Result;
use std::sync::mpsc;
use std::time::Duration;
use windows::Win32::System::{
    Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW},
    SystemInformation::{
        IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_UNKNOWN,
    },
    Threading::{GetCurrentProcess, IsWow64Process2},
    WindowsProgramming::GetComputerNameW,
};
use windows::core::{GUID, PWSTR, w};

fn guid(value: &str) -> Result<GUID> {
    let value = value
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))
        .unwrap_or(value);
    if value.len() != 36 || !value.is_ascii() {
        return Err("expected a guest MachineGuid".into());
    }
    let guid = GUID::try_from(value)?;
    if guid == GUID::zeroed() {
        return Err("a nil GUID cannot pin the guest".into());
    }
    Ok(guid)
}

pub fn verify(name: &str, expected_guid: &str, mac: &str) -> Result<()> {
    let expected_guid = guid(expected_guid)?;
    let expected = crate::mac_address::parse_mac(mac).ok_or("expected a guest NIC MAC address")?;
    if expected == [0; 6] || expected[0] & 1 != 0 {
        return Err("expected a nonzero unicast NIC MAC address".into());
    }

    let mut actual_name = [0; 256];
    let mut size = actual_name.len() as u32;
    unsafe { GetComputerNameW(Some(PWSTR(actual_name.as_mut_ptr())), &mut size)? };
    if !String::from_utf16(&actual_name[..size as usize])?.eq_ignore_ascii_case(name) {
        return Err("E11 guest computer name mismatch".into());
    }
    let mut registry = [0u16; 64];
    let mut bytes = size_of_val(&registry) as u32;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Cryptography"),
            w!("MachineGuid"),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            None,
            Some(registry.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()?;
    }
    let end = registry
        .iter()
        .position(|&value| value == 0)
        .ok_or("unterminated MachineGuid")?;
    if guid(&String::from_utf16(&registry[..end])?)? != expected_guid {
        return Err("E11 guest MachineGuid mismatch".into());
    }

    let mut process = IMAGE_FILE_MACHINE_UNKNOWN;
    let mut native = IMAGE_FILE_MACHINE_UNKNOWN;
    unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, Some(&mut native))? };
    if process != IMAGE_FILE_MACHINE_UNKNOWN
        || !matches!(native, IMAGE_FILE_MACHINE_ARM64 | IMAGE_FILE_MACHINE_AMD64)
    {
        return Err("use the native E11 probe for this guest architecture".into());
    }
    // Match the protected runner's local physical adapter inventory. IP
    // Helper can list the same adapter's current MAC on multiple interfaces.
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("e11-nic-proof".into())
        .spawn(move || {
            let _ = send.send(crate::guest_adapter::wmi_counts(&expected));
        })?;
    let counts = receive
        .recv_timeout(Duration::from_secs(7))
        .map_err(|error| format!("E11 local adapter verification did not complete: {error}"))??;
    if counts.matches != 1 {
        return Err(format!(
            "E11 requires exactly one local WMI adapter matching the guest MAC (found {})",
            counts.matches
        )
        .into());
    }
    Ok(())
}
