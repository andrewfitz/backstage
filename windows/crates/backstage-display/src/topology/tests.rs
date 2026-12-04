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
    assert_eq!(snapshot.adapter_slots("DRIVER").unwrap().len(), 2);
    assert!(snapshot.independent(&snapshot.paths[2]));
    snapshot.paths[2].bounds = snapshot.paths[1].bounds;
    assert!(!snapshot.independent(&snapshot.paths[2]));
    snapshot.paths[2].bounds = rect(200, 158);
    snapshot.paths[2].source = snapshot.paths[0].source;
    assert!(!snapshot.independent(&snapshot.paths[2]));
    snapshot.paths[2].edid = None;
    assert!(snapshot.adapter_slots("driver").is_err());
}

#[test]
fn connector_ordinals_do_not_identify_backstage_lease_slots() {
    let first = path("driver", 5, 5, rect(100, 0));
    let mut first = Path {
        connector: 1,
        ..first
    };
    let mut second = Path {
        connector: 2,
        ..path("driver", 6, 6, rect(200, 0))
    };
    let both = Snapshot {
        paths: vec![first.clone(), second.clone()],
    };
    let slots = both.adapter_slots("DRIVER").unwrap();
    assert_eq!(slots[&5].target, first.target);
    assert_eq!(slots[&6].target, second.target);
    assert!(both.leased_slots("driver", &[1]).is_err());
    assert_eq!(first.slot("other").unwrap(), None);

    first.connector = 0;
    assert_eq!(first.slot("driver").unwrap(), Some(5));
    second.edid = first.edid;
    let duplicated = Snapshot {
        paths: vec![first, second.clone()],
    };
    assert!(duplicated.adapter_slots("driver").is_err());

    second.edid = Some((0, EDID_PRODUCT_BASE + 6));
    assert!(second.slot("driver").is_err());
    second.edid = Some((EDID_MANUFACTURER_CID, EDID_PRODUCT_BASE + 9));
    assert!(second.slot("driver").is_err());
    second.edid = Some((EDID_MANUFACTURER_CID, EDID_PRODUCT_BASE + 6));
    second.available = false;
    assert!(second.slot("driver").is_err());
    second.available = true;
    second.monitor_path.clear();
    assert!(second.slot("driver").is_err());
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
    let repairs = journal::plug_repairs(&before, &after, "driver", &BTreeSet::new()).unwrap();
    assert_eq!(repairs.len(), 1);
    assert_eq!(repairs[0].destination, (100, 0));

    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("layout.json");
    {
        let mut guard = journal::Guard::open(&file).unwrap();
        assert!(!guard.has_pending().unwrap());
        guard.prepare("driver", &[3], &after, &repairs).unwrap();
    }
    let mut guard = journal::Guard::open(&file).unwrap();
    assert!(guard.has_pending().unwrap());
    assert!(guard.require_clear().is_err());
    assert_eq!(guard.applicable("driver", &after).unwrap().len(), 1);
    assert!(guard.applicable("driver", &before).unwrap().is_empty());
    after.paths[1].mode = serde_json::json!({"refresh": [120, 1]});
    assert!(guard.applicable("driver", &after).unwrap().is_empty());
    assert!(journal::plug_repairs(&before, &after, "driver", &BTreeSet::new()).is_err());
    guard.finish().unwrap();
    assert!(!guard.has_pending().unwrap());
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
    assert!(journal::plug_repairs(&before, &after, "driver", &BTreeSet::new()).is_err());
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

#[test]
fn sibling_home_is_an_immutable_obstacle_and_does_not_block_recovery() {
    let physical = path("user", 9, 9, rect(0, 0));
    let sibling = path("driver", 2, 2, rect(100, 0));
    let leased = path("driver", 1, 1, rect(-100, 0));
    let before = Snapshot {
        paths: vec![physical, sibling.clone(), path("user", 8, 8, rect(200, 0))],
    };
    let baseline = Baseline(before.clone());
    let mut current = before.clone();
    current.paths.push(leased);
    let selected = current.leased_slots("driver", &[1]).unwrap();
    assert_eq!(selected.keys().copied().collect::<Vec<_>>(), [1]);
    assert!(current.leased_slots("driver", &[3]).is_err());
    assert!(current.leased_slots("driver", &[1, 1]).is_err());
    let targets = selected.values().map(|path| path.target).collect();
    let obstacles: Vec<_> = current
        .protected(&targets)
        .map(|path| path.bounds)
        .collect();
    assert!(obstacles.contains(&sibling.bounds));
    assert!(!candidates(selected[&1].bounds, &obstacles, 1).contains(&(100, 79)));
    assert!(
        baseline
            .repairs(&current, "driver", &selected, &targets)
            .unwrap()
            .is_empty()
    );

    let mut shifted = current.clone();
    shifted.paths[1].bounds.y += 1;
    let owned = shifted.leased_slots("driver", &[1]).unwrap();
    assert!(
        baseline
            .repairs(&shifted, "driver", &owned, &targets)
            .is_err()
    );
    shifted.paths[1] = sibling;
    shifted.paths[1].mode = serde_json::json!({"refresh": [120, 1]});
    let owned = shifted.leased_slots("driver", &[1]).unwrap();
    assert!(
        baseline
            .repairs(&shifted, "driver", &owned, &targets)
            .is_err()
    );

    let mut shifted = current;
    shifted.move_source((1, 8), (200, 1));
    let owned = shifted.leased_slots("driver", &[1]).unwrap();
    let repairs = baseline
        .repairs(&shifted, "driver", &owned, &targets)
        .unwrap();
    assert_eq!(repairs.len(), 1);

    let journal_dir = tempfile::tempdir().unwrap();
    let file = journal_dir.path().join("layout.json");
    let mut guard = journal::Guard::open(&file).unwrap();
    guard.prepare("driver", &[1], &shifted, &repairs).unwrap();
    assert!(guard.applicable("driver", &shifted).is_err());
    shifted.paths.pop();
    assert_eq!(guard.applicable("driver", &shifted).unwrap().len(), 1);
    shifted.paths[1].bounds.y += 1;
    assert!(guard.applicable("driver", &shifted).unwrap().is_empty());
}

#[test]
fn saved_physical_and_sibling_changes_prevent_persistent_apply() {
    let physical = path("user", 9, 9, rect(1920, 0));
    let sibling = path("driver", 2, 2, rect(2020, 0));
    let leased = path("driver", 1, 1, rect(2120, 0));
    let leased_targets = BTreeSet::from([leased.target]);
    let active = Snapshot {
        paths: vec![physical, sibling, leased],
    };
    let mut desired = active.clone();
    desired.paths[2].bounds.y = 79;

    let mut saved = active.clone();
    saved.paths[2].bounds.x = 2200;
    let persist = active.same_protected_paths(&saved, &leased_targets);
    assert!(persist);
    assert_eq!(expected_saved(&saved, &desired, persist), &desired);

    saved.paths[0].bounds.x = 1600;
    let persist = active.same_protected_paths(&saved, &leased_targets);
    assert!(!persist);
    assert_eq!(expected_saved(&saved, &desired, persist), &saved);
    assert_eq!(
        expected_saved(&saved, &desired, persist).paths[0].bounds.x,
        1600
    );

    saved.paths[0].bounds.x = 1920;
    saved.paths[1].mode = serde_json::json!({"refresh": [120, 1]});
    let persist = active.same_protected_paths(&saved, &leased_targets);
    assert!(!persist);
    assert_eq!(expected_saved(&saved, &desired, persist), &saved);

    saved.paths[1].mode = active.paths[1].mode.clone();
    saved.paths[1].bounds.x = 1670;
    assert!(!active.same_protected_paths(&saved, &leased_targets));
}

#[test]
fn controlled_unplug_validates_identity_and_modes_of_every_remaining_path() {
    let physical = path("user", 9, 9, rect(0, 0));
    let sibling = path("driver", 2, 2, rect(100, 0));
    let leased = path("driver", 1, 1, rect(-100, 0));
    let mut current = VerifiedLayout {
        snapshot: Snapshot {
            paths: vec![physical, sibling],
        },
        slots: BTreeMap::new(),
    };
    let mut previous = current.clone();
    previous.slots.insert(1, (leased.target, leased.bounds));
    previous.snapshot.paths.insert(1, leased);
    assert_eq!(previous.monitor_interface(1), Some("monitor-1"));
    assert_eq!(previous.monitor_interface(2), None);
    assert_eq!(current.monitor_interface(1), None);
    assert!(current.agrees_after_unplug(&previous, 1));
    assert!(!current.agrees_after_unplug(&previous, 3));
    assert!(!previous.agrees_after_unplug(&previous, 1));
    current.snapshot.paths[1].mode = serde_json::json!({"refresh": [120, 1]});
    assert!(!current.agrees_after_unplug(&previous, 1));
}
