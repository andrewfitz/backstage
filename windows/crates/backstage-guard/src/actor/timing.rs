use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

const IDLE: u32 = 0;
const ARMED: u32 = 1;
const AMBIGUOUS: u32 = 2;
const PASSED_THROUGH: u32 = 3;
const OFFSET: u32 = 4;

/// Single-use measurement window for one E3 physical pointer attempt.
/// Rejects overlapping callback arrivals and optionally retains native QPC bounds.
#[derive(Clone, Default)]
pub struct CursorTrial {
    state: Arc<AtomicU64>,
    clock: Option<Arc<Clock>>,
}

#[derive(Default)]
struct Clock {
    sample: Mutex<Option<(u64, CursorTrialTiming)>>,
    fault: AtomicBool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CursorTrialTiming {
    pub qpc: i64,
    pub qpc_end: i64,
    pub target_x: i32,
    pub target_y: i32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CursorTrialError {
    AlreadyArmed,
    NoCallback,
    Ambiguous,
    PassedThrough,
    Exhausted,
    ClockUnavailable,
    UnexpectedCallback,
}

impl CursorTrial {
    pub fn timed() -> Self {
        Self {
            state: Arc::default(),
            clock: Some(Arc::default()),
        }
    }

    #[cfg(any(windows, test))]
    pub(super) fn captures_clock(&self) -> bool {
        self.clock.is_some()
    }

    pub fn verify_timed(&self) -> Result<(), CursorTrialError> {
        let clock = self
            .clock
            .as_ref()
            .ok_or(CursorTrialError::ClockUnavailable)?;
        if clock.fault.load(Ordering::Acquire) {
            return Err(CursorTrialError::UnexpectedCallback);
        }
        Ok(())
    }

    pub fn arm(&self) -> Result<(), CursorTrialError> {
        if self.clock.is_some() {
            self.verify_timed()?;
        }
        let state = self.state.load(Ordering::Acquire);
        if state as u32 != IDLE {
            return Err(CursorTrialError::AlreadyArmed);
        }
        let next = (state >> 32)
            .checked_add(1)
            .filter(|&next| next <= u64::from(u32::MAX))
            .ok_or(CursorTrialError::Exhausted)?;
        self.state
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
        let previous = self.close();
        Self::duration(previous)
    }

    pub fn has_observation(&self) -> bool {
        self.state.load(Ordering::Acquire) as u32 > ARMED
    }

    pub fn finish_timed(&self) -> Result<CursorTrialTiming, CursorTrialError> {
        self.verify_timed()?;
        let clock = self
            .clock
            .as_ref()
            .ok_or(CursorTrialError::ClockUnavailable)?;
        let mut sample = clock
            .sample
            .lock()
            .map_err(|_| CursorTrialError::Ambiguous)?;
        let previous = self.close();
        Self::duration(previous)?;
        let (generation, times) = sample.take().ok_or(CursorTrialError::ClockUnavailable)?;
        if generation != previous >> 32 {
            return Err(CursorTrialError::Ambiguous);
        }
        self.verify_timed()?;
        Ok(times)
    }

    fn close(&self) -> u64 {
        self.state.fetch_and(!u64::from(u32::MAX), Ordering::AcqRel)
    }

    fn duration(state: u64) -> Result<u64, CursorTrialError> {
        match state as u32 {
            IDLE | ARMED => Err(CursorTrialError::NoCallback),
            AMBIGUOUS => Err(CursorTrialError::Ambiguous),
            PASSED_THROUGH => Err(CursorTrialError::PassedThrough),
            measured => Ok(u64::from(measured - OFFSET)),
        }
    }

    #[cfg(any(windows, test))]
    pub(super) fn generation(&self) -> Option<u64> {
        let state = self.state.load(Ordering::Acquire);
        (state as u32 != IDLE).then_some(state >> 32)
    }

    #[cfg(any(windows, test))]
    pub(super) fn record_timed(
        &self,
        generation: Option<u64>,
        times: Option<CursorTrialTiming>,
        suppressed: bool,
    ) {
        let Some(clock) = &self.clock else {
            return;
        };
        let (Some(generation), Some(times), Ok(mut sample)) =
            (generation, times, clock.sample.try_lock())
        else {
            clock.fault.store(true, Ordering::Release);
            return;
        };
        if times.qpc <= 0 || times.qpc_end <= times.qpc || self.generation() != Some(generation) {
            clock.fault.store(true, Ordering::Release);
            return;
        }
        *sample = Some((generation, times));
        // Publish the complete timestamp pair before the reader sees the callback.
        self.record(generation, 0, suppressed);
    }

    #[cfg(any(windows, test))]
    pub(super) fn record(&self, generation: u64, duration_ns: u64, suppressed: bool) {
        let measured = u32::try_from(duration_ns)
            .unwrap_or(u32::MAX)
            .saturating_add(OFFSET);
        let _ = self
            .state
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

    fn stamp() -> Option<CursorTrialTiming> {
        Some(CursorTrialTiming {
            qpc: 10,
            qpc_end: 20,
            target_x: -8,
            target_y: 32,
        })
    }

    #[test]
    fn timed_samples_close_exactly_one_generation() {
        let trial = CursorTrial::timed();
        assert!(trial.captures_clock());
        assert!(!CursorTrial::default().captures_clock());
        for _ in 0..10_000 {
            trial.arm().unwrap();
            assert!(!trial.has_observation());
            trial.record_timed(trial.generation(), stamp(), true);
            assert!(trial.has_observation());
            assert_eq!(trial.finish_timed(), Ok(stamp().unwrap()));
            assert!(!trial.has_observation());
        }
        trial.arm().unwrap();
        trial.record_timed(trial.generation(), stamp(), true);
        trial.record_timed(trial.generation(), stamp(), true);
        assert_eq!(trial.finish_timed(), Err(CursorTrialError::Ambiguous));
    }

    #[test]
    fn untimed_late_and_contended_callbacks_cannot_qualify() {
        let trial = CursorTrial::timed();
        trial.arm().unwrap();
        let stale = trial.generation();
        assert_eq!(trial.finish_timed(), Err(CursorTrialError::NoCallback));
        trial.arm().unwrap();
        trial.record_timed(stale, stamp(), true);
        assert_eq!(
            trial.finish_timed(),
            Err(CursorTrialError::UnexpectedCallback)
        );

        let trial = CursorTrial::timed();
        trial.arm().unwrap();
        trial.record_timed(trial.generation(), None, false);
        assert_eq!(
            trial.finish_timed(),
            Err(CursorTrialError::UnexpectedCallback)
        );

        let trial = CursorTrial::timed();
        trial.record_timed(None, stamp(), true);
        assert_eq!(trial.arm(), Err(CursorTrialError::UnexpectedCallback));

        let trial = CursorTrial::timed();
        trial.arm().unwrap();
        let _occupied = trial.clock.as_ref().unwrap().sample.lock().unwrap();
        trial.record_timed(trial.generation(), stamp(), true);
        assert_eq!(
            trial.finish_timed(),
            Err(CursorTrialError::UnexpectedCallback)
        );
    }
}
