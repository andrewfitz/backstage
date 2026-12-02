use super::{Path, Rect, Snapshot, utf16};
use crate::adapter_instance;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::mem::size_of;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::core::{Error, w};

// CCD state is shared across all homes in the interactive Windows session.
pub(super) struct TopologyLock(HANDLE);

impl TopologyLock {
    pub fn acquire() -> Result<Self> {
        let name = w!(r"Local\BackstageDisplay-75af3b33-656e-4d8b-b70a-2b58b93ebb38");
        let handle = unsafe { CreateMutexW(None, false, name) }.context("Open CCD write mutex")?;
        match unsafe { WaitForSingleObject(handle, 5_000) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(handle)),
            status => {
                let error = Error::from_thread();
                let _ = unsafe { CloseHandle(handle) };
                if status == WAIT_TIMEOUT {
                    bail!("Timed out waiting for another Backstage home to release CCD");
                }
                Err(error).context("Acquire CCD write mutex")
            }
        }
    }
}

impl Drop for TopologyLock {
    fn drop(&mut self) {
        let _ = unsafe { ReleaseMutex(self.0) };
        let _ = unsafe { CloseHandle(self.0) };
    }
}

const READ_FLAGS: QUERY_DISPLAY_CONFIG_FLAGS =
    QUERY_DISPLAY_CONFIG_FLAGS(QDC_VIRTUAL_MODE_AWARE.0 | QDC_VIRTUAL_REFRESH_RATE_AWARE.0);
const WRITE_FLAGS: SET_DISPLAY_CONFIG_FLAGS = SET_DISPLAY_CONFIG_FLAGS(
    SDC_USE_SUPPLIED_DISPLAY_CONFIG.0 | SDC_VIRTUAL_MODE_AWARE.0 | SDC_VIRTUAL_REFRESH_RATE_AWARE.0,
);
const PATH_ACTIVE: u32 = 1;
const PATH_SUPPORT_VIRTUAL_MODE: u32 = 8;

pub(super) fn status(code: i32) -> Result<()> {
    WIN32_ERROR(code as u32).ok()?;
    Ok(())
}

fn header<T>(
    kind: DISPLAYCONFIG_DEVICE_INFO_TYPE,
    adapter: LUID,
    id: u32,
) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: kind,
        size: size_of::<T>() as u32,
        adapterId: adapter,
        id,
    }
}

fn target_identity(
    target: DISPLAYCONFIG_PATH_TARGET_INFO,
) -> Result<(String, DISPLAYCONFIG_TARGET_DEVICE_NAME)> {
    let mut adapter = DISPLAYCONFIG_ADAPTER_NAME {
        header: header::<DISPLAYCONFIG_ADAPTER_NAME>(
            DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
            target.adapterId,
            0,
        ),
        ..Default::default()
    };
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: header::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(
            DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            target.adapterId,
            target.id,
        ),
        ..Default::default()
    };
    unsafe {
        status(DisplayConfigGetDeviceInfo(&mut adapter.header))
            .context("Query CCD adapter path")?;
        status(DisplayConfigGetDeviceInfo(&mut name.header)).context("Query CCD monitor path")?;
    }
    Ok((
        adapter_instance(&utf16(&adapter.adapterDevicePath)?)
            .context("Resolve CCD adapter identity")?,
        name,
    ))
}

fn luid(value: LUID) -> u64 {
    u64::from(value.LowPart) | (u64::from(value.HighPart as u32) << 32)
}

struct ModeIndexes {
    source: Option<usize>,
    target: Option<usize>,
    desktop: Option<usize>,
}

fn mode_indexes(path: &DISPLAYCONFIG_PATH_INFO) -> ModeIndexes {
    let source = unsafe { path.sourceInfo.Anonymous.modeInfoIdx };
    let target = unsafe { path.targetInfo.Anonymous.modeInfoIdx };
    if path.flags & PATH_SUPPORT_VIRTUAL_MODE == 0 {
        return ModeIndexes {
            source: (source != u32::MAX).then_some(source as usize),
            target: (target != u32::MAX).then_some(target as usize),
            desktop: None,
        };
    }
    let index = |part: u32| (part != 0xffff).then_some(part as usize);
    ModeIndexes {
        source: index(source >> 16),
        target: index(target >> 16),
        desktop: index(target & 0xffff),
    }
}

pub struct Config {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

impl Config {
    fn query(kind: QUERY_DISPLAY_CONFIG_FLAGS) -> Result<Self> {
        let flags = kind | READ_FLAGS;
        for _ in 0..6 {
            let (mut path_count, mut mode_count) = (0, 0);
            unsafe { GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count).ok() }
                .context("Size CCD topology")?;
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
            let mut database_topology = DISPLAYCONFIG_TOPOLOGY_ID::default();
            let code = unsafe {
                QueryDisplayConfig(
                    flags,
                    &mut path_count,
                    paths.as_mut_ptr(),
                    &mut mode_count,
                    modes.as_mut_ptr(),
                    (kind == QDC_DATABASE_CURRENT).then_some(&mut database_topology),
                )
            };
            if code == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            code.ok().context("Query CCD topology")?;
            paths.truncate(path_count as usize);
            modes.truncate(mode_count as usize);
            return Ok(Self { paths, modes });
        }
        bail!("CCD topology changed during six consecutive queries");
    }

    pub fn active() -> Result<Self> {
        Self::query(QDC_ONLY_ACTIVE_PATHS)
    }

    pub fn saved() -> Result<Self> {
        Self::query(QDC_DATABASE_CURRENT)
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let paths = self
            .paths
            .iter()
            .map(|path| self.path(path))
            .collect::<Result<_>>()?;
        Ok(Snapshot { paths })
    }

    fn mode(
        &self,
        index: Option<usize>,
        expected: DISPLAYCONFIG_MODE_INFO_TYPE,
        adapter: LUID,
        id: u32,
    ) -> Result<&DISPLAYCONFIG_MODE_INFO> {
        let mode = index
            .and_then(|index| self.modes.get(index))
            .context("CCD path is missing its mode")?;
        ensure!(
            mode.infoType == expected && mode.adapterId == adapter && mode.id == id,
            "CCD mode does not identify its path endpoint"
        );
        Ok(mode)
    }

    fn path(&self, path: &DISPLAYCONFIG_PATH_INFO) -> Result<Path> {
        ensure!(
            path.flags & PATH_ACTIVE != 0,
            "Unexpected inactive path in active CCD layout"
        );
        let source = path.sourceInfo;
        let target = path.targetInfo;
        let indexes = mode_indexes(path);
        let source_mode = unsafe {
            self.mode(
                indexes.source,
                DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
                source.adapterId,
                source.id,
            )?
            .Anonymous
            .sourceMode
        };
        let signal = unsafe {
            self.mode(
                indexes.target,
                DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
                target.adapterId,
                target.id,
            )?
            .Anonymous
            .targetMode
            .targetVideoSignalInfo
        };

        // Desktop-image entries describe the image within the source surface.
        // Moving an extended display only edits the source's virtual-screen origin.
        let desktop: Option<Value> = indexes
            .desktop
            .map(|index| -> Result<_> {
                let mode = self
                    .modes
                    .get(index)
                    .context("Missing CCD desktop-image mode")?;
                ensure!(
                    mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE,
                    "Invalid CCD desktop-image mode"
                );
                let value = unsafe { mode.Anonymous.desktopImageInfo };
                let region = value.DesktopImageRegion;
                let clip = value.DesktopImageClip;
                Ok(json!({
                    "size": [value.PathSourceSize.x, value.PathSourceSize.y],
                    "region": [region.left, region.top, region.right, region.bottom],
                    "clip": [clip.left, clip.top, clip.right, clip.bottom]
                }))
            })
            .transpose()?;
        let (adapter_instance, name) = target_identity(target)?;
        let monitor_path = utf16(&name.monitorDevicePath)?;
        let mut source_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: header::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(
                DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                source.adapterId,
                source.id,
            ),
            ..Default::default()
        };
        status(unsafe { DisplayConfigGetDeviceInfo(&mut source_name.header) })
            .context("Query CCD source name")?;
        let gdi_name = utf16(&source_name.viewGdiDeviceName)?;
        ensure!(
            source_mode.width > 0 && source_mode.height > 0,
            "CCD path has an empty source mode"
        );
        Ok(Path {
            adapter_instance,
            monitor_path,
            gdi_name,
            connector: name.connectorInstance,
            edid: (unsafe { name.flags.Anonymous.value } & 4 != 0)
                .then_some((name.edidManufactureId, name.edidProductCodeId)),
            output_technology: name.outputTechnology.0,
            available: target.targetAvailable.as_bool(),
            clone_group: (path.flags & PATH_SUPPORT_VIRTUAL_MODE != 0)
                .then_some((unsafe { source.Anonymous.modeInfoIdx } & 0xffff) as u16)
                .filter(|group| *group != u16::MAX),
            source: (luid(source.adapterId), source.id),
            target: (luid(target.adapterId), target.id),
            bounds: Rect {
                x: source_mode.position.x,
                y: source_mode.position.y,
                width: source_mode.width,
                height: source_mode.height,
            },
            mode: json!({
                "pathFlags": path.flags,
                "pixelFormat": source_mode.pixelFormat.0,
                "outputTechnology": target.outputTechnology.0,
                "rotation": target.rotation.0,
                "signalScaling": target.scaling.0,
                "targetAvailable": target.targetAvailable.as_bool(),
                "refresh": [target.refreshRate.Numerator, target.refreshRate.Denominator],
                "scanline": target.scanLineOrdering.0,
                "signal": {
                    "pixelRate": signal.pixelRate,
                    "hSync": [signal.hSyncFreq.Numerator, signal.hSyncFreq.Denominator],
                    "vSync": [signal.vSyncFreq.Numerator, signal.vSyncFreq.Denominator],
                    "size": [signal.activeSize.cx, signal.activeSize.cy],
                    "total": [signal.totalSize.cx, signal.totalSize.cy],
                    "standard": unsafe { signal.Anonymous.videoStandard },
                    "scanline": signal.scanLineOrdering.0,
                },
                "desktopImage": desktop,
            }),
        })
    }

    pub fn move_source(
        &mut self,
        path: &Path,
        position: (i32, i32),
        allow_shared: bool,
    ) -> Result<()> {
        let selected = self
            .paths
            .iter()
            .find(|target| (luid(target.targetInfo.adapterId), target.targetInfo.id) == path.target)
            .context("Hidden target vanished before placement")?;
        let endpoint =
            |path: &DISPLAYCONFIG_PATH_INFO| (luid(path.sourceInfo.adapterId), path.sourceInfo.id);
        ensure!(
            endpoint(selected) == path.source,
            "CCD source identity changed"
        );
        let group = self
            .paths
            .iter()
            .filter(|candidate| endpoint(candidate) == path.source);
        ensure!(
            allow_shared || group.clone().count() == 1,
            "The Backstage source is shared"
        );
        for candidate in group {
            let index = mode_indexes(candidate)
                .source
                .context("CCD target has no source mode")?;
            let mode = self
                .modes
                .get_mut(index)
                .context("CCD source mode index is out of bounds")?;
            ensure!(
                mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                    && (luid(mode.adapterId), mode.id) == path.source,
                "The CCD source mode does not match the selected path"
            );
            mode.Anonymous.sourceMode.position.x = position.0;
            mode.Anonymous.sourceMode.position.y = position.1;
        }
        Ok(())
    }

    pub fn set(&self, flags: SET_DISPLAY_CONFIG_FLAGS) -> i32 {
        unsafe { SetDisplayConfig(Some(&self.paths), Some(&self.modes), WRITE_FLAGS | flags) }
    }
}

pub(super) fn verify_gdi(path: &Path) -> Result<bool> {
    let point = POINT {
        x: path.bounds.x,
        y: path.bounds.y,
    };
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONULL) };
    if monitor.is_invalid() {
        return Ok(false);
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo).ok()? };
    let bounds = info.monitorInfo.rcMonitor;
    Ok(utf16(&info.szDevice)?.eq_ignore_ascii_case(&path.gdi_name)
        && (bounds.left, bounds.top) == (path.bounds.x, path.bounds.y)
        && i64::from(bounds.right) - i64::from(bounds.left) == i64::from(path.bounds.width)
        && i64::from(bounds.bottom) - i64::from(bounds.top) == i64::from(path.bounds.height))
}
