use crate::device::{Session, adapter_instance, utf16};
use crate::topology::{Path, Rect, Snapshot, candidates};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::mem::size_of;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Shell::GetScaleFactorForMonitor;

const READ_FLAGS: QUERY_DISPLAY_CONFIG_FLAGS =
    QUERY_DISPLAY_CONFIG_FLAGS(QDC_VIRTUAL_MODE_AWARE.0 | QDC_VIRTUAL_REFRESH_RATE_AWARE.0);
const WRITE_FLAGS: SET_DISPLAY_CONFIG_FLAGS = SET_DISPLAY_CONFIG_FLAGS(
    SDC_USE_SUPPLIED_DISPLAY_CONFIG.0 | SDC_VIRTUAL_MODE_AWARE.0 | SDC_VIRTUAL_REFRESH_RATE_AWARE.0,
);
const PATH_ACTIVE: u32 = 1;
const PATH_SUPPORT_VIRTUAL_MODE: u32 = 8;

fn status(code: i32) -> Result<()> {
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

fn target_adapter(target: DISPLAYCONFIG_PATH_TARGET_INFO) -> Result<String> {
    let mut adapter = DISPLAYCONFIG_ADAPTER_NAME {
        header: header::<DISPLAYCONFIG_ADAPTER_NAME>(
            DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
            target.adapterId,
            0,
        ),
        ..Default::default()
    };
    unsafe { status(DisplayConfigGetDeviceInfo(&mut adapter.header)) }
        .context("Query CCD adapter path")?;
    adapter_instance(&utf16(&adapter.adapterDevicePath)?).context("Resolve CCD adapter identity")
}

fn target_name(target: DISPLAYCONFIG_PATH_TARGET_INFO) -> Result<DISPLAYCONFIG_TARGET_DEVICE_NAME> {
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: header::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(
            DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            target.adapterId,
            target.id,
        ),
        ..Default::default()
    };
    unsafe { status(DisplayConfigGetDeviceInfo(&mut name.header)) }
        .context("Query CCD monitor path")?;
    Ok(name)
}

fn target_identity(target: DISPLAYCONFIG_PATH_TARGET_INFO) -> Result<(String, String)> {
    Ok((
        target_adapter(target)?,
        utf16(&target_name(target)?.monitorDevicePath)?,
    ))
}

fn luid(value: LUID) -> u64 {
    u64::from(value.LowPart) | (u64::from(value.HighPart as u32) << 32)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ModeIndexes {
    source: usize,
    target: usize,
    desktop: Option<usize>,
}

fn mode_indexes(
    path: &DISPLAYCONFIG_PATH_INFO,
    modes: &[DISPLAYCONFIG_MODE_INFO],
) -> Result<ModeIndexes> {
    let source = unsafe { path.sourceInfo.Anonymous.modeInfoIdx };
    let target = unsafe { path.targetInfo.Anonymous.modeInfoIdx };
    let endpoint = |index, kind, adapter, id| {
        modes
            .get(index)
            .is_some_and(|mode: &DISPLAYCONFIG_MODE_INFO| {
                mode.infoType == kind && mode.adapterId == adapter && mode.id == id
            })
    };
    let verify = |indexes: ModeIndexes| {
        (endpoint(
            indexes.source,
            DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
            path.sourceInfo.adapterId,
            path.sourceInfo.id,
        ) && endpoint(
            indexes.target,
            DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
            path.targetInfo.adapterId,
            path.targetInfo.id,
        ) && indexes.desktop.is_none_or(|index| {
            // CCD associates an image with this path without specifying one
            // endpoint for the image record's source-or-target identity.
            endpoint(
                index,
                DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE,
                path.sourceInfo.adapterId,
                path.sourceInfo.id,
            ) || endpoint(
                index,
                DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE,
                path.targetInfo.adapterId,
                path.targetInfo.id,
            )
        }))
        .then_some(indexes)
    };
    let part = |value| (value != u32::from(u16::MAX)).then_some(value as usize);
    let packed = || {
        verify(ModeIndexes {
            source: part(source >> 16)?,
            target: part(target >> 16)?,
            desktop: part(target & 0xffff),
        })
    };
    if path.flags & PATH_SUPPORT_VIRTUAL_MODE != 0 {
        return packed().context("Invalid virtual CCD path modes");
    }

    let legacy = (source != u32::MAX && target != u32::MAX)
        .then_some(ModeIndexes {
            source: source as usize,
            target: target as usize,
            desktop: None,
        })
        .and_then(verify);
    // Virtual-aware queries can return packed indexes even for paths that
    // lack SUPPORT_VIRTUAL_MODE. Resolve both interpretations using the
    // returned mode table and reject ambiguity.
    match (legacy, packed()) {
        (Some(indexes), None) | (None, Some(indexes)) => Ok(indexes),
        (Some(legacy), Some(packed)) if legacy == packed => Ok(legacy),
        (Some(_), Some(_)) => bail!("Ambiguous CCD path mode indexes"),
        (None, None) => bail!("CCD path modes do not identify their endpoints"),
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

    pub fn available_hidden(instance: &str) -> Result<Vec<String>> {
        let mut available = Vec::new();
        let all = Self::query(QDC_ALL_PATHS)?;
        for path in all
            .paths
            .into_iter()
            .filter(|path| path.targetInfo.targetAvailable.as_bool())
        {
            let (adapter, monitor) = target_identity(path.targetInfo)?;
            if adapter.eq_ignore_ascii_case(instance) && !available.contains(&monitor) {
                available.push(monitor);
            }
        }
        Ok(available)
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let paths = self
            .paths
            .iter()
            .map(|path| self.path(path))
            .collect::<Result<_>>()?;
        Ok(Snapshot { paths })
    }

    #[cfg(feature = "e1-frames")]
    pub(crate) fn verify_e1_q35_console(
        &self,
        snapshot: &Snapshot,
        driver: &str,
        proof: &crate::topology::Q35ConsoleProof,
    ) -> Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
        let originals = snapshot.originals(driver);
        let [path] = originals.as_slice() else {
            bail!("Expected the single independently pinned Q35 console path");
        };
        let inventory = self.target_inventory(&proof.adapter_instance)?;
        let [target] = inventory.as_slice() else {
            bail!("The independently pinned Q35 adapter does not have exactly one active target");
        };
        let monitor = verified_monitor(path)?;
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo).ok()? };
        ensure!(
            info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0
                && proof.matches(
                    path,
                    &target["nameOutputTechnology"],
                    &utf16(&info.szDevice)?
                ),
            "The active Q35 console differs from the independently pinned CCD and GDI proof"
        );
        Ok(())
    }

    #[cfg(feature = "e1-frames")]
    pub(crate) fn require_e1_capture_scope(&self, expected: Option<(u64, u32)>) -> Result<()> {
        use crate::topology::{CaptureTechnology, allows_e1_capture};
        let classify = |technology| match technology {
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI => CaptureTechnology::Hdmi,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL => CaptureTechnology::Indirect,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_MIRACAST => CaptureTechnology::Miracast,
            _ => CaptureTechnology::Other,
        };
        let mut owned = 0;
        for path in &self.paths {
            let target = path.targetInfo;
            let mut base = DISPLAYCONFIG_TARGET_BASE_TYPE {
                header: header::<DISPLAYCONFIG_TARGET_BASE_TYPE>(
                    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_BASE_TYPE,
                    target.adapterId,
                    target.id,
                ),
                ..Default::default()
            };
            unsafe { status(DisplayConfigGetDeviceInfo(&mut base.header)) }
                .context("Query the base output technology for the E1 capture scope")?;
            let adapter = luid(target.adapterId);
            let is_owned = expected == Some((adapter, target.id));
            ensure!(
                allows_e1_capture(
                    is_owned,
                    classify(target.outputTechnology),
                    classify(base.baseOutputTechnology),
                ),
                "The active CCD layout has a different indirect-output scope (adapter LUID {adapter:#x}, target {}, owned {is_owned}, path technology {}, base technology {})",
                target.id,
                target.outputTechnology.0,
                base.baseOutputTechnology.0,
            );
            owned += usize::from(is_owned);
        }
        ensure!(
            owned == usize::from(expected.is_some()),
            "The exact E1 capture target is absent or ambiguous"
        );
        Ok(())
    }

    pub fn target_inventory(&self, instance: &str) -> Result<Vec<Value>> {
        let mut observations = Vec::new();
        for path in &self.paths {
            let source = path.sourceInfo;
            let target = path.targetInfo;
            let adapter = target_adapter(target)?;
            if !adapter.eq_ignore_ascii_case(instance) {
                continue;
            }
            let name = target_name(target)?;
            let name_flags = unsafe { name.flags.Anonymous.value };
            let bounds = mode_indexes(path, &self.modes).map(|indexes| {
                let mode = unsafe { self.modes[indexes.source].Anonymous.sourceMode };
                Rect {
                    x: mode.position.x,
                    y: mode.position.y,
                    width: mode.width,
                    height: mode.height,
                }
            });
            observations.push(json!({
                "adapterInstance": adapter,
                "source": [luid(source.adapterId), u64::from(source.id)],
                "target": [luid(target.adapterId), u64::from(target.id)],
                "pathFlags": path.flags,
                "sourceStatusFlags": source.statusFlags,
                "targetStatusFlags": target.statusFlags,
                "sourceModeIndexWord": unsafe { source.Anonymous.modeInfoIdx },
                "targetModeIndexWord": unsafe { target.Anonymous.modeInfoIdx },
                "pathOutputTechnology": target.outputTechnology.0,
                "nameOutputTechnology": name.outputTechnology.0,
                "nameFlags": name_flags,
                "edidIdsValid": name_flags & 4 != 0,
                "edidManufactureId": name.edidManufactureId,
                "edidProductCodeId": name.edidProductCodeId,
                "connectorInstance": name.connectorInstance,
                "targetAvailable": target.targetAvailable.as_bool(),
                "monitorPath": utf16(&name.monitorDevicePath)?,
                "bounds": bounds.as_ref().ok(),
                "boundsError": bounds.as_ref().err().map(|error| format!("{error:#}")),
            }));
        }
        Ok(observations)
    }

    fn path(&self, path: &DISPLAYCONFIG_PATH_INFO) -> Result<Path> {
        ensure!(
            path.flags & PATH_ACTIVE != 0,
            "Unexpected inactive path in active CCD layout"
        );
        let source = path.sourceInfo;
        let target = path.targetInfo;
        let indexes = mode_indexes(path, &self.modes)?;
        let source_mode = unsafe { self.modes[indexes.source].Anonymous.sourceMode };
        let signal = unsafe {
            self.modes[indexes.target]
                .Anonymous
                .targetMode
                .targetVideoSignalInfo
        };

        // Desktop-image entries describe the image within the source surface.
        // Moving an extended display only edits the source's virtual-screen origin.
        let desktop: Option<Value> = indexes.desktop.map(|index| {
            let value = unsafe { self.modes[index].Anonymous.desktopImageInfo };
            let region = value.DesktopImageRegion;
            let clip = value.DesktopImageClip;
            json!({
                "size": [value.PathSourceSize.x, value.PathSourceSize.y],
                "region": [region.left, region.top, region.right, region.bottom],
                "clip": [clip.left, clip.top, clip.right, clip.bottom]
            })
        });
        let (adapter_instance, monitor_path) = target_identity(target)?;
        ensure!(
            source_mode.width > 0 && source_mode.height > 0,
            "CCD path has an empty source mode"
        );
        Ok(Path {
            adapter_instance,
            monitor_path,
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

    fn move_source(&mut self, path: &Path, position: (i32, i32)) -> Result<()> {
        let selected = self
            .paths
            .iter()
            .find(|target| (luid(target.targetInfo.adapterId), target.targetInfo.id) == path.target)
            .context("Hidden target vanished before placement")?;
        let index = mode_indexes(selected, &self.modes)?.source;
        let mut references = 0;
        for path in &self.paths {
            references += usize::from(mode_indexes(path, &self.modes)?.source == index);
        }
        ensure!(
            references == 1,
            "The hidden source mode is referenced by another CCD path"
        );
        let mode = self
            .modes
            .get_mut(index)
            .context("Hidden source mode index is out of bounds")?;
        ensure!(
            mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                && (luid(mode.adapterId), mode.id) == path.source,
            "The hidden source mode does not match the selected path"
        );
        mode.Anonymous.sourceMode.position.x = position.0;
        mode.Anonymous.sourceMode.position.y = position.1;
        Ok(())
    }

    fn set(&self, flags: SET_DISPLAY_CONFIG_FLAGS) -> i32 {
        // Keep the original path unions paired with the virtual-aware query.
        unsafe { SetDisplayConfig(Some(&self.paths), Some(&self.modes), WRITE_FLAGS | flags) }
    }
}

fn verified_monitor(path: &Path) -> Result<HMONITOR> {
    let point = POINT {
        x: path.bounds.x,
        y: path.bounds.y,
    };
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONULL) };
    ensure!(
        !monitor.is_invalid(),
        "No monitor at the extended target's source origin"
    );
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(monitor, &mut info).ok()? };
    let bounds = info.rcMonitor;
    ensure!(
        (bounds.left, bounds.top) == (path.bounds.x, path.bounds.y)
            && i64::from(bounds.right) - i64::from(bounds.left) == i64::from(path.bounds.width)
            && i64::from(bounds.bottom) - i64::from(bounds.top) == i64::from(path.bounds.height),
        "Monitor geometry does not match the pinned extended target"
    );
    Ok(monitor)
}

#[cfg(any(feature = "e1-frames", feature = "e3-probe"))]
pub(crate) fn require_nonprimary_monitor(path: &Path) -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
    let monitor = verified_monitor(path)?;
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(monitor, &mut info).ok()? };
    ensure!(
        info.dwFlags & MONITORINFOF_PRIMARY == 0,
        "The verified output is the primary monitor"
    );
    Ok(())
}

pub fn scale(path: &Path) -> Result<i32> {
    Ok(unsafe { GetScaleFactorForMonitor(verified_monitor(path)?) }
        .context("GetScaleFactorForMonitor")?
        .0)
}

/// Sample the actual per-monitor-aware HWND DPI independently of the shell
/// scale. The probe window is disabled and invisible throughout its lifetime.
pub fn window_dpi(path: &Path) -> Result<u32> {
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_DISABLED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::w;

    let monitor = verified_monitor(path)?;
    let window = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!(""),
            WS_POPUP | WS_DISABLED,
            path.bounds.x,
            path.bounds.y,
            2,
            2,
            None,
            None,
            None,
            None,
        )
    }
    .context("Create the hidden DPI probe window")?;
    let actual_monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONULL) };
    let dpi = unsafe { GetDpiForWindow(window) };
    unsafe { DestroyWindow(window) }.context("Destroy the DPI probe window")?;
    ensure!(
        actual_monitor == monitor && dpi > 0,
        "DPI probe window did not resolve to the verified monitor"
    );
    Ok(dpi)
}

pub struct Placement {
    pub shared: u32,
    pub position: (i32, i32),
    pub persisted: bool,
    pub saved_before_write: Snapshot,
}

/// Move only the trial's leased source. Windows removes that source when the
/// protected trial releases the lease, after which both original snapshots are
/// independently checked by the installer and trial controller.
#[cfg(feature = "e3-probe")]
pub(crate) fn temporary_wider_e3_edge(
    instance: &str,
    initial: &Snapshot,
    initial_saved: &Snapshot,
) -> Result<(Snapshot, Snapshot, Snapshot, Snapshot)> {
    use crate::topology::{DIAGNOSTIC_LEASE, wider_e3_edge};

    let _lock = crate::run::ExperimentLock::topology_write()?;
    Session::read()?.require_console()?;
    let mut config = Config::active()?;
    let active_before = config.snapshot()?;
    let saved_before = Config::saved()?.snapshot()?;
    active_before.check_originals(initial, instance)?;
    saved_before.check_originals(initial_saved, instance)?;
    let expected = wider_e3_edge(&active_before, instance)?;
    let owned = active_before.layout_target(instance)?;
    config.move_source(owned, (DIAGNOSTIC_LEASE.x, DIAGNOSTIC_LEASE.y))?;
    status(config.set(SDC_VALIDATE)).context("Validate the temporary E3 diagnostic source")?;
    Session::read()?.require_console()?;
    ensure!(
        Config::active()?.snapshot()? == active_before
            && Config::saved()?.snapshot()? == saved_before,
        "Active or saved topology changed before the exact diagnostic write"
    );
    status(config.set(SDC_APPLY)).context("Apply only the temporary E3 diagnostic source")?;
    let active_after = Config::active()?.snapshot()?;
    let saved_after = Config::saved()?.snapshot()?;
    ensure!(
        active_after == expected && saved_after == saved_before,
        "Diagnostic topology readback changed an unrelated or saved path"
    );
    verified_monitor(active_after.layout_target(instance)?)?;
    Session::read()?.require_console()?;
    Ok((active_before, active_after, saved_before, saved_after))
}

pub fn place_smallest_edge(
    before: &Snapshot,
    saved_baseline: &Snapshot,
    instance: &str,
) -> Result<Placement> {
    Session::read()?.require_console()?;
    let mut config = Config::active()?;
    ensure!(
        config.snapshot()? == *before,
        "CCD topology changed before validating placement"
    );
    let saved_initial = Config::saved()?.snapshot()?;
    let can_persist = before.can_persist(&saved_initial, saved_baseline, instance);
    let hidden = before.layout_target(instance)?;
    let originals = before.originals(instance);
    let max = hidden.bounds.width.max(hidden.bounds.height);
    for shared in 1..=max {
        for position in candidates(hidden.bounds, &originals, shared) {
            config.move_source(hidden, position)?;
            let result = config.set(SDC_VALIDATE);
            if result == ERROR_BAD_CONFIGURATION.0 as i32 {
                continue;
            }
            status(result).context("SetDisplayConfig SDC_VALIDATE")?;
            Session::read()?.require_console()?;
            let mut fresh = Config::active()?;
            ensure!(
                fresh.snapshot()? == *before,
                "CCD topology changed before applying placement"
            );
            fresh.move_source(hidden, position)?;
            ensure!(
                Config::active()?.snapshot()? == *before,
                "CCD topology changed before applying placement"
            );
            let saved_before_write = Config::saved()?.snapshot()?;
            let persisted =
                can_persist && before.can_persist(&saved_before_write, saved_baseline, instance);
            Session::read()?.require_console()?;
            let flags = if persisted {
                SDC_APPLY | SDC_SAVE_TO_DATABASE
            } else {
                SDC_APPLY
            };
            status(fresh.set(flags)).context("SetDisplayConfig placement")?;
            return Ok(Placement {
                shared,
                position,
                persisted,
                saved_before_write,
            });
        }
    }
    bail!("CCD rejected every nonoverlapping edge candidate");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorded_config(source: u32, target: u32) -> Config {
        let adapter = LUID {
            LowPart: 0x7198,
            HighPart: 0,
        };
        let mut path = DISPLAYCONFIG_PATH_INFO {
            flags: PATH_ACTIVE,
            ..Default::default()
        };
        path.sourceInfo.adapterId = adapter;
        path.sourceInfo.Anonymous.modeInfoIdx = source;
        path.targetInfo.adapterId = adapter;
        path.targetInfo.Anonymous.modeInfoIdx = target;
        let mut source_mode = DISPLAYCONFIG_MODE_INFO {
            adapterId: adapter,
            infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
            ..Default::default()
        };
        source_mode.Anonymous.sourceMode.width = 1024;
        source_mode.Anonymous.sourceMode.height = 768;
        Config {
            paths: vec![path],
            modes: vec![
                DISPLAYCONFIG_MODE_INFO {
                    adapterId: adapter,
                    infoType: DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
                    ..Default::default()
                },
                source_mode,
            ],
        }
    }

    #[test]
    fn virtual_aware_arm_capture_keeps_packed_path_words_when_moving_source() {
        // QDC_ONLY_ACTIVE_PATHS | QDC_VIRTUAL_MODE_AWARE on the ARM64 console.
        let mut config = recorded_config(0x0001_ffff, 0x0000_ffff);
        let selected = Path {
            adapter_instance: String::new(),
            monitor_path: String::new(),
            source: (0x7198, 0),
            target: (0x7198, 0),
            bounds: Rect {
                x: 0,
                y: 0,
                width: 1024,
                height: 768,
            },
            mode: Value::Null,
        };
        config.move_source(&selected, (1024, 0)).unwrap();
        let path = config.paths[0];
        assert_eq!(path.flags, PATH_ACTIVE);
        assert_eq!(
            unsafe { path.sourceInfo.Anonymous.modeInfoIdx },
            0x0001_ffff
        );
        assert_eq!(
            unsafe { path.targetInfo.Anonymous.modeInfoIdx },
            0x0000_ffff
        );
        assert_eq!(
            unsafe { config.modes[1].Anonymous.sourceMode.position.x },
            1024
        );
        assert_eq!(unsafe { config.modes[1].Anonymous.sourceMode.width }, 1024);
    }

    #[test]
    fn accepts_plain_capture_and_rejects_malformed_or_wrong_endpoint_modes() {
        let mut plain = recorded_config(1, 0);
        let indexes = mode_indexes(&plain.paths[0], &plain.modes).unwrap();
        assert_eq!(
            (indexes.source, indexes.target, indexes.desktop),
            (1, 0, None)
        );
        plain.paths[0].flags |= PATH_SUPPORT_VIRTUAL_MODE;
        assert!(mode_indexes(&plain.paths[0], &plain.modes).is_err());

        let mut packed = recorded_config(0x0001_ffff, 0x0000_ffff);
        packed.modes[0].id = 2;
        assert!(mode_indexes(&packed.paths[0], &packed.modes).is_err());
        let invalid_desktop = recorded_config(0x0001_ffff, 0x0000_0001);
        assert!(mode_indexes(&invalid_desktop.paths[0], &invalid_desktop.modes).is_err());
    }

    #[test]
    fn desktop_index_requires_an_image_for_the_same_path() {
        let mut config = recorded_config(0x0001_ffff, 0x0000_0002);
        config.paths[0].flags |= PATH_SUPPORT_VIRTUAL_MODE;
        let adapter = config.paths[0].targetInfo.adapterId;
        config.modes.push(DISPLAYCONFIG_MODE_INFO {
            adapterId: adapter,
            infoType: DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE,
            ..Default::default()
        });
        assert_eq!(
            mode_indexes(&config.paths[0], &config.modes)
                .unwrap()
                .desktop,
            Some(2)
        );

        config.modes[2].adapterId.LowPart += 1;
        assert!(mode_indexes(&config.paths[0], &config.modes).is_err());
        config.paths[0].targetInfo.Anonymous.modeInfoIdx = 0x0000_ffff;
        assert_eq!(
            mode_indexes(&config.paths[0], &config.modes)
                .unwrap()
                .desktop,
            None
        );
    }
}
