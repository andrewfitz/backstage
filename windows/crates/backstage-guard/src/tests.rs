use super::*;

const HIDDEN: Monitor = Monitor {
    left: -1920,
    top: 0,
    right: 0,
    bottom: 1080,
};

const CLEAR: Observation = Observation {
    foreground: WindowIdentity {
        hwnd: 1,
        process: ProcessIdentity {
            pid: 1,
            created_at: 10,
        },
    },
    focus: WindowIdentity {
        hwnd: 2,
        process: ProcessIdentity {
            pid: 1,
            created_at: 10,
        },
    },
    bounds: Monitor {
        left: 0,
        top: 0,
        right: 1200,
        bottom: 1080,
    },
    cursor: (0, 100),
};

fn check(
    guard: &mut Guard,
    first: Result<Observation, PauseReason>,
    second: Result<Observation, PauseReason>,
    proven: bool,
) -> GuardDecision {
    let mut samples = [first, second].into_iter();
    guard.check_with(&[], &[HIDDEN], || samples.next().unwrap(), || proven)
}

#[test]
fn clear_observations_require_independent_proof() {
    let mut guard = Guard::default();
    assert_eq!(
        check(&mut guard, Ok(CLEAR), Ok(CLEAR), false),
        GuardDecision::Pause(PauseReason::SafetyUnproven)
    );
    assert_eq!(guard.pause_reason(), Some(PauseReason::SafetyUnproven));
    assert_eq!(
        check(&mut guard, Ok(CLEAR), Ok(CLEAR), true),
        GuardDecision::Allow
    );
    assert_eq!(guard.pause_reason(), None);
}

#[test]
fn unknown_secure_and_elevated_samples_pause_even_after_proof() {
    for reason in [
        PauseReason::ObservationUnavailable,
        PauseReason::DesktopUnavailable,
        PauseReason::ForegroundUnavailable,
        PauseReason::ElevatedForeground,
    ] {
        let mut guard = Guard::default();
        assert_eq!(
            check(&mut guard, Err(reason), Ok(CLEAR), true),
            GuardDecision::Pause(reason)
        );
        assert_eq!(
            check(&mut guard, Ok(CLEAR), Err(reason), true),
            GuardDecision::Pause(reason)
        );
    }
}

#[test]
fn samples_cover_cursor_crossings_focus_changes_and_window_overlap() {
    let mut guard = Guard::default();
    let cursor_crossed = Observation {
        cursor: (-1, 100),
        ..CLEAR
    };
    assert_eq!(
        check(&mut guard, Ok(CLEAR), Ok(cursor_crossed), true),
        GuardDecision::Pause(PauseReason::CursorOnHiddenMonitor)
    );

    let focus_changed = Observation {
        focus: WindowIdentity {
            hwnd: 3,
            ..CLEAR.focus
        },
        ..CLEAR
    };
    assert_eq!(
        check(&mut guard, Ok(CLEAR), Ok(focus_changed), true),
        GuardDecision::Pause(PauseReason::ForegroundChanged)
    );

    let window_overlaps = Observation {
        bounds: Monitor {
            left: -1,
            ..CLEAR.bounds
        },
        ..CLEAR
    };
    assert_eq!(
        check(&mut guard, Ok(CLEAR), Ok(window_overlaps), true),
        GuardDecision::Pause(PauseReason::ForegroundOnHiddenMonitor)
    );
}

#[test]
fn managed_popup_and_child_focus_pause_using_process_birth() {
    let mut guard = Guard::default();
    let mut managed = Window {
        hwnd: 100,
        pid: 1,
        birth: 10,
        title: String::new(),
        bounds: HIDDEN,
        visible: false,
        minimized: true,
    };
    assert_eq!(
        guard.check_with(
            std::slice::from_ref(&managed),
            &[HIDDEN],
            || Ok(CLEAR),
            || true,
        ),
        GuardDecision::Pause(PauseReason::ManagedForeground)
    );

    managed.pid = 2;
    let focused = Observation {
        focus: WindowIdentity {
            hwnd: 3,
            process: ProcessIdentity {
                pid: 2,
                created_at: 10,
            },
        },
        ..CLEAR
    };
    assert_eq!(
        guard.check_with(
            std::slice::from_ref(&managed),
            &[HIDDEN],
            || Ok(focused),
            || true,
        ),
        GuardDecision::Pause(PauseReason::ManagedForeground)
    );
    managed.birth = 11;
    assert_eq!(
        guard.check_with(&[managed], &[HIDDEN], || Ok(focused), || true),
        GuardDecision::Allow
    );
}

#[test]
fn invalid_bounds_are_rejected_before_observation() {
    let mut guard = Guard::default();
    let invalid = Monitor {
        left: HIDDEN.right,
        ..HIDDEN
    };
    assert_eq!(
        guard.check_with(
            &[],
            &[invalid],
            || panic!("invalid bounds must fail before observing"),
            || panic!("invalid bounds must fail before asking for proof")
        ),
        GuardDecision::Pause(PauseReason::InvalidMonitorBounds)
    );
}

#[cfg(not(windows))]
#[test]
fn platform_without_native_observation_never_reports_ready() {
    let mut guard = Guard::default();
    assert_eq!(
        guard.check(&[], &[], || panic!("proof must follow native observation")),
        GuardDecision::Pause(PauseReason::ObservationUnavailable)
    );
}
