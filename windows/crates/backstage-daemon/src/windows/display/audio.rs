//! Audio effects tied to a display app's process ownership.

use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicU8, Ordering},
};

use backstage_backend::{BackendError, BackendResult, ProcessAuthority, ProcessIdentity};
use backstage_launch::{AppOwnership, LaunchError, ReleaseEffects};

use super::{DisplayHost, ManagedAudio, launch_error};
use crate::lock_error;

/// The initial members are discovery hints. The provider must use the
/// relevant authority to check the session's exact process before each write.
pub struct AudioScope {
    pub owner: ProcessIdentity,
    pub initial_members: Vec<ProcessIdentity>,
    /// Permits mute while the app is attached, including reapplying mute on rollback.
    pub authority: Arc<dyn ProcessAuthority>,
    /// Permits only restoring journaled state synchronously within release.
    pub restore_authority: Arc<dyn ProcessAuthority>,
}

pub(super) struct AudioAttachment {
    scope: Arc<ScopeLifetime>,
    managed: Arc<Mutex<Box<dyn ManagedAudio>>>,
}

#[derive(Clone)]
pub(super) struct AudioUpdater {
    scope: Weak<ScopeLifetime>,
    managed: Weak<Mutex<Box<dyn ManagedAudio>>>,
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum Phase {
    Inactive,
    Attached,
    Releasing,
}

struct ScopeLifetime {
    phase: AtomicU8,
    ownership: AppOwnership,
}

impl ScopeLifetime {
    fn permits(&self, phase: Phase) -> bool {
        self.phase.load(Ordering::Acquire) == phase as u8
    }

    fn set_phase(&self, phase: Phase) {
        self.phase.store(phase as u8, Ordering::Release);
    }

    fn members(&self) -> BackendResult<Vec<ProcessIdentity>> {
        Ok(self
            .ownership
            .members()
            .map_err(launch_error)?
            .into_iter()
            .map(|member| ProcessIdentity {
                pid: member.pid,
                birth: member.created_at,
            })
            .collect())
    }
}

struct ScopedAuthority {
    scope: Weak<ScopeLifetime>,
    phase: Phase,
}

impl ProcessAuthority for ScopedAuthority {
    fn check_process(&self, process: ProcessIdentity) -> BackendResult<()> {
        let expired = || BackendError::new("the audio scope is inactive");
        let scope = self.scope.upgrade().ok_or_else(expired)?;
        if !scope.permits(self.phase) {
            return Err(expired());
        }
        let owned = scope
            .ownership
            .owns_process(backstage_launch::ProcessIdentity {
                pid: process.pid,
                created_at: process.birth,
            })
            .map_err(launch_error)?;
        if !owned {
            return Err(BackendError::new(
                "the process does not belong to the audio scope",
            ));
        }
        if !scope.permits(self.phase) {
            return Err(expired());
        }
        Ok(())
    }
}

impl AudioAttachment {
    pub(super) fn attach(
        host: &dyn DisplayHost,
        owner: ProcessIdentity,
        ownership: AppOwnership,
    ) -> BackendResult<Self> {
        let scope = Arc::new(ScopeLifetime {
            phase: AtomicU8::new(Phase::Attached as u8),
            ownership,
        });
        let authority = |phase| {
            Arc::new(ScopedAuthority {
                scope: Arc::downgrade(&scope),
                phase,
            })
        };
        let result = host.mute(AudioScope {
            owner,
            initial_members: scope.members()?,
            authority: authority(Phase::Attached),
            restore_authority: authority(Phase::Releasing),
        });
        if result.is_err() {
            scope.set_phase(Phase::Inactive);
        }
        Ok(Self {
            scope,
            managed: Arc::new(Mutex::new(result?)),
        })
    }

    pub(super) fn updater(&self) -> AudioUpdater {
        AudioUpdater {
            scope: Arc::downgrade(&self.scope),
            managed: Arc::downgrade(&self.managed),
        }
    }
}

impl AudioUpdater {
    pub(super) fn refresh(&self) -> BackendResult<()> {
        let (Some(scope), Some(managed)) = (self.scope.upgrade(), self.managed.upgrade()) else {
            return Ok(());
        };
        let mut managed = managed.lock().map_err(lock_error)?;
        if scope.permits(Phase::Attached) {
            managed.update(&scope.members()?)?;
        }
        Ok(())
    }
}

struct RevokeOnDrop<'a>(&'a ScopeLifetime);

impl Drop for RevokeOnDrop<'_> {
    fn drop(&mut self) {
        self.0.set_phase(Phase::Inactive);
    }
}

impl ReleaseEffects for AudioAttachment {
    fn release(&mut self) -> Result<(), LaunchError> {
        let mut managed = self
            .managed
            .lock()
            .map_err(|_| LaunchError::Refused("the audio attachment is unavailable"))?;
        self.scope.set_phase(Phase::Releasing);
        let _revoke = RevokeOnDrop(&self.scope);
        managed.release()
    }

    fn restore(&mut self) -> Result<(), LaunchError> {
        let mut managed = self
            .managed
            .lock()
            .map_err(|_| LaunchError::Refused("the audio attachment is unavailable"))?;
        self.scope.set_phase(Phase::Attached);
        if let Err(error) = managed.restore() {
            self.scope.set_phase(Phase::Inactive);
            return Err(error);
        }
        Ok(())
    }
}

impl Drop for AudioAttachment {
    fn drop(&mut self) {
        self.scope.set_phase(Phase::Inactive);
    }
}
