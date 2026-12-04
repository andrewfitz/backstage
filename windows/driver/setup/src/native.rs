use super::*;
use anyhow::{Context, bail};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::Properties::*;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::{DELETE, FILE_FLAG_DELETE_ON_CLOSE};
use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows::core::{BOOL, PCWSTR, w};

pub fn stage_fresh_package(inf: &Path) -> Result<PublishedInf> {
    ensure!(inf.is_absolute(), "the driver INF path must be absolute");
    let source: Vec<u16> = inf.as_os_str().encode_wide().chain([0]).collect();
    let mut destination = [0u16; 1024];
    unsafe {
        SetupCopyOEMInfW(
            PCWSTR(source.as_ptr()),
            PCWSTR::null(),
            SPOST_PATH,
            SP_COPY_NOOVERWRITE,
            Some(&mut destination),
            None,
            None,
        )
    }
    .context("stage a fresh Backstage Display driver package")?;
    let end = destination
        .iter()
        .position(|unit| *unit == 0)
        .context("published INF has no terminator")?;
    let path = PathBuf::from(OsString::from_wide(&destination[..end]));
    PublishedInf::new(
        path.file_name()
            .and_then(|name| name.to_str())
            .context("published INF has no file name")?,
    )
}

pub fn published_store_inf(inf: &PublishedInf) -> Result<PathBuf> {
    let path: Vec<u16> = inf_path(inf)?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let mut stored = [0u16; 1024];
    unsafe {
        SetupGetInfDriverStoreLocationW(
            PCWSTR(path.as_ptr()),
            None,
            PCWSTR::null(),
            &mut stored,
            None,
        )
    }
    .context("find the pinned package in the Windows driver store")?;
    let end = stored
        .iter()
        .position(|unit| *unit == 0)
        .context("driver store INF has no terminator")?;
    Ok(PathBuf::from(OsString::from_wide(&stored[..end])))
}

/// A transaction against the product's one machine-wide device. Keep the lock
/// while writing the result into machine.json. The caller supplies the same
/// installer-owned, administrator-writable machine directory on every run.
pub struct RootDeviceSetup {
    _lock: File,
}

impl RootDeviceSetup {
    pub fn lock(protected_machine_directory: &Path) -> Result<Self> {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .access_mode(GENERIC_READ.0 | GENERIC_WRITE.0 | DELETE.0)
            .share_mode(0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
            .open(protected_machine_directory.join("driver-setup.lock"))
            .context("acquire the machine driver setup lock")?;
        Ok(Self { _lock: lock })
    }

    pub fn state(&self) -> Result<Option<NodeState>> {
        Self::read_state()
    }

    /// Observe the exact machine-wide root node without acquiring the setup
    /// lock. A caller performing setup must recheck under the transaction lock.
    pub fn read_state() -> Result<Option<NodeState>> {
        let (set, device) = inventory()?;
        device.as_ref().map(|d| node_state(&set, d)).transpose()
    }

    /// `requested` is the staged, verified package. `previous` comes from
    /// the protected machine record. A replay after a crash accepts either
    /// binding, but a fresh install never silently replaces a foreign INF.
    pub fn install_or_repair(
        &self,
        requested: &PublishedInf,
        previous: Option<&PublishedInf>,
    ) -> Result<InstallOutcome> {
        let (set, existing) = inventory()?;
        let created = existing.is_none();
        let before = existing.as_ref().map(|d| node_state(&set, d)).transpose()?;
        let current = before.as_ref().and_then(|s| s.published_inf.as_ref());
        check_binding(current, Some(requested), previous)?;
        if current == Some(requested) && before.as_ref().is_some_and(|s| s.started) {
            return Ok(InstallOutcome {
                created: false,
                previous_inf: current.cloned(),
                changed: false,
                reboot_required: false,
            });
        }

        let path = inf_path(requested)?;
        let selected = match existing {
            Some(device) => {
                ensure!(
                    current.is_some(),
                    "existing unbound root device has unknown ownership; retain the setup journal"
                );
                Ok(device)
            }
            None => create(&set, &path),
        };
        let reboot_required = apply_to_registered(
            selected,
            |device| bind_and_verify(&set, device, &path, requested),
            |device| {
                check_selected_id(&set, device)?;
                let state = node_state(&set, device)?;
                check_binding(state.published_inf.as_ref(), Some(requested), previous)?;
                if created {
                    return uninstall_selected(&set, device);
                }
                if let Some(old) = previous.filter(|old| *old != requested)
                    && !(state.published_inf.as_ref() == Some(old) && state.started)
                {
                    let mut previous_device = *device;
                    return bind_and_verify(&set, &mut previous_device, &inf_path(old)?, old);
                }
                Ok(false)
            },
        )?;
        Ok(InstallOutcome {
            created,
            previous_inf: current.cloned(),
            changed: true,
            reboot_required,
        })
    }

    /// Return None when the exact node is absent and Some(true) for a pending reboot.
    /// Only the original registration transaction can remove a still-unbound node.
    pub fn remove(&self, expected: &PublishedInf) -> Result<Option<bool>> {
        let (set, device) = inventory()?;
        let Some(device) = device else {
            return Ok(None);
        };
        ensure!(
            bound_inf(&set, &device)?.as_ref() == Some(expected),
            "unbound or unexpected root binding; retain the setup journal"
        );
        let reboot = uninstall_selected(&set, &device)?;
        drop(set);
        if !reboot {
            ensure!(
                inventory()?.1.is_none(),
                "the root device remains after removal"
            );
        }
        Ok(Some(reboot))
    }
}

struct DeviceSet(HDEVINFO);
impl Drop for DeviceSet {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

fn info() -> SP_DEVINFO_DATA {
    SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    }
}

// Include disconnected instances. Check the ID in both directions: a product
// hardware ID on another root instance and a different device at the product
// instance ID are both collisions, not targets for a broad repair/removal.
fn inventory() -> Result<(DeviceSet, Option<SP_DEVINFO_DATA>)> {
    let set = DeviceSet(
        unsafe { SetupDiGetClassDevsW(None, w!("ROOT"), None, DIGCF_ALLCLASSES) }
            .context("enumerate root devices")?,
    );
    let mut exact = None;
    for index in 0.. {
        let mut device = info();
        match unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut device) } {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_NO_MORE_ITEMS.to_hresult() => break,
            Err(error) => return Err(error).context("enumerate root device"),
        }
        let mut id = [0u16; 256];
        let mut count = 0;
        unsafe { SetupDiGetDeviceInstanceIdW(set.0, &device, Some(&mut id), Some(&mut count)) }
            .context("read the enumerated root instance ID")?;
        let id = one_string(&id[..count as usize])?;
        let exact_id = id.eq_ignore_ascii_case(INSTANCE_ID);
        let ids = property(
            &set,
            &device,
            &DEVPKEY_Device_HardwareIds,
            DEVPROP_TYPE_STRING_LIST,
        )
        .context("read the enumerated root hardware IDs")?;
        let ids = ids.as_deref().unwrap_or_default();
        let product_hw = ids
            .split(|c| *c == 0)
            .any(|s| String::from_utf16_lossy(s).eq_ignore_ascii_case(HARDWARE_ID));
        ensure!(
            product_hw == exact_id,
            "conflicting Backstage root identity at {id}"
        );
        if exact_id {
            ensure!(
                device.ClassGuid == GUID_DEVCLASS_DISPLAY && exact.is_none(),
                "unexpected Backstage root device class or duplicate instance"
            );
            exact = Some(device);
        }
    }
    Ok((set, exact))
}

fn property(
    set: &DeviceSet,
    device: &SP_DEVINFO_DATA,
    key: &DEVPROPKEY,
    expected_type: DEVPROPTYPE,
) -> Result<Option<Vec<u16>>> {
    let mut kind = DEVPROPTYPE::default();
    let mut needed = 0;
    match unsafe {
        SetupDiGetDevicePropertyW(set.0, device, key, &mut kind, None, Some(&mut needed), 0)
    } {
        Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(None),
        Err(e) if e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {}
        Err(e) => return Err(e).context("query device property size"),
        Ok(()) => bail!("unexpected empty device property"),
    }
    ensure!(
        needed > 0 && needed <= 1024 * 1024 && needed % 2 == 0,
        "invalid device string length"
    );
    let mut bytes = vec![0u8; needed as usize];
    unsafe {
        SetupDiGetDevicePropertyW(
            set.0,
            device,
            key,
            &mut kind,
            Some(&mut bytes),
            Some(&mut needed),
            0,
        )
    }
    .context("read the device property data")?;
    ensure!(
        kind == expected_type && needed as usize <= bytes.len() && needed % 2 == 0,
        "invalid device property type or length"
    );
    let units: Vec<_> = bytes[..needed as usize]
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect();
    ensure!(
        units.last() == Some(&0) && (kind != DEVPROP_TYPE_STRING_LIST || units.ends_with(&[0, 0])),
        "unterminated device property"
    );
    Ok(Some(units))
}

fn one_string(units: &[u16]) -> Result<String> {
    let text = units
        .strip_suffix(&[0])
        .context("expected terminated device string")?;
    ensure!(!text.contains(&0), "embedded NUL in device string");
    Ok(String::from_utf16(text)?)
}

fn bound_inf(set: &DeviceSet, device: &SP_DEVINFO_DATA) -> Result<Option<PublishedInf>> {
    property(
        set,
        device,
        &DEVPKEY_Device_DriverInfPath,
        DEVPROP_TYPE_STRING,
    )
    .context("read the root driver INF property")?
    .map(|units| PublishedInf::new(&one_string(&units)?))
    .transpose()
}

fn node_state(set: &DeviceSet, device: &SP_DEVINFO_DATA) -> Result<NodeState> {
    let published_inf = bound_inf(set, device)?;
    let mut status = CM_DEVNODE_STATUS_FLAGS::default();
    let mut problem = CM_PROB::default();
    let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, device.DevInst, 0) };
    ensure!(
        result == CR_SUCCESS || result == CR_NO_SUCH_DEVNODE,
        "CM_Get_DevNode_Status returned {}",
        result.0
    );
    let has_problem = status.contains(DN_HAS_PROBLEM);
    Ok(NodeState {
        published_inf,
        started: result == CR_SUCCESS && status.contains(DN_STARTED) && !has_problem,
        problem: has_problem.then_some(problem.0),
    })
}

fn wait_for_binding(
    set: &DeviceSet,
    device: &SP_DEVINFO_DATA,
    expected: &PublishedInf,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        check_selected_id(set, device)?;
        let state = node_state(set, device)?;
        if state.started && state.published_inf.as_ref() == Some(expected) {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "device did not start with {}: {state:?}",
            expected.name()
        );
        thread::sleep(Duration::from_millis(150));
    }
}

fn inf_path(inf: &PublishedInf) -> Result<PathBuf> {
    let mut directory = [0u16; 260];
    let count = unsafe { GetWindowsDirectoryW(Some(&mut directory)) } as usize;
    ensure!(
        count > 0 && count < directory.len(),
        "cannot resolve the Windows directory"
    );
    let path = PathBuf::from(OsString::from_wide(&directory[..count]))
        .join("INF")
        .join(inf.name());
    ensure!(path.is_file(), "missing staged INF {}", path.display());
    Ok(path)
}

fn select_inf(set: &DeviceSet, device: &SP_DEVINFO_DATA, path: &Path) -> Result<()> {
    let mut params = SP_DEVINSTALL_PARAMS_W {
        cbSize: size_of::<SP_DEVINSTALL_PARAMS_W>() as u32,
        ..Default::default()
    };
    unsafe { SetupDiGetDeviceInstallParamsW(set.0, Some(device), &mut params) }
        .context("read SetupAPI device install parameters")?;
    params.Flags |= DI_QUIETINSTALL | DI_ENUMSINGLEINF;
    params.FlagsEx |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS;
    let driver_path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    ensure!(
        driver_path.len() <= params.DriverPath.len(),
        "published driver path exceeds SetupAPI's limit"
    );
    params.DriverPath[..driver_path.len()].copy_from_slice(&driver_path);
    unsafe { SetupDiSetDeviceInstallParamsW(set.0, Some(device), &params) }
        .context("set SetupAPI parameters for the staged INF")?;
    Ok(())
}

fn create(set: &DeviceSet, path: &Path) -> Result<SP_DEVINFO_DATA> {
    let id: Vec<u16> = INSTANCE_ID.encode_utf16().chain([0]).collect();
    let mut device = info();
    unsafe {
        SetupDiCreateDeviceInfoW(
            set.0,
            PCWSTR(id.as_ptr()),
            &GUID_DEVCLASS_DISPLAY,
            w!("Backstage Display"),
            None,
            SETUP_DI_DEVICE_CREATION_FLAGS(0),
            Some(&mut device),
        )
    }
    .context("create the fixed Backstage root instance")?;
    let hardware: Vec<u8> = HARDWARE_ID
        .encode_utf16()
        .chain([0, 0])
        .flat_map(u16::to_le_bytes)
        .collect();
    unsafe {
        SetupDiSetDeviceRegistryPropertyW(set.0, &mut device, SPDRP_HARDWAREID, Some(&hardware))
    }
    .context("assign Backstage hardware ID")?;
    select_inf(set, &device, path)?;
    unsafe { SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set.0, Some(&device)) }.context(
        "root registration was not confirmed; retain the setup journal and inspect the device",
    )?;
    check_selected_id(set, &device)
        .context("unconfirmed registered identity; retain the setup journal")?;
    Ok(device)
}

fn check_selected_id(set: &DeviceSet, device: &SP_DEVINFO_DATA) -> Result<()> {
    let mut id = [0u16; 256];
    let mut count = 0;
    unsafe { SetupDiGetDeviceInstanceIdW(set.0, device, Some(&mut id), Some(&mut count)) }
        .context("read the selected Backstage instance ID")?;
    ensure!(
        device.ClassGuid == GUID_DEVCLASS_DISPLAY
            && one_string(&id[..count as usize])?.eq_ignore_ascii_case(INSTANCE_ID),
        "selected root device changed identity"
    );
    Ok(())
}

fn uninstall_selected(set: &DeviceSet, device: &SP_DEVINFO_DATA) -> Result<bool> {
    let mut reboot = BOOL::default();
    unsafe { DiUninstallDevice(HWND::default(), set.0, device, 0, Some(&mut reboot)) }
        .context("remove the verified Backstage root device")?;
    Ok(reboot.as_bool())
}

fn bind_and_verify(
    set: &DeviceSet,
    device: &mut SP_DEVINFO_DATA,
    path: &Path,
    expected: &PublishedInf,
) -> Result<bool> {
    let result = bind(set, device, path);
    // A later rollback may build another single-INF driver list on this same
    // device information element. Never carry the attempted package into it.
    unsafe {
        let _ = SetupDiDestroyDriverInfoList(set.0, Some(device), SPDIT_COMPATDRIVER);
    }
    let reboot = result?;
    if !reboot {
        wait_for_binding(set, device, expected)?;
    }
    Ok(reboot)
}

fn bind(set: &DeviceSet, device: &mut SP_DEVINFO_DATA, path: &Path) -> Result<bool> {
    select_inf(set, device, path)?;
    unsafe { SetupDiBuildDriverInfoList(set.0, Some(device), SPDIT_COMPATDRIVER) }
        .context("build the single-INF compatible driver list")?;
    let mut driver = SP_DRVINFO_DATA_V2_W {
        cbSize: size_of::<SP_DRVINFO_DATA_V2_W>() as u32,
        ..Default::default()
    };
    unsafe { SetupDiEnumDriverInfoW(set.0, Some(device), SPDIT_COMPATDRIVER, 0, &mut driver) }
        .context("the staged package lacks a compatible Backstage driver")?;
    let mut reboot = BOOL::default();
    unsafe {
        DiInstallDevice(
            None,
            set.0,
            device,
            Some(&driver),
            DIIDFLAG_NOFINISHINSTALLUI,
            Some(&mut reboot),
        )
    }
    .context("install the selected driver on the exact Backstage device")?;
    Ok(reboot.as_bool())
}
