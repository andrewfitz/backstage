use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::mem::{size_of, size_of_val};
use std::ptr::{addr_of, null_mut};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::*;
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Registry::*;
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId};
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::WindowsProgramming::GetComputerNameW;
use windows::core::{GUID, PCWSTR, PWSTR, w};

const VERSION: u32 = 1;
const MAX_SLOTS: usize = 8;
const READ: u32 = 1;
const WRITE: u32 = 2;

const fn ioctl(function: u32, access: u32) -> u32 {
    (0x22 << 16) | (access << 14) | (function << 2)
}

#[repr(C)]
#[derive(Default)]
struct Hello {
    interface_version: u32,
}

#[repr(C)]
#[derive(Default, Serialize)]
pub struct Version {
    interface_version: u32,
    driver_version: u32,
    max_slots: u32,
}

#[repr(C)]
#[derive(Default, Deserialize, Serialize)]
pub struct Lease {
    bytes: [u8; 16],
}

#[repr(C)]
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Plug {
    pub slot: u32,
    pub width: u32,
    pub height: u32,
    pub scale_percent: u32,
}

impl Plug {
    pub fn check(self) -> Result<()> {
        ensure!(
            (1..=MAX_SLOTS as u32).contains(&self.slot),
            "slot must be 1 through 8"
        );
        ensure!(
            (800..=3840).contains(&self.width),
            "width must be 800 through 3840"
        );
        ensure!(
            (600..=2160).contains(&self.height),
            "height must be 600 through 2160"
        );
        ensure!(
            matches!(self.scale_percent, 100 | 200),
            "scale must be 100 or 200"
        );
        Ok(())
    }
}

#[repr(C)]
struct Slot {
    slot: u32,
}

#[repr(C)]
struct ClaimRequest {
    slot: u32,
    lease: Lease,
}

#[repr(C)]
struct Linger {
    slot: u32,
    seconds: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Serialize)]
pub struct SlotState {
    pub state: u32,
    pub owner_session_id: u32,
    pub owned_by_caller: u32,
    pub width: u32,
    pub height: u32,
    pub scale_percent: u32,
    pub linger_remaining_ms: u32,
}

#[repr(C)]
#[derive(Default, Serialize)]
pub struct State {
    pub active_console_session_id: u32,
    pub slots: [SlotState; MAX_SLOTS],
}

impl State {
    pub fn at(&self, plug: Plug) -> SlotState {
        self.slots[(plug.slot - 1) as usize]
    }
}

const _: () = {
    assert!(size_of::<Hello>() == 4);
    assert!(size_of::<Version>() == 12);
    assert!(size_of::<Lease>() == 16);
    assert!(size_of::<Plug>() == 16);
    assert!(size_of::<Slot>() == 4);
    assert!(size_of::<ClaimRequest>() == 20);
    assert!(size_of::<Linger>() == 8);
    assert!(size_of::<SlotState>() == 28);
    assert!(size_of::<State>() == 228);
    assert!(ioctl(0x800, READ) == 0x0022_6000);
    assert!(ioctl(0x805, WRITE) == 0x0022_a014);
};

pub struct Handle(pub HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

pub fn utf16(value: &[u16]) -> Result<String> {
    let end = value
        .iter()
        .position(|unit| *unit == 0)
        .context("Expected a terminated Windows string")?;
    Ok(String::from_utf16(&value[..end])?)
}

pub fn parse_guid(value: &str) -> Result<GUID> {
    let value = value
        .strip_prefix('{')
        .and_then(|inner| inner.strip_suffix('}'))
        .unwrap_or(value);
    // GUID::try_from expects hyphens at the string's fixed offsets.
    ensure!(value.is_ascii() && value.len() == 36, "Expected a GUID");
    let guid = GUID::try_from(value).context("Expected a GUID")?;
    ensure!(
        guid != GUID::zeroed(),
        "A nil GUID does not pin an identity"
    );
    Ok(guid)
}

#[derive(Clone, Deserialize, Serialize)]
pub struct DevicePin {
    pub path: String,
    pub instance: String,
    pub class: String,
}

struct Devices(HDEVINFO);

impl Drop for Devices {
    fn drop(&mut self) {
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

fn interface_identity(path: &str) -> Result<(String, GUID)> {
    ensure!(
        path.starts_with(r"\\?\") && !path.contains('\0'),
        "Expected an exact PnP device interface path"
    );
    let devices = Devices(unsafe { SetupDiCreateDeviceInfoList(None, None)? });
    let mut interface = SP_DEVICE_INTERFACE_DATA {
        cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
        ..Default::default()
    };
    let path = wide(path);
    unsafe {
        SetupDiOpenDeviceInterfaceW(devices.0, PCWSTR(path.as_ptr()), 0, Some(&mut interface))
    }
    .context("Resolve the exact device interface")?;
    ensure!(
        interface.Flags & SPINT_ACTIVE != 0,
        "The device interface is inactive"
    );
    let mut info = SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    };
    let mut needed = 0;
    let result = unsafe {
        SetupDiGetDeviceInterfaceDetailW(
            devices.0,
            &interface,
            None,
            0,
            Some(&mut needed),
            Some(&mut info),
        )
    };
    match result {
        Err(error) if error.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => (),
        Err(error) => return Err(error).context("Get device information for the exact interface"),
        Ok(()) => bail!("Unexpected successful interface lookup without a detail buffer"),
    }
    let mut instance = [0u16; 512];
    unsafe { SetupDiGetDeviceInstanceIdW(devices.0, &info, Some(&mut instance), None)? };
    Ok((utf16(&instance)?, interface.InterfaceClassGuid))
}

pub fn adapter_instance(path: &str) -> Result<String> {
    Ok(interface_identity(path)?.0)
}

impl DevicePin {
    fn verify(&self) -> Result<()> {
        ensure!(
            self.instance.to_ascii_uppercase().starts_with("ROOT\\")
                && !self.instance.contains('\0'),
            "Expected a pinned root-enumerated instance"
        );
        let expected_class = parse_guid(&self.class)?;
        let (actual_instance, actual_class) = interface_identity(&self.path)?;
        ensure!(
            actual_instance.eq_ignore_ascii_case(&self.instance) && actual_class == expected_class,
            "The interface devnode or interface class did not match the Backstage device pins"
        );
        Ok(())
    }
}

pub struct Device {
    handle: Handle,
    pub version: Version,
}

impl Device {
    pub fn open(pin: &DevicePin, write: bool) -> Result<Self> {
        pin.verify()?;
        let path = wide(&pin.path);
        let access = GENERIC_READ.0 | if write { GENERIC_WRITE.0 } else { 0 };
        let handle = Handle(
            unsafe {
                CreateFileW(
                    PCWSTR(path.as_ptr()),
                    access,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    None,
                )
            }
            .context("Open the pinned Backstage interface")?,
        );
        let mut device = Self {
            handle,
            version: Version::default(),
        };
        device.version = device
            .transfer(
                ioctl(0x800, READ),
                &Hello {
                    interface_version: VERSION,
                },
            )
            .context("GET_VERSION")?;
        ensure!(
            device.version.interface_version == VERSION
                && device.version.max_slots == MAX_SLOTS as u32,
            "The Backstage driver reported a different Appendix A ABI"
        );
        Ok(device)
    }

    // Private to the fixed Appendix A wire types. All outputs are initialized
    // integer-only structs, including the zero-sized response for write-only IOCTLs.
    fn transfer<I, O: Default>(&self, code: u32, input: &I) -> Result<O> {
        let mut output = O::default();
        let mut returned = 0;
        let in_size = size_of::<I>() as u32;
        let out_size = size_of::<O>() as u32;
        unsafe {
            DeviceIoControl(
                self.handle.0,
                code,
                (in_size != 0).then_some((input as *const I).cast()),
                in_size,
                (out_size != 0).then_some((&mut output as *mut O).cast()),
                out_size,
                Some(&mut returned),
                None,
            )?;
        }
        ensure!(
            returned == out_size,
            "IOCTL 0x{code:08x} returned {returned} bytes, expected {out_size}"
        );
        Ok(output)
    }

    pub fn state(&self) -> Result<State> {
        let value: State = self
            .transfer(ioctl(0x801, READ), &())
            .context("GET_STATE")?;
        ensure!(
            value
                .slots
                .iter()
                .all(|slot| slot.state <= 2 && slot.owned_by_caller <= 1),
            "GET_STATE returned an unknown slot state or ownership value"
        );
        Ok(value)
    }

    #[cfg(feature = "e1-doctor")]
    pub(crate) fn direct_frame_state(&self) -> Result<crate::e1_direct_frames::WireState> {
        const GET_FRAME_STATE: u32 = ioctl(0x806, READ);
        const _: () = assert!(GET_FRAME_STATE == 0x0022_6018);
        self.transfer(GET_FRAME_STATE, &())
            .context("Direct GET_FRAME_STATE")
    }

    pub fn plug(&self, plug: Plug) -> Result<Lease> {
        Session::read()?.require_console()?;
        self.transfer(ioctl(0x802, WRITE), &plug).context("PLUG")
    }

    pub fn unplug(&self, plug: Plug) -> Result<()> {
        Session::read()?.require_console()?;
        self.transfer(ioctl(0x803, WRITE), &Slot { slot: plug.slot })
            .context("UNPLUG")
    }

    pub fn claim(&self, plug: Plug, lease: &Lease) -> Result<Lease> {
        Session::read()?.require_console()?;
        let request = ClaimRequest {
            slot: plug.slot,
            lease: Lease { bytes: lease.bytes },
        };
        self.transfer(ioctl(0x804, WRITE), &request)
            .context("CLAIM")
    }

    pub fn linger(&self, plug: Plug, seconds: u32) -> Result<()> {
        Session::read()?.require_console()?;
        ensure!(seconds <= 300, "linger must be 0 through 300 seconds");
        self.transfer(
            ioctl(0x805, WRITE),
            &Linger {
                slot: plug.slot,
                seconds,
            },
        )
        .context("SET_LINGER")
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct GuestPin {
    pub name: String,
    pub machine_guid: String,
    pub mac: String,
}

fn matching_mac(mac: &[u8; 6]) -> Result<bool> {
    let mut table = null_mut();
    unsafe { GetIfTable2(&mut table).ok() }.context("Read guest interfaces with GetIfTable2")?;
    ensure!(!table.is_null(), "GetIfTable2 returned no interface table");
    let found = unsafe {
        let rows = std::slice::from_raw_parts(
            addr_of!((*table).Table).cast(),
            (*table).NumEntries as usize,
        );
        let found = rows.iter().any(
            |row: &windows::Win32::NetworkManagement::IpHelper::MIB_IF_ROW2| {
                row.PhysicalAddressLength == 6 && &row.PhysicalAddress[..6] == mac
            },
        );
        FreeMibTable(table.cast());
        found
    };
    Ok(found)
}

impl GuestPin {
    pub fn verify(&self) -> Result<()> {
        let expected_guid = parse_guid(&self.machine_guid)?;
        let mac = self.mac.replace([':', '-'], "");
        ensure!(
            mac.len() == 12 && mac.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "Expected a 6-byte guest MAC address"
        );
        let mut expected_mac = [0; 6];
        for (index, byte) in expected_mac.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&mac[index * 2..index * 2 + 2], 16)?;
        }
        ensure!(expected_mac != [0; 6], "A zero MAC does not pin a guest");

        let mut name = [0u16; 256];
        let mut length = name.len() as u32;
        unsafe { GetComputerNameW(Some(PWSTR(name.as_mut_ptr())), &mut length) }
            .context("Read the guest computer name")?;
        ensure!(
            utf16(&name)?.eq_ignore_ascii_case(&self.name),
            "Guest computer name mismatch"
        );

        let mut machine_guid = [0u16; 64];
        let mut bytes = size_of_val(&machine_guid) as u32;
        unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                w!("SOFTWARE\\Microsoft\\Cryptography"),
                w!("MachineGuid"),
                RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
                None,
                Some(machine_guid.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
            .ok()
        }
        .context("Read the guest MachineGuid registry value")?;
        ensure!(
            parse_guid(&utf16(&machine_guid)?)? == expected_guid,
            "Guest MachineGuid mismatch"
        );
        ensure!(matching_mac(&expected_mac)?, "Guest MAC mismatch");

        let mut process = IMAGE_FILE_MACHINE_UNKNOWN;
        let mut native = IMAGE_FILE_MACHINE_UNKNOWN;
        unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, Some(&mut native)) }
            .context("Read the probe process and guest architectures")?;
        ensure!(
            process == IMAGE_FILE_MACHINE_UNKNOWN
                && matches!(native, IMAGE_FILE_MACHINE_ARM64 | IMAGE_FILE_MACHINE_AMD64),
            "Run the native binary for this Windows guest"
        );
        Ok(())
    }
}

#[derive(Serialize)]
pub struct Session {
    pub process: u32,
    pub console: u32,
    pub elevated: bool,
    pub desktop: Option<String>,
}

fn input_desktop() -> Result<String> {
    let desktop =
        unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)? };
    let mut name = [0u16; 256];
    let result = unsafe {
        let result = GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            size_of_val(&name) as u32,
            None,
        );
        let _ = CloseDesktop(desktop);
        result
    };
    result?;
    utf16(&name)
}

impl Session {
    pub fn read() -> Result<Self> {
        let mut process = 0;
        let mut token = HANDLE::default();
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut process) }
            .context("Read the probe process session ID")?;
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
            .context("Open the probe process token for query")?;
        let token = Handle(token);
        let mut elevation = TOKEN_ELEVATION::default();
        let capacity = size_of_val(&elevation) as u32;
        let mut returned = 0;
        unsafe {
            GetTokenInformation(
                token.0,
                TokenElevation,
                Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
                capacity,
                &mut returned,
            )
        }
        .context("Read the probe process token elevation")?;
        ensure!(returned == capacity, "Unexpected token elevation response");
        Ok(Self {
            process,
            console: unsafe { WTSGetActiveConsoleSessionId() },
            elevated: elevation.TokenIsElevated != 0,
            desktop: input_desktop().ok(),
        })
    }

    pub fn require_console(&self) -> Result<()> {
        ensure!(
            !self.elevated,
            "Run the display experiment with an unelevated token"
        );
        ensure!(
            self.process != 0
                && self.process == self.console
                && self.desktop.as_deref() == Some("Default"),
            "Run the display experiment in the unlocked local console"
        );
        Ok(())
    }
}
