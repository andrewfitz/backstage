use std::{
    io, thread,
    time::{Duration, Instant},
};

const CANCEL_GRACE: Duration = Duration::from_secs(3);

pub enum StageQueryReply<T> {
    Complete(T),
    Cancelled,
    TimedOut,
}

/// The caller reserves the exchange until this function consumes the reply.
/// The control message has no reply of its own.
pub(crate) fn await_reply<T>(
    mut deadline: Instant,
    poll: Duration,
    cancelled: impl Fn() -> bool,
    reply_ready: impl Fn() -> io::Result<bool>,
    send_cancel: impl Fn() -> io::Result<()>,
    receive_reply: impl FnOnce() -> io::Result<T>,
) -> io::Result<StageQueryReply<T>> {
    let mut interruption = None;
    loop {
        if reply_ready()? {
            let reply = receive_reply()?;
            return Ok(interruption.unwrap_or(StageQueryReply::Complete(reply)));
        }
        let expired = Instant::now() >= deadline;
        if interruption.is_none() {
            let caller_cancelled = cancelled();
            if caller_cancelled || expired {
                send_cancel()?;
                interruption = Some(if caller_cancelled {
                    StageQueryReply::Cancelled
                } else {
                    StageQueryReply::TimedOut
                });
                deadline = Instant::now() + CANCEL_GRACE;
            }
        } else if expired {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "isolated stage did not finish the cancelled query",
            ));
        }
        thread::sleep(poll);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    #[test]
    fn cancelled_or_timed_out_query_consumes_only_its_reply() {
        for caller_cancelled in [true, false] {
            let replies = RefCell::new(VecDeque::new());
            let cancelled = Cell::new(false);
            let result = await_reply(
                Instant::now(),
                Duration::ZERO,
                || caller_cancelled,
                || Ok(!replies.borrow().is_empty()),
                || {
                    assert!(!cancelled.replace(true));
                    replies.borrow_mut().extend(["query", "next operation"]);
                    Ok(())
                },
                || Ok(replies.borrow_mut().pop_front().unwrap()),
            )
            .unwrap();
            if caller_cancelled {
                assert!(matches!(result, StageQueryReply::Cancelled));
            } else {
                assert!(matches!(result, StageQueryReply::TimedOut));
            }
            assert!(cancelled.get());
            assert_eq!(replies.into_inner(), ["next operation"]);
        }
    }

    #[test]
    fn custody_loss_after_cancellation_aborts_the_exchange() {
        let lost = Cell::new(false);
        let result = await_reply(
            Instant::now() + Duration::from_secs(10),
            Duration::ZERO,
            || true,
            || {
                if lost.get() {
                    Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "custody lost",
                    ))
                } else {
                    Ok(false)
                }
            },
            || {
                lost.set(true);
                Ok(())
            },
            || -> io::Result<()> { panic!("must not read from a revoked stage") },
        );
        assert_eq!(
            result.err().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn a_completed_reply_wins_the_race_with_cancellation() {
        let result = await_reply(
            Instant::now(),
            Duration::ZERO,
            || true,
            || Ok(true),
            || panic!("completed query does not need control"),
            || Ok("query reply"),
        )
        .unwrap();
        assert!(matches!(result, StageQueryReply::Complete("query reply")));
    }
}
