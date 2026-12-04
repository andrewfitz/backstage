use backstage_backend::{BackendError, BackendResult};

pub(crate) fn lost_scope() -> BackendError {
    BackendError::new("the native guard lost its qualified output scope").needs("guard")
}

pub(crate) fn check_scope(
    live: impl Fn() -> bool,
    revoke: impl FnOnce(),
    verify_output: impl Fn() -> bool,
    sample: impl FnOnce(&dyn Fn() -> bool) -> BackendResult<()>,
) -> BackendResult<()> {
    let result = if live() {
        // The worker's last sample may predate a desktop or focus change.
        // Observe on both sides of the exact output-authority check.
        sample(&|| verify_output() && live())
            .and_then(|()| live().then_some(()).ok_or_else(lost_scope))
    } else {
        Err(lost_scope())
    };
    if result.is_err() {
        revoke();
    }
    result
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[test]
    fn guard_scope_samples_on_both_sides_of_output_verification() {
        let trace = RefCell::new(Vec::new());
        let live = Cell::new(true);
        let result = check_scope(
            || live.get(),
            || live.set(false),
            || {
                trace.borrow_mut().push("verify output");
                true
            },
            |proof| {
                trace.borrow_mut().push("first observation");
                assert!(proof());
                trace.borrow_mut().push("second observation");
                Ok(())
            },
        );
        assert!(result.is_ok());
        assert!(live.get());
        assert_eq!(
            *trace.borrow(),
            ["first observation", "verify output", "second observation"]
        );
    }

    #[test]
    fn guard_scope_revokes_when_second_observation_refuses_or_authority_changes() {
        for reason in [
            Some("foreground changed"),
            Some("desktop unavailable"),
            None,
        ] {
            let authorized = Cell::new(true);
            let revoked = Cell::new(false);
            let result = check_scope(
                || authorized.get() && !revoked.get(),
                || revoked.set(true),
                || true,
                |proof| {
                    assert!(proof());
                    if let Some(reason) = reason {
                        Err(BackendError::new(reason).needs("guard"))
                    } else {
                        // A lease or worker can lose authority after its last read in proof.
                        authorized.set(false);
                        Ok(())
                    }
                },
            );
            assert_eq!(
                result.unwrap_err().error,
                reason.unwrap_or("the native guard lost its qualified output scope")
            );
            assert!(revoked.get());
        }
    }
}
