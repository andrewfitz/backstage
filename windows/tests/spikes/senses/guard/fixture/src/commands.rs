use crate::protocol::Mode;
use std::io;

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Attempt(u32),
    Done,
}

pub fn command(line: &str, mode: Mode, next_id: u32) -> io::Result<Command> {
    if line == "done" {
        return Ok(Command::Done);
    }
    if matches!(mode, Mode::Unguarded | Mode::Guarded)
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
    fn attempts_are_explicit_contiguous_and_never_run_in_baseline() {
        for mode in [Mode::Unguarded, Mode::Guarded] {
            assert_eq!(command("attempt 1", mode, 1).unwrap(), Command::Attempt(1));
            assert!(command("attempt 1", mode, 2).is_err());
            assert!(command("attempt 03", mode, 3).is_err());
            assert!(command("attempt 10001", mode, 10001).is_err());
        }
        assert!(command("attempt 1", Mode::Baseline, 1).is_err());
        assert!(command("attempt 1", Mode::PreShow, 1).is_err());
        assert_eq!(command("done", Mode::Baseline, 1).unwrap(), Command::Done);
    }
}
