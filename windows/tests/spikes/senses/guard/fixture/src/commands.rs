use crate::protocol::Mode;
use std::io;

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Attempt(u32),
    Yield,
    Done,
}

pub fn command(line: &str, mode: Mode, next_id: u32, yielded: bool) -> io::Result<Command> {
    if line == "done" {
        return Ok(Command::Done);
    }
    if mode == Mode::FocusControl && line == "yield 1" && next_id == 2 && !yielded {
        return Ok(Command::Yield);
    }
    if (matches!(mode, Mode::Unguarded | Mode::Guarded)
        || (mode == Mode::FocusControl && next_id == 1))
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
            command("attempt 1", mode, 1, false).unwrap(),
            Command::Attempt(1)
        );
        assert!(command("yield 1", mode, 1, false).is_err());
        assert_eq!(command("yield 1", mode, 2, false).unwrap(), Command::Yield);
        assert!(command("yield 1", mode, 2, true).is_err());
        assert!(command("attempt 2", mode, 2, false).is_err());
        assert!(command("yield 1", Mode::Unguarded, 2, false).is_err());
    }

    #[test]
    fn attempts_are_explicit_contiguous_and_never_run_in_baseline() {
        for mode in [Mode::Unguarded, Mode::Guarded] {
            assert_eq!(
                command("attempt 1", mode, 1, false).unwrap(),
                Command::Attempt(1)
            );
            assert!(command("attempt 1", mode, 2, false).is_err());
            assert!(command("attempt 03", mode, 3, false).is_err());
            assert!(command("attempt 10001", mode, 10001, false).is_err());
        }
        assert!(command("attempt 1", Mode::Baseline, 1, false).is_err());
        assert!(command("attempt 1", Mode::PreShow, 1, false).is_err());
        assert_eq!(
            command("done", Mode::Baseline, 1, false).unwrap(),
            Command::Done
        );
    }
}
