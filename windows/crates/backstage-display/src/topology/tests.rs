use super::*;

fn path(adapter: &str, source: u32, target: u32, bounds: Rect) -> Path {
    let owned = adapter == "driver";
    Path {
        adapter_instance: adapter.into(),
        monitor_path: format!("monitor-{target}"),
        gdi_name: format!("display-{source}"),
        connector: if owned { target } else { 0 },
        edid: owned.then_some((EDID_MANUFACTURER_CID, EDID_PRODUCT_BASE + target as u16)),
        output_technology: if owned { 17 } else { 5 },
        available: true,
        clone_group: None,
        source: (1, source),
        target: (1, target),
        bounds,
        mode: serde_json::json!({"refresh": [60, 1]}),
    }
}

fn rect(x: i32, y: i32) -> Rect {
    Rect {
        x,
        y,
        width: 100,
        height: 80,
    }
}

#[test]
fn owned_extended_slots_require_distinct_identity_and_desktop() {
    let mut snapshot = Snapshot {
        paths: vec![
            path("user", 1, 1, rect(0, 0)),
            path("driver", 2, 2, rect(100, 79)),
            path("driver", 3, 3, rect(200, 158)),
        ],
    };
    assert_eq!(snapshot.owned("DRIVER").unwrap().len(), 2);
    assert!(snapshot.independent(&snapshot.paths[2]));
    snapshot.paths[2].bounds = snapshot.paths[1].bounds;
    assert!(!snapshot.independent(&snapshot.paths[2]));
    snapshot.paths[2].bounds = rect(200, 158);
    snapshot.paths[2].source = snapshot.paths[0].source;
    assert!(!snapshot.independent(&snapshot.paths[2]));
    snapshot.paths[2].edid = None;
    assert!(snapshot.owned("driver").is_err());
}

#[test]
fn edge_candidates_avoid_overlapping_neighbor_and_allow_negative_origin() {
    let obstacles = [rect(0, 0), rect(100, 0)];
    let candidates = candidates(rect(200, 0), &obstacles, 1);
    assert!(candidates.contains(&(-100, 79)));
    assert!(candidates.contains(&(200, -79)));
    assert!(!candidates.contains(&(100, 79)));
    for (x, y) in candidates {
        let candidate = rect(x, y);
        assert!(
            obstacles
                .iter()
                .all(|monitor| !candidate.overlaps(*monitor))
        );
        assert_eq!(
            obstacles
                .iter()
                .map(|monitor| candidate.shared_edge(*monitor))
                .max(),
            Some(1)
        );
    }
}

#[test]
fn repairs_only_positions_and_retries_when_the_observed_group_matches() {
    let before = Snapshot {
        paths: vec![
            path("user", 1, 1, rect(0, 0)),
            path("user", 2, 2, rect(100, 0)),
        ],
    };
    let mut after = before.clone();
    after.move_source((1, 2), (100, 1));
    let repairs = journal::plug_repairs(&before, &after, "driver").unwrap();
    assert_eq!(repairs.len(), 1);
    assert_eq!(repairs[0].destination, (100, 0));

    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("layout.json");
    {
        let mut guard = journal::Guard::open(&file).unwrap();
        guard.prepare("driver", &repairs).unwrap();
    }
    let mut guard = journal::Guard::open(&file).unwrap();
    assert!(guard.require_clear().is_err());
    assert_eq!(guard.applicable("driver", &after).unwrap().len(), 1);
    assert!(guard.applicable("driver", &before).unwrap().is_empty());
    after.paths[1].mode = serde_json::json!({"refresh": [120, 1]});
    assert!(guard.applicable("driver", &after).unwrap().is_empty());
    assert!(journal::plug_repairs(&before, &after, "driver").is_err());
    guard.finish().unwrap();
    assert!(guard.require_clear().is_ok());
}

#[test]
fn never_repairs_shared_physical_and_unowned_virtual_source() {
    let mut virtual_path = path("third-party", 1, 2, rect(0, 0));
    virtual_path.output_technology = 17;
    let before = Snapshot {
        paths: vec![path("user", 1, 1, rect(0, 0)), virtual_path],
    };
    let mut after = before.clone();
    after.move_source((1, 1), (100, 0));
    assert!(journal::plug_repairs(&before, &after, "driver").is_err());
}

#[test]
fn console_recovery_requires_three_continuous_seconds() {
    let mut gate = ResumeGate::default();
    let start = Instant::now();
    assert!(!gate.observe(start, true));
    assert!(!gate.observe(start + Duration::from_millis(2999), true));
    assert!(!gate.observe(start + Duration::from_secs(3), false));
    assert!(!gate.observe(start + Duration::from_secs(4), true));
    assert!(gate.observe(start + Duration::from_secs(7), true));
}
