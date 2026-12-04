use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    fn horizontal(self) -> (i64, i64) {
        let x = i64::from(self.x);
        (x, x + i64::from(self.width))
    }

    fn vertical(self) -> (i64, i64) {
        let y = i64::from(self.y);
        (y, y + i64::from(self.height))
    }

    fn shared_edge(self, other: Self) -> i64 {
        let (left, right) = self.horizontal();
        let (top, bottom) = self.vertical();
        let (other_left, other_right) = other.horizontal();
        let (other_top, other_bottom) = other.vertical();
        if right == other_left || left == other_right {
            (bottom.min(other_bottom) - top.max(other_top)).max(0)
        } else if bottom == other_top || top == other_bottom {
            (right.min(other_right) - left.max(other_left)).max(0)
        } else {
            0
        }
    }

    fn overlaps(self, other: Self) -> bool {
        let (a_left, a_right) = self.horizontal();
        let (a_top, a_bottom) = self.vertical();
        let (b_left, b_right) = other.horizontal();
        let (b_top, b_bottom) = other.vertical();
        a_left.max(b_left) < a_right.min(b_right) && a_top.max(b_top) < a_bottom.min(b_bottom)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Path {
    pub adapter_instance: String,
    pub monitor_path: String,
    pub source: (u64, u32),
    pub target: (u64, u32),
    pub bounds: Rect,
    pub mode: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Snapshot {
    pub paths: Vec<Path>,
}

#[cfg(feature = "e1-frames")]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Q35ConsoleProof {
    pub adapter_instance: String,
    monitor_path: String,
    gdi_name: String,
    target_id: u32,
    path_output_technology: i32,
    name_output_technology: i32,
    driver_inf: String,
}

#[cfg(feature = "e1-frames")]
impl Q35ConsoleProof {
    pub(crate) fn matches(&self, path: &Path, name_technology: &Value, gdi_name: &str) -> bool {
        let adapter = self.adapter_instance.to_ascii_uppercase();
        let monitor = self.monitor_path.to_ascii_uppercase();
        adapter
            .strip_prefix(r"PCI\VEN_1234&DEV_1111&SUBSYS_11001AF4&REV_02\")
            .is_some_and(|suffix| {
                !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_hexdigit() || b == b'&')
            })
            && monitor.starts_with(r"\\?\DISPLAY#DEFAULT_MONITOR#")
            && monitor.ends_with("#{E6F07B5F-EE97-4A90-B076-33F57BF4EAA7}")
            && self
                .adapter_instance
                .eq_ignore_ascii_case(&path.adapter_instance)
            && self.monitor_path.eq_ignore_ascii_case(&path.monitor_path)
            && self.gdi_name.eq_ignore_ascii_case(gdi_name)
            && self.target_id == path.target.1
            && path.source.0 == path.target.0
            && path.mode["pathFlags"]
                .as_u64()
                .is_some_and(|flags| flags & 1 != 0)
            && path.mode["targetAvailable"] == true
            && self.driver_inf.eq_ignore_ascii_case("display.inf")
            && self.path_output_technology == -1
            && self.name_output_technology == -1
            && path.mode["outputTechnology"] == self.path_output_technology
            && *name_technology == self.name_output_technology
            && (path.bounds.x, path.bounds.y) == (0, 0)
    }
}

#[cfg(feature = "e1-frames")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaptureTechnology {
    Hdmi,
    Indirect,
    Miracast,
    Other,
}

#[cfg(feature = "e1-frames")]
pub(crate) fn allows_e1_capture(
    owned: bool,
    path: CaptureTechnology,
    base: CaptureTechnology,
) -> bool {
    use CaptureTechnology::{Hdmi, Indirect, Miracast};
    if owned {
        // Backstage's monitor descriptor advertises HDMI. The independent
        // base type must still identify this as an indirect display.
        matches!(path, Indirect | Hdmi) && base == Indirect
    } else {
        ![path, base]
            .iter()
            .any(|technology| matches!(technology, Indirect | Miracast))
    }
}

impl Snapshot {
    pub fn originals(&self, instance: &str) -> Vec<&Path> {
        self.paths
            .iter()
            .filter(|path| !path.adapter_instance.eq_ignore_ascii_case(instance))
            .collect()
    }

    pub fn check_originals(&self, baseline: &Self, instance: &str) -> Result<()> {
        ensure!(
            self.originals(instance) == baseline.originals(instance),
            "Original console paths, path order or placement changed"
        );
        Ok(())
    }

    pub fn can_persist(&self, saved: &Self, saved_baseline: &Self, instance: &str) -> bool {
        self.originals(instance) == saved.originals(instance)
            && saved.originals(instance) == saved_baseline.originals(instance)
    }

    pub fn check_restored(
        &self,
        saved: &Self,
        baseline: &Self,
        saved_baseline: &Self,
    ) -> Result<()> {
        ensure!(
            self == baseline,
            "Original active CCD topology did not return"
        );
        ensure!(
            saved == saved_baseline,
            "Original saved CCD topology did not return"
        );
        Ok(())
    }

    pub fn layout_target(&self, instance: &str) -> Result<&Path> {
        let mut hidden = self
            .paths
            .iter()
            .filter(|path| path.adapter_instance.eq_ignore_ascii_case(instance));
        let path = hidden
            .next()
            .ok_or_else(|| anyhow::anyhow!("Backstage target is inactive"))?;
        ensure!(
            hidden.next().is_none(),
            "Multiple Backstage paths are active"
        );
        let originals = self.originals(instance);
        ensure!(!originals.is_empty(), "Backstage is the only active target");
        ensure!(
            originals
                .iter()
                .all(|original| original.source != path.source
                    && !original.bounds.overlaps(path.bounds)),
            "Backstage shares a console source or desktop region"
        );
        Ok(path)
    }
}

#[cfg(any(test, all(windows, feature = "e3-probe")))]
pub(crate) const DIAGNOSTIC_CONSOLE: Rect = Rect {
    x: 0,
    y: 0,
    width: 1024,
    height: 768,
};

#[cfg(any(test, all(windows, feature = "e3-probe")))]
pub(crate) const DIAGNOSTIC_LEASE: Rect = Rect {
    x: -1920,
    y: -1016,
    width: 1920,
    height: 1080,
};

#[cfg(any(test, all(windows, feature = "e3-probe")))]
pub(crate) fn wider_e3_edge(before: &Snapshot, instance: &str) -> Result<Snapshot> {
    let hidden = before.layout_target(instance)?;
    let originals = before.originals(instance);
    ensure!(
        originals.len() == 1
            && originals[0].bounds == DIAGNOSTIC_CONSOLE
            && (hidden.bounds.width, hidden.bounds.height)
                == (DIAGNOSTIC_LEASE.width, DIAGNOSTIC_LEASE.height)
            && DIAGNOSTIC_CONSOLE.shared_edge(DIAGNOSTIC_LEASE) == 64
            && !DIAGNOSTIC_CONSOLE.overlaps(DIAGNOSTIC_LEASE),
        "The exact one-lease E3 diagnostic geometry is unavailable"
    );
    let mut expected = before.clone();
    let path = expected
        .paths
        .iter_mut()
        .find(|path| **path == *hidden)
        .ok_or_else(|| anyhow::anyhow!("Selected diagnostic target vanished"))?;
    path.bounds = DIAGNOSTIC_LEASE;
    ensure!(
        expected.layout_target(instance)?.bounds == DIAGNOSTIC_LEASE,
        "The diagnostic E3 lease is not independently extended"
    );
    Ok(expected)
}

// Try both ends of every original edge at each length. Touching other edges is
// allowed. The hidden rectangle may never intersect an original desktop area.
pub fn candidates(hidden: Rect, originals: &[&Path], shared: u32) -> Vec<(i32, i32)> {
    let mut positions = Vec::new();
    let width = i64::from(hidden.width);
    let height = i64::from(hidden.height);
    let edge = i64::from(shared);
    assert!(shared > 0);

    for original in originals {
        let (left, right) = original.bounds.horizontal();
        let (top, bottom) = original.bounds.vertical();
        let mut append = |x: i64, y: i64| {
            if let (Ok(x), Ok(y)) = (i32::try_from(x), i32::try_from(y)) {
                let rect = Rect { x, y, ..hidden };
                if !positions.contains(&(x, y))
                    && originals.iter().all(|original| {
                        !rect.overlaps(original.bounds) && rect.shared_edge(original.bounds) <= edge
                    })
                {
                    positions.push((x, y));
                }
            }
        };
        if edge <= height.min(bottom - top) {
            for y in [top - height + edge, bottom - edge] {
                append(left - width, y);
                append(right, y);
            }
        }
        if edge <= width.min(right - left) {
            for x in [left - width + edge, right - edge] {
                append(x, top - height);
                append(x, bottom);
            }
        }
    }
    positions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "e1-frames")]
    #[test]
    fn q35_e1_requires_exact_pinned_inbox_vga_target() {
        let mut baseline = path(
            r"PCI\VEN_1234&DEV_1111&SUBSYS_11001AF4&REV_02\3&11583659&0&10",
            0,
            0,
            0,
            0,
        );
        baseline.monitor_path =
            r"\\?\DISPLAY#Default_Monitor#4&8a8e2aa&0&UID0#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
                .into();
        baseline.mode =
            serde_json::json!({"pathFlags":1, "targetAvailable":true, "outputTechnology":-1});
        let proof: Q35ConsoleProof = serde_json::from_value(serde_json::json!({
            "adapterInstance": baseline.adapter_instance, "monitorPath": baseline.monitor_path,
            "gdiName": r"\\.\DISPLAY1", "targetId": 0, "pathOutputTechnology": -1,
            "nameOutputTechnology": -1, "driverInf": "display.inf"
        }))
        .unwrap();
        let gdi_name = r"\\.\DISPLAY1";
        assert!(proof.matches(&baseline, &serde_json::json!(-1), gdi_name));
        assert!(!proof.matches(&baseline, &serde_json::json!(17), gdi_name));
        assert!(!proof.matches(&baseline, &serde_json::json!(-1), r"\\.\DISPLAY2"));
        let mut wrong_target = baseline.clone();
        wrong_target.target.1 = 1;
        assert!(!proof.matches(&wrong_target, &serde_json::json!(-1), gdi_name));
        let mut wrong_monitor = baseline.clone();
        wrong_monitor.monitor_path.push('0');
        assert!(!proof.matches(&wrong_monitor, &serde_json::json!(-1), gdi_name));
        let mut nonprimary = baseline;
        nonprimary.bounds.x = 1;
        assert!(!proof.matches(&nonprimary, &serde_json::json!(-1), gdi_name));
    }

    #[cfg(feature = "e1-frames")]
    #[test]
    fn e1_hdmi_path_exception_requires_the_owned_indirect_base_target() {
        use CaptureTechnology::{Hdmi, Indirect, Miracast, Other};
        assert!(allows_e1_capture(true, Hdmi, Indirect));
        assert!(allows_e1_capture(true, Indirect, Indirect));
        assert!(!allows_e1_capture(true, Hdmi, Hdmi));
        assert!(!allows_e1_capture(true, Other, Indirect));
        assert!(!allows_e1_capture(true, Miracast, Indirect));
        assert!(!allows_e1_capture(false, Hdmi, Indirect));
        assert!(!allows_e1_capture(false, Indirect, Hdmi));
        assert!(!allows_e1_capture(false, Other, Miracast));
        assert!(allows_e1_capture(false, Hdmi, Hdmi));
        assert!(allows_e1_capture(false, Other, Other));
    }

    fn path(instance: &str, source: u32, target: u32, x: i32, y: i32) -> Path {
        Path {
            adapter_instance: instance.into(),
            monitor_path: format!("monitor-{target}"),
            source: (1, source),
            target: (1, target),
            bounds: Rect {
                x,
                y,
                width: 100,
                height: 80,
            },
            mode: serde_json::json!({"refresh":[60, 1]}),
        }
    }

    #[test]
    fn wider_cursor_diagnostic_moves_only_the_owned_source() {
        let mut console = path("console", 1, 1, 0, 0);
        console.bounds = DIAGNOSTIC_CONSOLE;
        let mut leased = path("pin", 2, 2, 1024, 0);
        leased.bounds.width = 1920;
        leased.bounds.height = 1080;
        let mut before = Snapshot {
            paths: vec![console.clone(), leased.clone()],
        };
        let result = wider_e3_edge(&before, "pin").unwrap();
        assert_eq!(DIAGNOSTIC_CONSOLE.shared_edge(DIAGNOSTIC_LEASE), 64);
        assert_eq!(result.paths[0], console);
        leased.bounds = DIAGNOSTIC_LEASE;
        assert_eq!(result.paths[1], leased);

        before.paths[0].bounds.width += 1;
        assert!(wider_e3_edge(&before, "pin").is_err());
        before.paths[0].bounds = DIAGNOSTIC_CONSOLE;
        before.paths[1].source = console.source;
        assert!(wider_e3_edge(&before, "pin").is_err());
    }

    #[test]
    fn detects_original_changes_even_when_real_output_count_matches() {
        let baseline = Snapshot {
            paths: vec![path("a", 1, 1, 0, 0), path("b", 2, 2, -100, 0)],
        };
        let mut observed = baseline.clone();
        observed.paths.insert(1, path("PIN", 3, 3, 100, 0));
        assert!(observed.check_originals(&baseline, "pin").is_ok());
        observed.paths[2].bounds.y = 1;
        assert!(observed.check_originals(&baseline, "pin").is_err());
        observed.paths[2].bounds.y = 0;
        observed.paths[2].monitor_path = "replacement".into();
        assert!(observed.check_originals(&baseline, "pin").is_err());
        observed.paths[2] = baseline.paths[1].clone();
        observed.paths[2].mode = serde_json::json!({"refresh":[120, 1]});
        assert!(observed.check_originals(&baseline, "pin").is_err());
        observed.paths[2] = baseline.paths[1].clone();
        observed.paths.swap(0, 2);
        assert!(observed.check_originals(&baseline, "pin").is_err());
    }

    #[test]
    fn only_selects_one_extended_hidden_source() {
        let real = path("real", 1, 1, 0, 0);
        let mut hidden = path("pin", 2, 2, 100, 79);
        let mut snapshot = Snapshot {
            paths: vec![real.clone(), hidden.clone()],
        };
        assert_eq!(snapshot.layout_target("pin").unwrap(), &hidden);
        // CCD can represent a clone with a different source at the same position.
        hidden.bounds.x = 0;
        hidden.bounds.y = 0;
        snapshot.paths[1] = hidden;
        assert!(snapshot.layout_target("pin").is_err());
        snapshot.paths[1] = path("pin", 1, 2, 100, 0);
        assert!(snapshot.layout_target("pin").is_err());
        snapshot.paths = vec![path("pin", 2, 2, 100, 0)];
        assert!(snapshot.layout_target("pin").is_err());
        snapshot.paths = vec![real, path("pin", 2, 2, 100, 0), path("pin", 3, 3, 200, 0)];
        assert!(snapshot.layout_target("pin").is_err());
    }

    #[test]
    fn considers_one_pixel_edges_without_overlapping_neighbors() {
        let primary = path("real", 1, 1, 0, 0);
        let neighbor = path("real", 2, 2, 100, 0);
        let hidden = path("pin", 3, 3, 200, 0);
        let one_pixel = candidates(hidden.bounds, &[&primary, &neighbor], 1);
        assert!(one_pixel.contains(&(-100, 79)));
        assert!(one_pixel.contains(&(200, -79)));
        assert!(!one_pixel.contains(&(100, 79)));
        assert!(candidates(hidden.bounds, &[&primary, &neighbor], 101).is_empty());
    }

    #[test]
    fn persistence_requires_saved_console_paths_to_match_both_observations() {
        let active = Snapshot {
            paths: vec![
                path("real", 1, 1, 0, 0),
                path("real", 2, 2, 1920, 0),
                path("probe", 3, 3, -100, 0),
            ],
        };
        let mut saved_baseline = Snapshot {
            paths: active.paths[..2].to_vec(),
        };
        let mut saved_at_write = saved_baseline.clone();
        saved_at_write.paths.push(path("probe", 3, 3, -100, 79));
        assert!(active.can_persist(&saved_at_write, &saved_baseline, "probe"));

        saved_baseline.paths[1].bounds.x = 1600;
        assert!(!active.can_persist(&saved_at_write, &saved_baseline, "probe"));
        saved_at_write.paths[1].bounds.x = 1600;
        assert!(!active.can_persist(&saved_at_write, &saved_baseline, "probe"));

        saved_baseline.paths[1].bounds.x = 1920;
        saved_at_write.paths[1].bounds.x = 1920;
        saved_at_write.paths[1].mode = serde_json::json!({"refresh":[120, 1]});
        assert!(!active.can_persist(&saved_at_write, &saved_baseline, "probe"));
    }

    #[test]
    fn cleanup_requires_exact_active_and_saved_baselines_independently() {
        let active = Snapshot {
            paths: vec![path("real", 1, 1, 0, 0), path("real", 2, 2, 1920, 0)],
        };
        let mut saved = active.clone();
        saved.paths[1].bounds.x = 1600;
        assert!(active.check_restored(&saved, &active, &saved).is_ok());
        assert!(active.check_restored(&active, &active, &saved).is_err());
        assert!(saved.check_restored(&saved, &active, &saved).is_err());

        let mut stale = saved.clone();
        stale.paths.push(path("probe", 3, 3, -100, 0));
        assert!(active.check_restored(&stale, &active, &saved).is_err());
    }
}
