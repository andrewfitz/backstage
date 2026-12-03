use crate::PauseReason;
#[cfg(all(windows, feature = "e3-probe"))]
use crate::WindowIdentity;
use backstage_launch::{Monitor, ProcessIdentity, Window};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[cfg(windows)]
mod native;
#[cfg(feature = "e3-probe")]
mod timing;
#[cfg(feature = "e3-probe")]
pub use timing::{CursorTrial, CursorTrialError, CursorTrialTiming};

#[cfg(all(windows, feature = "e3-probe"))]
struct ProbeScope {
    sink: crate::WindowIdentity,
    timing: CursorTrial,
}

const MAX_SLOTS: usize = 8;
const MAX_WINDOWS: usize = 64;

/// A one-way revocation handle. The owner must revoke it before surrendering
/// authority, unplugging a slot, or changing the corresponding monitor or
/// managed-window inventory. Issue a fresh lease for each new scope.
#[derive(Clone)]
pub struct GuardLease {
    live: Arc<AtomicBool>,
}

impl GuardLease {
    pub fn new() -> Self {
        Self {
            live: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn revoke(&self) {
        self.live.store(false, Ordering::Release);
    }

    pub fn is_live(&self) -> bool {
        self.live.load(Ordering::Acquire)
    }
}

impl Default for GuardLease {
    fn default() -> Self {
        Self::new()
    }
}

pub struct GuardSlot {
    pub bounds: Monitor,
    /// UTF-16 monitor device interface path obtained from the verified driver
    /// lease, without the trailing null. A desktop display name is insufficient.
    pub device_interface: Vec<u16>,
    pub windows: Vec<Window>,
    pub lease: GuardLease,
}

pub struct GuardScope {
    /// Authority for the private signed-in test session. The caller must verify
    /// session exclusivity and revoke this lease before releasing that authority.
    pub private_session: GuardLease,
    pub slots: Vec<GuardSlot>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManagedIntrusion {
    pub hwnd: usize,
    pub process: ProcessIdentity,
    pub thread: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardActorStatus {
    /// Runtime observation is installed. Display launch readiness still depends
    /// on independent E3/E8 evidence and the per-operation Guard check.
    Active,
    /// Foreground was taken by an exact registered window. The owning controller
    /// can ask its authenticated process to hide its own window. Keyboard input
    /// during the transition may have been interrupted.
    Interruption(ManagedIntrusion),
    Paused(PauseReason),
    Stopped,
}

pub struct GuardActor {
    #[cfg(windows)]
    native: native::Actor,
}

impl GuardActor {
    /// Start the single process-wide actor. This is for a private active-console
    /// session with verified, exclusively owned hidden outputs.
    pub fn start(scope: GuardScope) -> Result<Self, PauseReason> {
        validate(&scope)?;
        #[cfg(windows)]
        {
            native::Actor::start(
                scope,
                #[cfg(feature = "e3-probe")]
                None,
            )
            .map(|native| Self { native })
        }
        #[cfg(not(windows))]
        {
            Err(PauseReason::ObservationUnavailable)
        }
    }

    /// Attach bounded timing for the private E3 commissioning probe.
    #[cfg(all(windows, feature = "e3-probe"))]
    pub fn start_e3(
        scope: GuardScope,
        sink_hwnd: usize,
        sink_process: ProcessIdentity,
        timing: CursorTrial,
    ) -> Result<Self, PauseReason> {
        validate(&scope)?;
        let sink = WindowIdentity {
            hwnd: sink_hwnd,
            process: sink_process,
        };
        native::Actor::start(scope, Some(ProbeScope { sink, timing })).map(|native| Self { native })
    }

    pub fn status(&self) -> GuardActorStatus {
        #[cfg(windows)]
        {
            self.native.status()
        }
        #[cfg(not(windows))]
        {
            GuardActorStatus::Stopped
        }
    }

    pub fn stop(self) {
        drop(self);
    }
}

fn validate(scope: &GuardScope) -> Result<(), PauseReason> {
    if !scope.private_session.is_live()
        || scope.slots.is_empty()
        || scope.slots.len() > MAX_SLOTS
        || scope.slots.iter().any(|slot| !slot.lease.is_live())
    {
        return Err(PauseReason::AuthorityUnavailable);
    }

    let mut count = 0;
    for (index, slot) in scope.slots.iter().enumerate() {
        if !crate::valid_bounds(&slot.bounds)
            || slot.device_interface.is_empty()
            || slot.device_interface.len() >= 128
            || slot.device_interface.contains(&0)
            || scope.slots[..index].iter().any(|other| {
                crate::overlaps(&slot.bounds, &other.bounds)
                    || slot.device_interface == other.device_interface
            })
        {
            return Err(PauseReason::InvalidMonitorBounds);
        }
        count += slot.windows.len();
        if count > MAX_WINDOWS
            || slot
                .windows
                .iter()
                .any(|window| window.hwnd == 0 || window.pid == 0 || window.birth == 0)
        {
            return Err(PauseReason::ManagedIdentityChanged);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot() -> GuardSlot {
        GuardSlot {
            bounds: Monitor {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1080,
            },
            device_interface: vec![65, 66],
            windows: vec![],
            lease: GuardLease::new(),
        }
    }

    #[test]
    fn leases_revoke_all_copies_and_are_one_way() {
        let private_session = GuardLease::new();
        let slot = slot();
        let output = slot.lease.clone();
        let scope = GuardScope {
            private_session: private_session.clone(),
            slots: vec![slot],
        };
        assert_eq!(validate(&scope), Ok(()));
        output.revoke();
        assert!(!scope.slots[0].lease.is_live());
        assert_eq!(validate(&scope), Err(PauseReason::AuthorityUnavailable));
        assert!(private_session.is_live());
        private_session.revoke();
        assert!(!scope.private_session.is_live());
    }

    #[test]
    fn scope_requires_exact_nonoverlapping_output_identity() {
        let mut second = slot();
        second.device_interface = vec![67];
        let mut scope = GuardScope {
            private_session: GuardLease::new(),
            slots: vec![slot(), second],
        };
        assert_eq!(validate(&scope), Err(PauseReason::InvalidMonitorBounds));
        scope.slots[1].bounds.left -= 1920;
        scope.slots[1].bounds.right -= 1920;
        assert_eq!(validate(&scope), Ok(()));
        scope.slots[1].device_interface = scope.slots[0].device_interface.clone();
        assert_eq!(validate(&scope), Err(PauseReason::InvalidMonitorBounds));
    }

    #[test]
    fn low_level_cursor_path_does_not_enumerate_displays_or_query_tokens() {
        let native = include_str!("actor/native.rs");
        let callbacks = native.split_once("fn cursor_event(").unwrap().1;
        for expensive in [
            "matches_monitor",
            "EnumDisplayDevicesW",
            "GetMonitorInfoW",
            "OpenProcess",
            "GetTokenInformation",
            ".sample()",
            ".lock()",
        ] {
            assert!(
                !callbacks.contains(expensive),
                "cursor path calls {expensive}"
            );
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn valid_scope_does_not_start_without_native_hooks() {
        let scope = GuardScope {
            private_session: GuardLease::new(),
            slots: vec![slot()],
        };
        assert!(matches!(
            GuardActor::start(scope),
            Err(PauseReason::ObservationUnavailable)
        ));
    }
}
