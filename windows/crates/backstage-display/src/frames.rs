//! Optional swap-chain evidence for doctor.

use std::time::Instant;

use anyhow::Result;
use serde::Serialize;

use crate::MAX_SLOTS;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FrameSlot {
    pub generation: u64,
    pub completed_frames: u64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub(crate) struct FrameState {
    pub slots: [FrameSlot; MAX_SLOTS as usize],
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum FrameDiagnostics {
    Available {
        #[serde(rename = "intervalMillis")]
        interval_millis: u128,
        slots: Vec<FrameSlotDiagnostic>,
    },
    Unavailable {
        reason: String,
    },
    Error {
        reason: String,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameSlotDiagnostic {
    slot: u32,
    generation: String,
    completed_frames: u64,
    state: FrameActivity,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum FrameActivity {
    Flowing,
    Idle,
    Stale,
    Unobserved,
}

pub(crate) fn sample(
    mut read: impl FnMut() -> Result<Option<FrameState>>,
    wait: impl FnOnce(),
) -> FrameDiagnostics {
    match observe(&mut read, wait) {
        Ok(diagnostics) => diagnostics,
        Err(error) => FrameDiagnostics::Error {
            reason: format!("{error:#}"),
        },
    }
}

fn observe(
    read: &mut impl FnMut() -> Result<Option<FrameState>>,
    wait: impl FnOnce(),
) -> Result<FrameDiagnostics> {
    let unavailable = || FrameDiagnostics::Unavailable {
        reason: "The Backstage driver does not support frame diagnostics".into(),
    };
    let Some(first) = read()? else {
        return Ok(unavailable());
    };
    let after_first_read = Instant::now();
    wait();
    let Some(second) = read()? else {
        return Ok(unavailable());
    };
    Ok(FrameDiagnostics::Available {
        interval_millis: after_first_read.elapsed().as_millis(),
        slots: first
            .slots
            .into_iter()
            .zip(second.slots)
            .enumerate()
            .map(|(index, (first, second))| {
                let state = if first.generation != second.generation
                    || first.completed_frames > second.completed_frames
                {
                    FrameActivity::Stale
                } else if second.generation == 0 {
                    FrameActivity::Unobserved
                } else if first.completed_frames < second.completed_frames {
                    FrameActivity::Flowing
                } else {
                    FrameActivity::Idle
                };
                FrameSlotDiagnostic {
                    slot: index as u32 + 1,
                    // Opaque 64-bit identities round-trip through JSON consumers.
                    generation: second.generation.to_string(),
                    completed_frames: second.completed_frames,
                    state,
                }
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use serde_json::json;

    #[test]
    fn older_driver_reports_unavailable_without_waiting_or_reading_again() {
        let calls = Cell::new(0);
        let result = sample(
            || {
                calls.set(calls.get() + 1);
                Ok(None)
            },
            || panic!("an unsupported driver has nothing to sample"),
        );
        assert!(matches!(result, FrameDiagnostics::Unavailable { .. }));
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn read_failure_does_not_report_activity_from_partial_samples() {
        let mut replies = [
            Ok(Some(FrameState::default())),
            Err(anyhow::anyhow!("timeout")),
        ]
        .into_iter();
        let result = sample(|| replies.next().unwrap(), || {});
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!({"state": "error", "reason": "timeout"})
        );
    }

    #[test]
    fn observation_compares_each_slot_only_with_the_same_assignment() {
        let frame = |generation, completed_frames| FrameSlot {
            generation,
            completed_frames,
        };
        let mut first = FrameState::default();
        first.slots[0] = frame(3, 4);
        first.slots[1] = frame(u64::MAX, 42);
        first.slots[2] = frame(8, 2);
        first.slots[3] = frame(6, 10);
        first.slots[4] = frame(5, 1);
        let mut second = FrameState::default();
        second.slots[0] = frame(9, 40);
        second.slots[1] = frame(u64::MAX, 42);
        second.slots[2] = frame(8, 5);
        second.slots[3] = frame(6, 9);
        second.slots[7] = frame(5, 3);
        let mut reads = [first, second].into_iter();
        let result = serde_json::to_value(sample(|| Ok(reads.next()), || {})).unwrap();
        assert_eq!(result["state"], "available");
        assert_eq!(
            result["slots"],
            json!([
                {"slot": 1, "generation": "9", "completedFrames": 40, "state": "stale"},
                {"slot": 2, "generation": u64::MAX.to_string(), "completedFrames": 42, "state": "idle"},
                {"slot": 3, "generation": "8", "completedFrames": 5, "state": "flowing"},
                {"slot": 4, "generation": "6", "completedFrames": 9, "state": "stale"},
                {"slot": 5, "generation": "0", "completedFrames": 0, "state": "stale"},
                {"slot": 6, "generation": "0", "completedFrames": 0, "state": "unobserved"},
                {"slot": 7, "generation": "0", "completedFrames": 0, "state": "unobserved"},
                {"slot": 8, "generation": "5", "completedFrames": 3, "state": "stale"}
            ])
        );
    }
}
