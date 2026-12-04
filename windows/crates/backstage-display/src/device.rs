use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId};
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcessId, WaitForSingleObject};
use windows::core::{GUID, PCWSTR};

use crate::frames::{FrameDiagnostics, FrameState, sample};
use crate::leases::Transport;
use crate::protocol::{Lease, VERSION, wire};
use crate::request::{Worker, settle_pending};
use crate::{DisplayMode, DriverState, DriverVersion, MAX_SLOTS, Session};

const INTERFACE: GUID = GUID::from_u128(0x75af3b33_656e_4d8b_b70a_2b58b93ebb38);
const IO_TIMEOUT: Duration = Duration::from_secs(3);
const FRAME_SAMPLE_DELAY: Duration = Duration::from_millis(100);
const HARDWARE_ID: &str = r"ROOT\BackstageDisplay";

pub(crate) fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn utf16(value: &[u16]) -> Result<String> {
    let end = value
        .iter()
        .position(|unit| *unit == 0)
        .context("Missing string terminator")?;
    Ok(String::from_utf16(&value[..end])?)
}

/// Optional additional selection bounds. The interface must still resolve to the
/// Backstage interface class and root-enumerated hardware ID.
#[derive(Clone, Debug)]
pub struct DevicePin {
    pub instance_id: String,
    pub interface_path: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DriverIdentity {
    instance_id: String,
    interface_path: String,
}

impl DriverIdentity {
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub fn interface_path(&self) -> &str {
        &self.interface_path
    }
}

struct Devices(HDEVINFO);

impl Drop for Devices {
    fn drop(&mut self) {
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

fn interface_data() -> SP_DEVICE_INTERFACE_DATA {
    SP_DEVICE_INTERFACE_DATA {
        cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
        ..Default::default()
    }
}

fn interface_detail(
    devices: &Devices,
    interface: &SP_DEVICE_INTERFACE_DATA,
) -> Result<(String, SP_DEVINFO_DATA)> {
    ensure!(
        interface.Flags & SPINT_ACTIVE != 0,
        "Inactive PnP interface"
    );
    let mut needed = 0;
    let result = unsafe {
        SetupDiGetDeviceInterfaceDetailW(devices.0, interface, None, 0, Some(&mut needed), None)
    };
    match result {
        Err(error) if error.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => (),
        Err(error) => return Err(error).context("Get PnP interface detail size"),
        Ok(()) => bail!("Unexpected empty interface detail"),
    }
    type Detail = SP_DEVICE_INTERFACE_DETAIL_DATA_W;
    let path_offset = std::mem::offset_of!(Detail, DevicePath);
    let size = needed as usize;
    ensure!(
        (size_of::<Detail>()..=65536).contains(&size)
            && (size - path_offset).is_multiple_of(size_of::<u16>()),
        "Invalid PnP interface detail size"
    );
    // SetupAPI writes a variable-size UTF-16 path into this aligned buffer.
    let mut buffer = vec![0u32; size.div_ceil(size_of::<u32>())];
    let raw = buffer.as_mut_ptr().cast::<Detail>();
    unsafe { (*raw).cbSize = size_of::<Detail>() as u32 };
    let mut info = SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    };
    unsafe {
        SetupDiGetDeviceInterfaceDetailW(
            devices.0,
            interface,
            Some(raw),
            needed,
            None,
            Some(&mut info),
        )?;
    }
    let path = unsafe {
        std::slice::from_raw_parts(
            buffer.as_ptr().cast::<u8>().add(path_offset).cast::<u16>(),
            (size - path_offset) / size_of::<u16>(),
        )
    };
    Ok((utf16(path)?, info))
}

fn instance_id(devices: &Devices, info: &SP_DEVINFO_DATA) -> Result<String> {
    let mut instance = [0u16; 512];
    unsafe { SetupDiGetDeviceInstanceIdW(devices.0, info, Some(&mut instance), None)? };
    utf16(&instance)
}

fn open_interface(path: &str) -> Result<(Devices, SP_DEVICE_INTERFACE_DATA)> {
    ensure!(
        path.starts_with(r"\\?\") && !path.contains('\0'),
        "Expected a PnP interface path"
    );
    let devices = Devices(unsafe { SetupDiCreateDeviceInfoList(None, None)? });
    let mut interface = interface_data();
    let path = wide(path);
    unsafe {
        SetupDiOpenDeviceInterfaceW(devices.0, PCWSTR(path.as_ptr()), 0, Some(&mut interface))?
    };
    Ok((devices, interface))
}

/// Resolve an active adapter interface to its PnP devnode. Compare the returned
/// instance ID with that of the verified driver before trusting its outputs.
pub fn adapter_instance(path: &str) -> Result<String> {
    let (devices, interface) = open_interface(path)?;
    let (_, info) = interface_detail(&devices, &interface)?;
    instance_id(&devices, &info)
}

fn verify(devices: &Devices, interface: &SP_DEVICE_INTERFACE_DATA) -> Result<DriverIdentity> {
    ensure!(
        interface.InterfaceClassGuid == INTERFACE,
        "Unexpected device interface class"
    );
    let (interface_path, info) = interface_detail(devices, interface)?;
    let instance_id = instance_id(devices, &info)?;
    ensure!(
        instance_id.to_ascii_uppercase().starts_with("ROOT\\"),
        "Backstage device must be root-enumerated"
    );

    let mut property = [0u8; 4096];
    let mut kind = 0;
    let mut written = 0;
    unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            devices.0,
            &info,
            SPDRP_HARDWAREID,
            Some(&mut kind),
            Some(&mut property),
            Some(&mut written),
        )
    }
    .context("Read PnP hardware IDs")?;
    // REG_MULTI_SZ is a sequence of NUL-delimited UTF-16 strings.
    ensure!(
        kind == 7 && written as usize <= property.len() && written.is_multiple_of(2),
        "Invalid Backstage hardware ID property"
    );
    let ids: Vec<u16> = property[..written as usize]
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect();
    ensure!(ids.ends_with(&[0, 0]), "Unterminated PnP hardware IDs");
    ensure!(
        ids.split(|unit| *unit == 0)
            .take_while(|id| !id.is_empty())
            .any(|id| String::from_utf16(id).is_ok_and(|id| id.eq_ignore_ascii_case(HARDWARE_ID))),
        "Unexpected PnP hardware ID for the Backstage interface"
    );
    Ok(DriverIdentity {
        instance_id,
        interface_path,
    })
}

fn discover(pin: Option<&DevicePin>) -> Result<DriverIdentity> {
    if let Some(pin) = pin
        && let Some(path) = &pin.interface_path
    {
        let (devices, interface) = open_interface(path)?;
        let identity = verify(&devices, &interface)?;
        ensure!(
            identity.instance_id.eq_ignore_ascii_case(&pin.instance_id)
                && identity.interface_path.eq_ignore_ascii_case(path),
            "Backstage device pin mismatch"
        );
        return Ok(identity);
    }

    let devices = Devices(unsafe {
        SetupDiGetClassDevsW(
            Some(&INTERFACE),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )?
    });
    let mut selected = None;
    let mut rejected = None;
    for index in 0.. {
        let mut interface = interface_data();
        match unsafe {
            SetupDiEnumDeviceInterfaces(devices.0, None, &INTERFACE, index, &mut interface)
        } {
            Ok(()) => (),
            Err(error) if error.code() == ERROR_NO_MORE_ITEMS.to_hresult() => break,
            Err(error) => return Err(error).context("Enumerate Backstage interfaces"),
        }
        match verify(&devices, &interface) {
            Ok(identity)
                if pin.is_none_or(|pin| {
                    identity.instance_id.eq_ignore_ascii_case(&pin.instance_id)
                }) =>
            {
                ensure!(
                    selected.is_none(),
                    "Multiple Backstage devices matched; pin the expected instance"
                );
                selected = Some(identity);
            }
            Ok(_) => (),
            Err(error) => rejected = Some(error),
        }
    }
    selected.ok_or_else(|| match rejected {
        Some(error) => error.context("No verified Backstage driver interface matched"),
        None => anyhow::anyhow!("No verified Backstage driver interface matched"),
    })
}

/// Driver handle used by DisplayLeases. The public interface permits probing a
/// driver without opening a journal or requesting write access.
pub struct DriverDevice {
    worker: Worker<Result<OwnedHandle, windows::core::Error>>,
    identity: DriverIdentity,
    version: DriverVersion,
    #[cfg(feature = "e1-linger-trace")]
    pub(crate) e1_linger_trace: Option<crate::E1LingerTrace>,
}

impl DriverDevice {
    pub fn probe(pin: Option<&DevicePin>) -> Result<Self> {
        Self::open(pin, false)
    }

    pub(crate) fn open(pin: Option<&DevicePin>, write: bool) -> Result<Self> {
        let identity = discover(pin)?;
        let path = wide(&identity.interface_path);
        let access = GENERIC_READ.0 | if write { GENERIC_WRITE.0 } else { 0 };
        let worker = Worker::start(move || {
            let handle = unsafe {
                CreateFileW(
                    PCWSTR(path.as_ptr()),
                    access,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED
                        | FILE_ATTRIBUTE_NORMAL
                        | SECURITY_SQOS_PRESENT
                        | SECURITY_IDENTIFICATION,
                    None,
                )?
            };
            Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
        })?;
        let mut device = Self {
            worker,
            identity,
            version: DriverVersion::default(),
            #[cfg(feature = "e1-linger-trace")]
            e1_linger_trace: None,
        };
        device.version = device
            .transfer(wire::GET_VERSION, VERSION)
            .context("Backstage GET_VERSION")?;
        ensure!(
            device.version.interface_version == VERSION && device.version.max_slots == MAX_SLOTS,
            "Unsupported Backstage driver ABI (driver reports {:?})",
            device.version
        );
        Ok(device)
    }

    pub fn identity(&self) -> &DriverIdentity {
        &self.identity
    }

    pub fn version(&self) -> DriverVersion {
        self.version
    }

    pub fn state(&self) -> Result<DriverState> {
        let state: DriverState = self
            .transfer(wire::GET_STATE, ())
            .context("Backstage GET_STATE")?;
        state.check()?;
        Ok(state)
    }

    /// Observe the same verified interface on a separate read-only handle so
    /// optional diagnostics cannot stall requests on the daemon's lease handle.
    pub fn observe_frames(identity: &DriverIdentity) -> FrameDiagnostics {
        let pin = DevicePin {
            instance_id: identity.instance_id.clone(),
            interface_path: Some(identity.interface_path.clone()),
        };
        match Self::probe(Some(&pin)) {
            Ok(device) => sample(
                || device.frame_state(),
                || std::thread::sleep(FRAME_SAMPLE_DELAY),
            ),
            Err(error) => FrameDiagnostics::Error {
                reason: format!("{error:#}"),
            },
        }
    }

    fn frame_state(&self) -> Result<Option<FrameState>> {
        optional_frame_state(self.transfer(wire::GET_FRAME_STATE, ()))
    }

    // Private to Appendix A's fixed-size integer wire structures.
    fn transfer<I: Send + 'static, O: Default + Send + 'static>(
        &self,
        code: u32,
        input: I,
    ) -> Result<O> {
        self.worker.call(IO_TIMEOUT, move |handle, deadline| {
            let handle = handle
                .as_ref()
                .map_err(Clone::clone)
                .context("Open verified Backstage interface")?;
            transfer_overlapped(
                handle,
                code,
                input,
                deadline,
                #[cfg(feature = "e1-linger-trace")]
                None,
            )
        })
    }
}

fn optional_frame_state(result: Result<FrameState>) -> Result<Option<FrameState>> {
    match result {
        Err(error)
            if error
                .downcast_ref::<windows::core::Error>()
                .is_some_and(|error| error.code() == ERROR_INVALID_FUNCTION.to_hresult()) =>
        {
            Ok(None)
        }
        result => result.map(Some).context("Backstage GET_FRAME_STATE"),
    }
}

fn transfer_overlapped<I, O: Default>(
    handle: &OwnedHandle,
    code: u32,
    input: I,
    deadline: Instant,
    #[cfg(feature = "e1-linger-trace")] trace: Option<&crate::E1LingerTrace>,
) -> Result<O> {
    macro_rules! marker {
        ($stage:expr, $value:expr) => {
            #[cfg(feature = "e1-linger-trace")]
            if let Some(trace) = trace {
                trace.record($stage, $value);
            }
        };
    }
    let handle = HANDLE(handle.as_raw_handle());
    let event = unsafe { CreateEventW(None, true, false, PCWSTR::null())? };
    let _event = unsafe { OwnedHandle::from_raw_handle(event.0) };
    let mut overlapped = OVERLAPPED {
        hEvent: event,
        ..Default::default()
    };
    let mut output = O::default();
    let mut returned = 0;
    let input_size = size_of::<I>() as u32;
    let output_size = size_of::<O>() as u32;
    marker!("device-io-control-enter", None);
    let submitted = unsafe {
        DeviceIoControl(
            handle,
            code,
            (input_size != 0).then_some((&raw const input).cast::<c_void>()),
            input_size,
            (output_size != 0).then_some((&raw mut output).cast::<c_void>()),
            output_size,
            None,
            Some(&raw mut overlapped),
        )
    };
    marker!(
        "device-io-control-return",
        Some(submitted.as_ref().err().map_or(0, |error| error.code().0))
    );
    let raw = &raw const overlapped;
    let cancel = || {
        marker!("cancel-enter", None);
        let result = unsafe { CancelIoEx(handle, Some(raw)) };
        marker!(
            "cancel-return",
            Some(result.as_ref().err().map_or(0, |error| error.code().0))
        );
        let _ = result;
    };
    let mut complete = |mut wait| loop {
        marker!("get-overlapped-result-enter", Some(i32::from(wait)));
        let result = unsafe { GetOverlappedResult(handle, raw, &mut returned, wait) };
        marker!(
            "get-overlapped-result-return",
            Some(result.as_ref().err().map_or(0, |error| error.code().0))
        );
        match result {
            Err(error) if error.code() == ERROR_IO_INCOMPLETE.to_hresult() => {
                // Keep the request storage until completion even if the
                // initial notification was premature.
                if !wait {
                    cancel();
                    wait = true;
                }
            }
            result => return Ok(result?),
        }
    };
    match submitted {
        Ok(()) => complete(false)?,
        Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let millis = remaining
                .as_nanos()
                .div_ceil(1_000_000)
                .min(u128::from(u32::MAX - 1)) as u32;
            marker!("overlapped-wait-enter", Some(millis as i32));
            let wait = unsafe { WaitForSingleObject(event, millis) };
            marker!("overlapped-wait-return", Some(wait.0 as i32));
            settle_pending(wait == WAIT_OBJECT_0, cancel, complete)?;
        }
        Err(error) => return Err(error.into()),
    }
    ensure!(
        returned == output_size,
        "Backstage IOCTL {code:#010x} returned {returned} bytes (expected {output_size})"
    );
    Ok(output)
}

impl Transport for DriverDevice {
    fn session(&self) -> Result<Session> {
        Session::read()
    }

    fn state(&self) -> Result<DriverState> {
        self.state()
    }

    fn plug(&self, slot: u32, mode: DisplayMode) -> Result<Lease> {
        self.transfer(
            wire::PLUG,
            wire::Plug {
                slot,
                width: mode.width,
                height: mode.height,
                scale_percent: mode.scale_percent,
            },
        )
        .with_context(|| format!("Backstage PLUG display {slot}"))
    }

    fn claim(&self, slot: u32, lease: Lease) -> Result<Lease> {
        self.transfer(wire::CLAIM, wire::Claim { slot, lease })
            .with_context(|| format!("Backstage CLAIM display {slot}"))
    }

    fn unplug(&self, slot: u32) -> Result<()> {
        self.transfer(wire::UNPLUG, slot)
            .with_context(|| format!("Backstage UNPLUG display {slot}"))
    }

    fn set_linger(&self, slot: u32, seconds: u32) -> Result<()> {
        #[cfg(feature = "e1-linger-trace")]
        if slot == 1
            && seconds == 15
            && let Some(trace) = &self.e1_linger_trace
        {
            let transfer_trace = trace.clone();
            return self
                .worker
                .call_traced(
                    IO_TIMEOUT,
                    move |handle, deadline| {
                        let handle = handle
                            .as_ref()
                            .map_err(Clone::clone)
                            .context("Open verified Backstage interface")?;
                        transfer_overlapped(
                            handle,
                            wire::SET_LINGER,
                            wire::Linger { slot, seconds },
                            deadline,
                            Some(&transfer_trace),
                        )
                    },
                    trace.clone(),
                )
                .with_context(|| format!("Backstage SET_LINGER display {slot}"));
        }
        self.transfer(wire::SET_LINGER, wire::Linger { slot, seconds })
            .with_context(|| format!("Backstage SET_LINGER display {slot}"))
    }
}

impl Session {
    pub fn read() -> Result<Self> {
        let mut process = 0;
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut process)? };
        let console = unsafe { WTSGetActiveConsoleSessionId() };
        Ok(Self {
            process,
            console,
            input_desktop_is_default: process != 0 && process == console && default_input_desktop(),
        })
    }
}

fn default_input_desktop() -> bool {
    let Ok(desktop) =
        (unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) })
    else {
        return false;
    };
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
    result.is_ok() && utf16(&name).is_ok_and(|value| value.eq_ignore_ascii_case("Default"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_legacy_unsupported_ioctl_error_becomes_unavailable() {
        let failure =
            |code: WIN32_ERROR| Err(windows::core::Error::from_hresult(code.to_hresult()).into());
        assert!(
            optional_frame_state(failure(ERROR_INVALID_FUNCTION))
                .unwrap()
                .is_none()
        );
        assert!(optional_frame_state(failure(ERROR_ACCESS_DENIED)).is_err());
        assert!(optional_frame_state(Err(anyhow::anyhow!("short IOCTL reply"))).is_err());
        assert!(
            optional_frame_state(Ok(FrameState::default()))
                .unwrap()
                .is_some()
        );
    }
}
