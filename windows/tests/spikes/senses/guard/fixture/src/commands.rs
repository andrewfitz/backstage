use crate::protocol::Mode;
use std::io;

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Attempt(u32),
    Yield(u32),
    Rearm(u32),
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusState {
    Ready,
    Acquired,
    Yielded,
}

pub fn command(line: &str, mode: Mode, next_id: u32, state: FocusState) -> io::Result<Command> {
    if line == "done" {
        return Ok(Command::Done);
    }
    if let Some(previous) = next_id.checked_sub(1).filter(|&id| id > 0) {
        if state == FocusState::Acquired
            && (mode == Mode::FocusRepeat || mode == Mode::FocusControl && previous == 1)
            && line == format!("yield {previous}")
        {
            return Ok(Command::Yield(previous));
        }
        if mode == Mode::FocusRepeat
            && state == FocusState::Yielded
            && next_id <= 10_000
            && line == format!("rearm {previous}")
        {
            return Ok(Command::Rearm(previous));
        }
    }
    if (matches!(mode, Mode::Unguarded | Mode::Guarded)
        || (mode == Mode::FocusControl && next_id == 1)
        || (mode == Mode::FocusRepeat && state == FocusState::Ready))
        && next_id <= 10_000
        && let Some(id) = line.strip_prefix("attempt ")
        && id == next_id.to_string()
    {
        return Ok(Command::Attempt(next_id));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "expected the next 1-based attempt ID in a contention run, or done",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_control_allows_only_one_attempt_and_one_ordered_self_yield() {
        let mode = Mode::FocusControl;
        assert_eq!(
            command("attempt 1", mode, 1, FocusState::Ready).unwrap(),
            Command::Attempt(1)
        );
        assert!(command("yield 1", mode, 1, FocusState::Ready).is_err());
        assert_eq!(
            command("yield 1", mode, 2, FocusState::Acquired).unwrap(),
            Command::Yield(1)
        );
        assert!(command("yield 1", mode, 2, FocusState::Yielded).is_err());
        assert!(command("attempt 2", mode, 2, FocusState::Ready).is_err());
        assert!(command("yield 1", Mode::Unguarded, 2, FocusState::Ready).is_err());
    }

    #[test]
    fn attempts_are_explicit_contiguous_and_never_run_in_baseline() {
        for mode in [Mode::Unguarded, Mode::Guarded] {
            assert_eq!(
                command("attempt 1", mode, 1, FocusState::Ready).unwrap(),
                Command::Attempt(1)
            );
            assert!(command("attempt 1", mode, 2, FocusState::Ready).is_err());
            assert!(command("attempt 03", mode, 3, FocusState::Ready).is_err());
            assert!(command("attempt 10001", mode, 10001, FocusState::Ready).is_err());
        }
        assert!(command("attempt 1", Mode::Baseline, 1, FocusState::Ready).is_err());
        assert!(command("attempt 1", Mode::PreShow, 1, FocusState::Ready).is_err());
        assert_eq!(
            command("done", Mode::Baseline, 1, FocusState::Ready).unwrap(),
            Command::Done
        );
    }

    #[test]
    fn repeat_only_rearms_the_exact_completed_cycle() {
        let mode = Mode::FocusRepeat;
        assert!(command("rearm 1", mode, 2, FocusState::Acquired).is_err());
        assert!(command("attempt 2", mode, 2, FocusState::Yielded).is_err());
        assert!(command("rearm 2", mode, 2, FocusState::Yielded).is_err());
        assert_eq!(
            command("rearm 1", mode, 2, FocusState::Yielded).unwrap(),
            Command::Rearm(1)
        );
        assert!(command("yield 1", mode, 2, FocusState::Ready).is_err());
        assert_eq!(
            command("attempt 2", mode, 2, FocusState::Ready).unwrap(),
            Command::Attempt(2)
        );
        assert!(command("rearm 10000", mode, 10001, FocusState::Yielded).is_err());
    }
}
