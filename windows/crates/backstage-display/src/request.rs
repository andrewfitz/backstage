use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

const MAX_WORKERS: usize = 32;
static WORKERS: AtomicUsize = AtomicUsize::new(0);

/// An issued request either exceeded its deadline or is still being drained.
/// Its output must not be used to replay the operation.
#[derive(Debug)]
pub(crate) struct RequestPending;

impl fmt::Display for RequestPending {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Backstage driver request timed out or is awaiting completion")
    }
}

impl std::error::Error for RequestPending {}

/// Report a late request as ambiguous even when it wins the cancel race.
/// The drain runs before the worker can drop the kernel's storage or accept
/// another call on the same handle.
pub(crate) fn settle_pending(
    signalled: bool,
    cancel: impl FnOnce(),
    complete: impl FnOnce(bool) -> Result<()>,
) -> Result<()> {
    if signalled {
        return complete(false);
    }
    cancel();
    let _ = complete(true);
    Err(RequestPending.into())
}

struct WorkerPermit;

impl WorkerPermit {
    fn acquire() -> Result<Self> {
        WORKERS
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_WORKERS).then_some(count + 1)
            })
            .map(|_| Self)
            .map_err(|_| anyhow::anyhow!("Backstage driver request worker limit reached"))
    }
}

impl Drop for WorkerPermit {
    fn drop(&mut self) {
        WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}

type Job<R> = Box<dyn FnOnce(&R, &AtomicBool) + Send>;

fn receive_completion<T>(response: Receiver<(Instant, Result<T>)>, deadline: Instant) -> Result<T> {
    match response.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok((completed, result)) if completed < deadline => result,
        Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => Err(RequestPending.into()),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            bail!("Backstage driver request worker disconnected")
        }
    }
}

/// Each handle gets at most one worker and one outstanding request. A stalled
/// worker owns the handle and request until the OS completes the I/O. Dropping
/// the public client disconnects the worker without joining it.
pub(crate) struct Worker<R> {
    queue: Sender<Job<R>>,
    busy: Arc<AtomicBool>,
}

impl<R: 'static> Worker<R> {
    pub(crate) fn start(init: impl FnOnce() -> R + Send + 'static) -> Result<Self> {
        let permit = WorkerPermit::acquire()?;
        let (queue, incoming) = mpsc::channel::<Job<R>>();
        let busy = Arc::new(AtomicBool::new(false));
        let running = busy.clone();
        thread::Builder::new()
            .name("backstage-display-io".into())
            .spawn(move || {
                let _permit = permit;
                let resource = init();
                for job in incoming {
                    job(&resource, &running);
                }
            })
            .context("Start Backstage driver request worker")?;
        Ok(Self { queue, busy })
    }

    pub(crate) fn call<T: Send + 'static>(
        &self,
        timeout: Duration,
        request: impl FnOnce(&R, Instant) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let deadline = Instant::now() + timeout;
        if self.busy.swap(true, Ordering::AcqRel) {
            return Err(RequestPending.into());
        }
        let (reply, response) = mpsc::sync_channel(1);
        let job: Job<R> = Box::new(move |resource, busy| {
            let result = if Instant::now() >= deadline {
                Err(RequestPending.into())
            } else {
                request(resource, deadline)
            };
            let completed = Instant::now();
            busy.store(false, Ordering::Release);
            let _ = reply.send((completed, result));
        });
        if self.queue.send(job).is_err() {
            self.busy.store(false, Ordering::Release);
            bail!("Backstage driver request worker is unavailable");
        }
        receive_completion(response, deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::{RequestPending, Worker, receive_completion, settle_pending};
    use std::cell::RefCell;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn timely_completion_retains_its_result_for_a_late_observer() {
        let deadline = Instant::now() - Duration::from_secs(1);
        let completed = deadline - Duration::from_nanos(1);

        let (reply, response) = mpsc::sync_channel(1);
        reply.send((completed, Ok(42))).unwrap();
        assert_eq!(receive_completion(response, deadline).unwrap(), 42);

        let (reply, response) = mpsc::sync_channel(1);
        reply
            .send((completed, Err::<(), _>(anyhow::anyhow!("definitive error"))))
            .unwrap();
        assert_eq!(
            receive_completion(response, deadline)
                .unwrap_err()
                .to_string(),
            "definitive error"
        );
    }

    #[test]
    fn completion_at_or_after_the_deadline_is_pending() {
        let deadline = Instant::now() - Duration::from_secs(1);
        for completed in [deadline, deadline + Duration::from_nanos(1)] {
            let (reply, response) = mpsc::sync_channel(1);
            reply.send((completed, Ok(()))).unwrap();
            assert!(
                receive_completion(response, deadline)
                    .unwrap_err()
                    .is::<RequestPending>()
            );
        }
    }

    #[test]
    fn late_completion_requests_cancellation_then_drains_without_using_the_result() {
        let calls = RefCell::new(Vec::new());
        let result = settle_pending(
            false,
            || calls.borrow_mut().push("cancel"),
            |wait| {
                assert!(wait);
                calls.borrow_mut().push("drain");
                Ok(())
            },
        );
        assert!(result.unwrap_err().is::<RequestPending>());
        assert_eq!(*calls.borrow(), ["cancel", "drain"]);
    }

    #[test]
    fn stalled_request_times_out_and_rejects_a_second_submission() {
        let worker = Worker::start(|| ()).unwrap();
        let (started, entered) = mpsc::sync_channel(1);
        let (release, hold) = mpsc::sync_channel(1);
        let result = worker.call(Duration::from_millis(100), move |_, _| {
            started.send(()).unwrap();
            hold.recv().unwrap();
            Ok(())
        });
        assert!(result.unwrap_err().is::<RequestPending>());
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            worker
                .call(Duration::from_secs(1), |_, _| {
                    panic!("a new request must not enter before reconciliation");
                    #[allow(unreachable_code)]
                    Ok(())
                })
                .unwrap_err()
                .is::<RequestPending>()
        );
        release.send(()).unwrap();
    }

    #[test]
    fn drop_does_not_wait_for_kernel_completion_or_release_resources_early() {
        struct Resource(mpsc::SyncSender<()>);
        impl Drop for Resource {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (dropped, closed) = mpsc::sync_channel(1);
        let worker = Worker::start(move || Resource(dropped)).unwrap();
        let (started, entered) = mpsc::sync_channel(1);
        let (release, hold) = mpsc::sync_channel(1);
        assert!(
            worker
                .call(Duration::from_millis(100), move |_, _| {
                    started.send(()).unwrap();
                    hold.recv().unwrap();
                    Ok(())
                })
                .unwrap_err()
                .is::<RequestPending>()
        );
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(worker);
        assert!(closed.try_recv().is_err());
        release.send(()).unwrap();
        closed.recv_timeout(Duration::from_secs(2)).unwrap();
    }
}
