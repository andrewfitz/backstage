//! Verify externally provisioned E11 guest pins before launching a tone fixture.
use crate::Result;
use std::ptr::{addr_of, null_mut};
use windows::Win32::{
    NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_ROW2},
    System::{
        Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW},
        SystemInformation::{
            IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_UNKNOWN,
        },
        Threading::{GetCurrentProcess, IsWow64Process2},
        WindowsProgramming::GetComputerNameW,
    },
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
    let mac = mac.replace([':', '-'], "");
    if mac.len() != 12 || !mac.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("expected a guest NIC MAC address".into());
    }
    let mut expected = [0; 6];
    for (index, byte) in expected.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&mac[2 * index..2 * index + 2], 16)?;
    }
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

    let mut table = null_mut();
    unsafe { GetIfTable2(&mut table).ok()? };
    if table.is_null() {
        return Err("guest interface inventory is missing".into());
    }
    let matches = unsafe {
        let interfaces = std::slice::from_raw_parts(
            addr_of!((*table).Table).cast::<MIB_IF_ROW2>(),
            (*table).NumEntries as usize,
        );
        let matches = interfaces
            .iter()
            .filter(|row| row.PhysicalAddressLength == 6 && row.PhysicalAddress[..6] == expected)
            .count();
        FreeMibTable(table.cast());
        matches
    };
    if matches != 1 {
        return Err("E11 guest NIC pin is missing or ambiguous".into());
    }
    let mut process = IMAGE_FILE_MACHINE_UNKNOWN;
    let mut native = IMAGE_FILE_MACHINE_UNKNOWN;
    unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, Some(&mut native))? };
    if process != IMAGE_FILE_MACHINE_UNKNOWN
        || !matches!(native, IMAGE_FILE_MACHINE_ARM64 | IMAGE_FILE_MACHINE_AMD64)
    {
        return Err("use the native E11 probe for this guest architecture".into());
    }
    Ok(())
}
