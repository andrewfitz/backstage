//! Lifetime of the native guard for an empty, exclusively leased output.

use backstage_backend::{BackendError, BackendResult};
use backstage_guard::{
    Guard, GuardActor, GuardActorStatus, GuardDecision, GuardLease, GuardScope, GuardSlot,
    PauseReason,
};
use backstage_launch::Monitor;

use super::super::console::{ConsoleObservation, ConsoleObserver};

pub(super) const UNQUALIFIED: &str = "the native cursor and focus guard has not been qualified";

/// In-process authority supplied by the owner of a qualified private console.
/// Construct only after proving session exclusivity and the empty-output
/// operation. The owner revokes its lease before giving up that session.
pub(super) struct Qualification {
    pub private_session: GuardLease,
    pub slot: u32,
}

impl Qualification {
    pub fn check_console(
        &self,
        observer: &ConsoleObserver,
        expected: ConsoleObservation,
    ) -> BackendResult<()> {
        let proven = || {
            self.private_session.is_live()
                && expected.on_console
                && expected.real_display_on
                && expected.session_display_on
                && observer.snapshot() == expected
        };
        match Guard::default().check(&[], &[], proven) {
            GuardDecision::Allow => Ok(()),
            GuardDecision::Pause(reason) => Err(guard_error(reason)),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Output {
    pub slot: u32,
    pub bounds: Monitor,
    pub interface: Vec<u16>,
    pub epoch: u64,
}

pub(super) struct ActiveGuard {
    output: Output,
    private_session: GuardLease,
    console_lease: GuardLease,
    actor: GuardActor,
}

impl ActiveGuard {
    pub fn start(
        proof: &Qualification,
        observer: &ConsoleObserver,
        expected: ConsoleObservation,
        output: Output,
        verify_output: impl Fn() -> BackendResult<Output>,
    ) -> BackendResult<Self> {
        if proof.slot != output.slot || !proof.private_session.is_live() {
            return Err(guard_error(UNQUALIFIED));
        }
        let console_lease = observer
            .bind_guard(expected)
            .ok_or_else(|| guard_error("console changed before starting the guard"))?;
        let started = (|| {
            let proven = || {
                proof.private_session.is_live()
                    && console_lease.is_live()
                    && verify_output().is_ok_and(|current| current == output)
            };
            if let GuardDecision::Pause(reason) =
                Guard::default().check(&[], &[output.bounds], proven)
            {
                return Err(guard_error(reason));
            }
            let actor = GuardActor::start(GuardScope {
                private_session: proof.private_session.clone(),
                slots: vec![GuardSlot {
                    bounds: output.bounds,
                    device_interface: output.interface.clone(),
                    windows: Vec::new(),
                    lease: console_lease.clone(),
                }],
            })
            .map_err(guard_error)?;
            if !proven() || actor.status() != GuardActorStatus::Active {
                console_lease.revoke();
                return Err(guard_error("guard lost authority during startup"));
            }
            Ok(actor)
        })();
        match started {
            Ok(actor) => Ok(Self {
                output,
                private_session: proof.private_session.clone(),
                console_lease,
                actor,
            }),
            Err(error) => {
                console_lease.revoke();
                Err(error)
            }
        }
    }

    pub fn slot(&self) -> u32 {
        self.output.slot
    }

    pub fn check(
        &self,
        verify_output: impl FnOnce() -> BackendResult<Output>,
    ) -> BackendResult<&Output> {
        let live = || {
            self.actor.status() == GuardActorStatus::Active
                && self.console_lease.is_live()
                && self.private_session.is_live()
        };
        let lost_scope = || guard_error("the native guard lost its qualified output scope");
        let failure = if live() {
            // The worker's last sample may predate a desktop or focus change.
            // Observe on both sides of the exact output-authority check.
            let decision = Guard::default().check(&[], &[self.output.bounds], || {
                verify_output().is_ok_and(|current| current == self.output) && live()
            });
            match decision {
                GuardDecision::Allow if live() => return Ok(&self.output),
                GuardDecision::Allow | GuardDecision::Pause(PauseReason::SafetyUnproven) => {
                    lost_scope()
                }
                GuardDecision::Pause(reason) => guard_error(reason),
            }
        } else {
            lost_scope()
        };
        self.revoke();
        Err(failure)
    }

    pub fn revoke(&self) {
        self.console_lease.revoke();
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.revoke();
    }
}

pub(super) fn guard_error(reason: impl ToString) -> BackendError {
    BackendError::new(reason.to_string()).needs("guard")
}
