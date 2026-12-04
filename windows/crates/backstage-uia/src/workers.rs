use super::Error;
use backstage_launch::ProcessIdentity;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{
    Arc, Mutex,
    mpsc::{Receiver, RecvTimeoutError},
};
use std::time::{Duration, Instant};

const STARTED: u8 = 1;
const CANCELLED: u8 = 2;

pub(super) fn receive_cancellable<T>(
    receiver: &Receiver<T>,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<T, Error> {
    const POLL: Duration = Duration::from_millis(50);
    loop {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Error::Timeout);
        }
        match receiver.recv_timeout(remaining.min(POLL)) {
            Err(RecvTimeoutError::Timeout) => {}
            _ if cancelled() => return Err(Error::Cancelled),
            Err(RecvTimeoutError::Disconnected) => return Err(Error::Unavailable),
            Ok(event) => return Ok(event),
        }
    }
}

#[derive(Default)]
pub(super) struct ActionGate(AtomicU8);

impl ActionGate {
    pub(super) fn started(&self) -> bool {
        self.0.load(Ordering::Acquire) & STARTED != 0
    }

    pub(super) fn timeout(&self) -> Error {
        self.0.fetch_or(CANCELLED, Ordering::AcqRel);
        if self.started() {
            Error::DeliveryUnknown
        } else {
            Error::Timeout
        }
    }

    pub(super) fn begin(&self, deadline: Instant) -> Result<(), Error> {
        // Cancellation and admission share one atomic state. A committed call may
        // still be in flight when the caller times out.
        let mut state = self.0.load(Ordering::Acquire);
        while state & CANCELLED == 0 && Instant::now() < deadline {
            match self.0.compare_exchange(
                state,
                state | STARTED,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(()),
                Err(current) => state = current,
            }
        }
        Err(self.timeout())
    }
}

pub(super) struct Pool<T> {
    entries: Mutex<Vec<Entry<T>>>,
    capacity: usize,
}

struct Entry<T> {
    identity: ProcessIdentity,
    slot: Arc<Slot<T>>,
}

struct Slot<T> {
    worker: T,
    working: AtomicBool,
}

/// The job owns this until its effects and provider calls have finished.
pub(super) struct Reservation<T>(Arc<Slot<T>>);

impl<T> Reservation<T> {
    pub(super) fn worker(&self) -> &T {
        &self.0.worker
    }
}

impl<T> Drop for Reservation<T> {
    fn drop(&mut self) {
        self.0.working.store(false, Ordering::Release);
    }
}

impl<T> Pool<T> {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
            capacity,
        }
    }

    pub(super) fn reserve(
        &self,
        identity: ProcessIdentity,
        start: impl FnOnce() -> Result<T, Error>,
    ) -> Result<Reservation<T>, Error> {
        let mut entries = self.entries.lock().map_err(|_| Error::Unavailable)?;
        let mut entry =
            if let Some(index) = entries.iter().position(|entry| entry.identity == identity) {
                if entries[index].slot.working.load(Ordering::Acquire) {
                    return Err(Error::Busy);
                }
                entries.remove(index)
            } else if entries.len() < self.capacity {
                Entry {
                    identity,
                    slot: Arc::new(Slot {
                        worker: start()?,
                        working: AtomicBool::new(false),
                    }),
                }
            } else {
                // Reassign the least recently used idle worker. Its thread and COM client stay alive.
                let index = entries
                    .iter()
                    .position(|entry| !entry.slot.working.load(Ordering::Acquire))
                    .ok_or(Error::Busy)?;
                entries.remove(index)
            };
        entry.identity = identity;
        entry.slot.working.store(true, Ordering::Release);
        let reservation = Reservation(entry.slot.clone());
        entries.push(entry);
        Ok(reservation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn cancellation_interrupts_a_read_with_no_provider_events() {
        use std::cell::Cell;

        let (sender, receiver) = mpsc::channel::<u32>();
        let checks = Cell::new(0);
        let deadline = Instant::now() + Duration::from_secs(2);
        let result = receive_cancellable(&receiver, deadline, &|| {
            checks.set(checks.get() + 1);
            checks.get() > 1
        });
        assert_eq!(result, Err(Error::Cancelled));
        sender.send(72).unwrap();
        assert_eq!(
            receive_cancellable(&receiver, deadline, &|| true),
            Err(Error::Cancelled)
        );
        assert_eq!(receive_cancellable(&receiver, deadline, &|| false), Ok(72));
    }

    fn target(pid: u32, created_at: u64) -> ProcessIdentity {
        ProcessIdentity { pid, created_at }
    }

    #[test]
    fn stuck_runner_pins_its_exact_identity_while_another_runner_completes() {
        let pool = Pool::new(2);
        let (started, running) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let (finished, complete) = mpsc::channel();
        let blocked = target(5, 1);
        let healthy = target(5, 2);
        let third = target(6, 1);
        let stuck = pool.reserve(blocked, || Ok(0)).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                started.send(()).unwrap();
                if proceed.recv_timeout(Duration::from_secs(5)).is_ok() {
                    drop(stuck);
                    finished.send(()).unwrap();
                }
            });
            running.recv().unwrap();

            let peer = pool.reserve(healthy, || Ok(1)).unwrap();
            assert_eq!(*peer.worker(), 1);
            assert!(matches!(
                pool.reserve(blocked, || unreachable!()),
                Err(Error::Busy)
            ));
            assert!(matches!(
                pool.reserve(third, || unreachable!()),
                Err(Error::Busy)
            ));

            let (peer_done, peer_result) = mpsc::channel();
            scope.spawn(move || {
                let result = peer.worker() + 10;
                drop(peer);
                peer_done.send(result).unwrap();
            });
            assert_eq!(
                peer_result.recv_timeout(Duration::from_secs(5)).unwrap(),
                11
            );
            let reassigned = pool.reserve(third, || unreachable!()).unwrap();
            assert_eq!(*reassigned.worker(), 1);
            assert!(matches!(
                pool.reserve(blocked, || unreachable!()),
                Err(Error::Busy)
            ));

            release.send(()).unwrap();
            complete.recv().unwrap();
            assert_eq!(
                *pool.reserve(blocked, || unreachable!()).unwrap().worker(),
                0
            );
        });
    }

    #[test]
    fn expired_or_cancelled_jobs_cannot_admit_an_effect() {
        let cancelled = ActionGate::default();
        assert_eq!(cancelled.timeout(), Error::Timeout);
        assert_eq!(
            cancelled.begin(Instant::now() + Duration::from_secs(5)),
            Err(Error::Timeout)
        );
        assert!(!cancelled.started());

        let expired = ActionGate::default();
        assert_eq!(expired.begin(Instant::now()), Err(Error::Timeout));
        assert!(!expired.started());

        let started = ActionGate::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        assert_eq!(started.begin(deadline), Ok(()));
        assert_eq!(started.timeout(), Error::DeliveryUnknown);
        assert_eq!(started.begin(deadline), Err(Error::DeliveryUnknown));
    }
}
