use anyhow::{Context, Result, bail, ensure};
use std::io;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

pub(crate) const FRAME_WAIT: Duration = Duration::from_secs(20);
const Q35_START_WAIT: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug)]
pub(crate) enum Reply {
    Ready {
        q35: bool,
    },
    Painted(usize),
    Matched(usize),
    #[cfg(feature = "e1-doctor")]
    Holding(usize),
    #[cfg(feature = "e1-doctor")]
    Held(usize),
}

impl Reply {
    pub(crate) fn budget(self) -> Duration {
        match self {
            Self::Ready { q35: true } => Q35_START_WAIT,
            _ => FRAME_WAIT,
        }
    }

    fn label(self) -> String {
        match self {
            Self::Ready { .. } => "startup readiness".into(),
            Self::Painted(phase) => format!("phase {phase} paint acknowledgement"),
            Self::Matched(phase) => format!("phase {phase} frame match"),
            #[cfg(feature = "e1-doctor")]
            Self::Holding(phase) => format!("phase {phase} repaint hold"),
            #[cfg(feature = "e1-doctor")]
            Self::Held(phase) => format!("phase {phase} repaint release"),
        }
    }
}

pub(crate) fn wait_for_reply(
    reply: Reply,
    output: &Receiver<io::Result<String>>,
    mut exited: impl FnMut() -> Result<Option<String>>,
    verify: impl Fn() -> Result<()>,
) -> Result<String> {
    receive(reply, reply.budget(), output, &mut exited, verify)
}

fn receive(
    reply: Reply,
    budget: Duration,
    output: &Receiver<io::Result<String>>,
    mut exited: impl FnMut() -> Result<Option<String>>,
    verify: impl Fn() -> Result<()>,
) -> Result<String> {
    let stage = reply.label();
    let deadline = Instant::now() + budget;
    loop {
        verify().with_context(|| format!("Revalidate E1 display during {stage}"))?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            if let Some(status) = exited()? {
                bail!("E1 cue worker exited with {status} before {stage}; see worker stderr");
            }
            bail!("Timed out waiting for E1 cue worker {stage}; see worker stderr");
        }
        match output.recv_timeout(POLL.min(remaining)) {
            Ok(line) => {
                let line = line.with_context(|| format!("Read E1 cue worker {stage}"))?;
                verify().with_context(|| format!("Revalidate E1 display after {stage}"))?;
                let expected = match reply {
                    Reply::Ready { .. } => Some("ready"),
                    Reply::Painted(_) => Some("painted"),
                    #[cfg(feature = "e1-doctor")]
                    Reply::Holding(_) => Some("holding"),
                    _ => None,
                };
                ensure!(
                    expected.is_none_or(|value| line == value),
                    "Unexpected E1 cue worker {stage} reply"
                );
                return Ok(line);
            }
            Err(error) => {
                if let Some(status) = exited()? {
                    bail!("E1 cue worker exited with {status} before {stage}; see worker stderr");
                }
                if error == RecvTimeoutError::Disconnected {
                    bail!("E1 cue worker stdout disconnected before {stage}; see worker stderr");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, sync::mpsc};

    #[test]
    fn only_q35_startup_has_the_cold_budget() {
        assert_eq!(
            Reply::Ready { q35: true }.budget(),
            Duration::from_secs(120)
        );
        assert_eq!(Reply::Ready { q35: false }.budget(), FRAME_WAIT);
        assert_eq!(Reply::Painted(0).budget(), FRAME_WAIT);
        assert_eq!(Reply::Matched(1).budget(), FRAME_WAIT);
        #[cfg(feature = "e1-doctor")]
        {
            assert_eq!(Reply::Holding(0).budget(), FRAME_WAIT);
            assert_eq!(Reply::Held(0).budget(), FRAME_WAIT);
        }
    }

    #[test]
    fn distinguishes_ready_exit_paint_timeout_and_invalid_ack() {
        let (send, receive_line) = mpsc::channel();
        let error = receive(
            Reply::Painted(1),
            Duration::ZERO,
            &receive_line,
            || Ok(None),
            || Ok(()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("phase 1 paint acknowledgement"));
        send.send(Ok("ready".into())).unwrap();
        let error =
            wait_for_reply(Reply::Painted(0), &receive_line, || Ok(None), || Ok(())).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Unexpected E1 cue worker phase 0 paint acknowledgement")
        );
        drop(send);
        let error = wait_for_reply(
            Reply::Ready { q35: true },
            &receive_line,
            || Ok(Some("exit code 1".into())),
            || Ok(()),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("exit code 1 before startup readiness")
        );
    }

    #[test]
    fn a_valid_reply_requires_fresh_display_revalidation() {
        let (send, receive_line) = mpsc::channel();
        send.send(Ok("ready".into())).unwrap();
        let checks = Cell::new(0);
        let error = wait_for_reply(
            Reply::Ready { q35: false },
            &receive_line,
            || Ok(None),
            || {
                checks.set(checks.get() + 1);
                ensure!(checks.get() == 1, "lease changed");
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(checks.get(), 2);
        assert!(
            error
                .to_string()
                .contains("Revalidate E1 display after startup readiness")
        );
    }
}
