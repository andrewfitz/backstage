//! Read-only gate for Windows display operations that can affect focus or the cursor.
//!
//! A clear observation cannot prove that an operation or its containment mechanism
//! is safe. Require independent proof for that operation, including current output
//! authority, and sample again after checking it. This gate cannot reserve desktop,
//! focus, or cursor state. Apply it immediately before the operation and recheck
//! before later steps that can disturb focus or the cursor.

use backstage_launch::{Monitor, ProcessIdentity, Window};
use std::fmt;

mod actor;
#[cfg(feature = "e3-probe")]
pub use actor::{CursorTrial, CursorTrialError, CursorTrialTiming};
pub use actor::{
    GuardActor, GuardActorStatus, GuardLease, GuardScope, GuardSlot, ManagedIntrusion,
};

#[cfg(windows)]
mod windows;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardDecision {
    Allow,
    Pause(PauseReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseReason {
    ObservationUnavailable,
    DesktopUnavailable,
    ForegroundUnavailable,
    ElevatedForeground,
    ManagedForeground,
    ForegroundOnHiddenMonitor,
    CursorOnHiddenMonitor,
    InvalidMonitorBounds,
    SafetyUnproven,
    ForegroundChanged,
    AuthorityUnavailable,
    MonitorChanged,
    ManagedIdentityChanged,
    HookUnavailable,
}

impl fmt::Display for PauseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ObservationUnavailable => "native desktop observation is unavailable",
            Self::DesktopUnavailable => "the ordinary interactive desktop is unavailable",
            Self::ForegroundUnavailable => {
                "the foreground window or its focus could not be verified"
            }
            Self::ElevatedForeground => "an elevated or privileged window has foreground or focus",
            Self::ManagedForeground => "a managed application has foreground or keyboard focus",
            Self::ForegroundOnHiddenMonitor => "the foreground window overlaps a hidden monitor",
            Self::CursorOnHiddenMonitor => "the cursor is on a hidden monitor",
            Self::InvalidMonitorBounds => "the hidden monitor list contains invalid bounds",
            Self::SafetyUnproven => {
                "cursor and focus safety is unproven for this display operation"
            }
            Self::ForegroundChanged => {
                "foreground or keyboard focus changed during the safety check"
            }
            Self::AuthorityUnavailable => "the private session or output lease is unavailable",
            Self::MonitorChanged => "a leased hidden output no longer matches the display topology",
            Self::ManagedIdentityChanged => {
                "a managed window no longer matches its registered identity"
            }
            Self::HookUnavailable => "the Windows guard hook could not be started or maintained",
        })
    }
}

#[derive(Default)]
pub struct Guard {
    pause_reason: Option<PauseReason>,
}

impl Guard {
    /// Sample the input desktop without installing hooks or altering user input.
    ///
    /// Supply all managed windows and current hidden monitor bounds in physical
    /// screen coordinates. The proof callback checks the authority of these bounds
    /// and the safety of the specific display operation. Return false if either
    /// is unknown, including while relevant E3/E8 evidence is pending.
    pub fn check(
        &mut self,
        managed: &[Window],
        hidden: &[Monitor],
        safety_proven: impl FnOnce() -> bool,
    ) -> GuardDecision {
        self.check_with(managed, hidden, observe, safety_proven)
    }

    /// The last pause reason, cleared only by a successful check.
    pub fn pause_reason(&self) -> Option<PauseReason> {
        self.pause_reason
    }

    fn check_with(
        &mut self,
        managed: &[Window],
        hidden: &[Monitor],
        mut observe: impl FnMut() -> Result<Observation, PauseReason>,
        safety_proven: impl FnOnce() -> bool,
    ) -> GuardDecision {
        self.pause_reason = (|| {
            if hidden.iter().any(|monitor| !valid_bounds(monitor)) {
                return Err(PauseReason::InvalidMonitorBounds);
            }
            let before = observe()?;
            before.check(managed, hidden)?;
            if !safety_proven() {
                return Err(PauseReason::SafetyUnproven);
            }
            let after = observe()?;
            after.check(managed, hidden)?;
            if before.foreground != after.foreground || before.focus != after.focus {
                return Err(PauseReason::ForegroundChanged);
            }
            Ok(())
        })()
        .err();
        match self.pause_reason {
            Some(reason) => GuardDecision::Pause(reason),
            None => GuardDecision::Allow,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowIdentity {
    hwnd: usize,
    process: ProcessIdentity,
}

#[derive(Clone, Copy)]
struct Observation {
    foreground: WindowIdentity,
    focus: WindowIdentity,
    bounds: Monitor,
    cursor: (i32, i32),
}

impl Observation {
    fn check(self, managed: &[Window], hidden: &[Monitor]) -> Result<(), PauseReason> {
        // Process identity also covers a newly created popup even if its HWND
        // has yet to appear in the managed window inventory.
        if managed.iter().any(|window| {
            [self.foreground, self.focus].iter().any(|identity| {
                window.pid == identity.process.pid && window.birth == identity.process.created_at
            })
        }) {
            return Err(PauseReason::ManagedForeground);
        }
        if hidden.iter().any(|monitor| overlaps(monitor, &self.bounds)) {
            return Err(PauseReason::ForegroundOnHiddenMonitor);
        }
        let (x, y) = self.cursor;
        if hidden.iter().any(|monitor| {
            (monitor.left..monitor.right).contains(&x) && (monitor.top..monitor.bottom).contains(&y)
        }) {
            return Err(PauseReason::CursorOnHiddenMonitor);
        }
        Ok(())
    }
}

fn overlaps(first: &Monitor, second: &Monitor) -> bool {
    first.left < second.right
        && second.left < first.right
        && first.top < second.bottom
        && second.top < first.bottom
}

fn valid_bounds(monitor: &Monitor) -> bool {
    monitor.left < monitor.right && monitor.top < monitor.bottom
}

#[cfg(windows)]
use windows::observe;

#[cfg(not(windows))]
fn observe() -> Result<Observation, PauseReason> {
    Err(PauseReason::ObservationUnavailable)
}

#[cfg(test)]
mod tests;
