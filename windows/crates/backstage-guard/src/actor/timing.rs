use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

const IDLE: u32 = 0;
const ARMED: u32 = 1;
const AMBIGUOUS: u32 = 2;
const PASSED_THROUGH: u32 = 3;
const OFFSET: u32 = 4;

/// Single-use measurement window for one E3 physical pointer attempt.
/// Retains only elapsed nanoseconds and rejects overlapping callback arrivals.
#[derive(Clone, Default)]
pub struct CursorTrial(Arc<AtomicU64>);

#[derive(Debug, PartialEq, Eq)]
pub enum CursorTrialError {
    AlreadyArmed,
    NoCallback,
    Ambiguous,
    PassedThrough,
    Exhausted,
}

impl CursorTrial {
    pub fn arm(&self) -> Result<(), CursorTrialError> {
        let state = self.0.load(Ordering::Acquire);
        if state as u32 != IDLE {
            return Err(CursorTrialError::AlreadyArmed);
        }
        let next = (state >> 32)
            .checked_add(1)
            .filter(|&next| next <= u64::from(u32::MAX))
            .ok_or(CursorTrialError::Exhausted)?;
        self.0
            .compare_exchange(
                state,
                (next << 32) | u64::from(ARMED),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map(|_| ())
            .map_err(|_| CursorTrialError::AlreadyArmed)
    }

    pub fn finish(&self) -> Result<u64, CursorTrialError> {
        let previous = self.0.fetch_and(!u64::from(u32::MAX), Ordering::AcqRel);
        match previous as u32 {
            IDLE | ARMED => Err(CursorTrialError::NoCallback),
            AMBIGUOUS => Err(CursorTrialError::Ambiguous),
            PASSED_THROUGH => Err(CursorTrialError::PassedThrough),
            measured => Ok(u64::from(measured - OFFSET)),
        }
    }

    #[cfg(any(windows, test))]
    pub(super) fn generation(&self) -> Option<u64> {
        let state = self.0.load(Ordering::Acquire);
        (state as u32 != IDLE).then_some(state >> 32)
    }

    #[cfg(any(windows, test))]
    pub(super) fn record(&self, generation: u64, duration_ns: u64, suppressed: bool) {
        let measured = u32::try_from(duration_ns)
            .unwrap_or(u32::MAX)
            .saturating_add(OFFSET);
        let _ = self
            .0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                if state >> 32 != generation {
                    return None;
                }
                let next = match state as u32 {
                    IDLE => return None,
                    ARMED if suppressed => measured,
                    ARMED => PASSED_THROUGH,
                    _ => AMBIGUOUS,
                };
                Some((generation << 32) | u64::from(next))
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_must_belong_to_one_open_trial() {
        let trial = CursorTrial::default();
        assert_eq!(trial.generation(), None);
        trial.record(0, 500, true);
        assert_eq!(trial.finish(), Err(CursorTrialError::NoCallback));
        trial.arm().unwrap();
        assert_eq!(trial.arm(), Err(CursorTrialError::AlreadyArmed));
        let first = trial.generation().unwrap();
        trial.record(first, 500, true);
        assert_eq!(trial.finish(), Ok(500));
        trial.arm().unwrap();
        let second = trial.generation().unwrap();
        trial.record(first, 600, true);
        trial.record(second, 700, true);
        trial.record(second, 800, true);
        assert_eq!(trial.finish(), Err(CursorTrialError::Ambiguous));
        trial.arm().unwrap();
        assert_eq!(trial.finish(), Err(CursorTrialError::NoCallback));
        trial.arm().unwrap();
        trial.record(trial.generation().unwrap(), 1, false);
        assert_eq!(trial.finish(), Err(CursorTrialError::PassedThrough));
    }
}
