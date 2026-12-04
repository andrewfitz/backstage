use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

const MAX_WORKERS: usize = 32;
static WORKERS: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "e1-linger-trace")]
#[derive(Clone)]
pub struct E1LingerTrace(Arc<LingerMarkers>);

#[cfg(feature = "e1-linger-trace")]
struct LingerMarkers {
    start: Instant,
    next: AtomicUsize,
    markers: [std::sync::OnceLock<LingerMarker>; 32],
}

#[cfg(feature = "e1-linger-trace")]
#[derive(Clone, serde::Serialize)]
pub struct LingerMarker {
    pub stage: &'static str,
    #[serde(rename = "elapsedUs")]
    pub elapsed_us: u64,
    pub value: Option<i32>,
}

#[cfg(feature = "e1-linger-trace")]
impl Default for E1LingerTrace {
    fn default() -> Self {
        Self(Arc::new(LingerMarkers {
            start: Instant::now(),
            next: AtomicUsize::new(0),
            markers: std::array::from_fn(|_| std::sync::OnceLock::new()),
        }))
    }
}

#[cfg(feature = "e1-linger-trace")]
impl E1LingerTrace {
    pub(crate) fn record(&self, stage: &'static str, value: Option<i32>) {
        self.record_at(Instant::now(), stage, value);
    }

    fn record_at(&self, timestamp: Instant, stage: &'static str, value: Option<i32>) {
        let elapsed_us = timestamp.duration_since(self.0.start).as_micros() as u64;
        let index = self.0.next.fetch_add(1, Ordering::Relaxed);
        if let Some(cell) = self.0.markers.get(index) {
            let _ = cell.set(LingerMarker {
                stage,
                elapsed_us,
                value,
            });
        }
    }

    /// Snapshot without waiting for an I/O request that is still draining.
    pub fn snapshot(&self) -> Vec<LingerMarker> {
        self.0
            .markers
            .iter()
            .filter_map(|cell| cell.get().cloned())
            .collect()
    }
}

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

fn receive_completion<T>(
    response: Receiver<(Instant, Result<T>)>,
    deadline: Instant,
    #[cfg(feature = "e1-linger-trace")] trace: Option<&E1LingerTrace>,
) -> Result<T> {
    match response.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok((completed, result)) => {
            #[cfg(feature = "e1-linger-trace")]
            if let Some(trace) = trace {
                trace.record("caller-received", None);
                if completed >= deadline {
                    trace.record("caller-deadline-late-reply", None);
                }
            }
            if completed < deadline {
                result
            } else {
                Err(RequestPending.into())
            }
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            #[cfg(feature = "e1-linger-trace")]
            if let Some(trace) = trace {
                trace.record("caller-deadline-no-reply", None);
            }
            Err(RequestPending.into())
        }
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
        self.call_inner(
            timeout,
            request,
            #[cfg(feature = "e1-linger-trace")]
            None,
        )
    }

    #[cfg(feature = "e1-linger-trace")]
    pub(crate) fn call_traced<T: Send + 'static>(
        &self,
        timeout: Duration,
        request: impl FnOnce(&R, Instant) -> Result<T> + Send + 'static,
        trace: E1LingerTrace,
    ) -> Result<T> {
        self.call_inner(timeout, request, Some(trace))
    }

    fn call_inner<T: Send + 'static>(
        &self,
        timeout: Duration,
        request: impl FnOnce(&R, Instant) -> Result<T> + Send + 'static,
        #[cfg(feature = "e1-linger-trace")] trace: Option<E1LingerTrace>,
    ) -> Result<T> {
        let deadline = Instant::now() + timeout;
        if self.busy.swap(true, Ordering::AcqRel) {
            #[cfg(feature = "e1-linger-trace")]
            if let Some(trace) = &trace {
                trace.record("caller-busy", None);
            }
            return Err(RequestPending.into());
        }
        let (reply, response) = mpsc::sync_channel(1);
        #[cfg(feature = "e1-linger-trace")]
        let worker_trace = trace.clone();
        let job: Job<R> = Box::new(move |resource, busy| {
            #[cfg(feature = "e1-linger-trace")]
            if let Some(trace) = &worker_trace {
                trace.record("worker-entered", None);
            }
            let result = if Instant::now() >= deadline {
                #[cfg(feature = "e1-linger-trace")]
                if let Some(trace) = &worker_trace {
                    trace.record("worker-deadline-before-submit", None);
                }
                Err(RequestPending.into())
            } else {
                request(resource, deadline)
            };
            let completed = Instant::now();
            #[cfg(feature = "e1-linger-trace")]
            if let Some(trace) = &worker_trace {
                trace.record_at(
                    completed,
                    "worker-completed",
                    Some(i32::from(result.is_ok())),
                );
            }
            busy.store(false, Ordering::Release);
            #[cfg(feature = "e1-linger-trace")]
            if let Some(trace) = &worker_trace {
                trace.record("worker-reply-publishing", None);
            }
            let publication = reply.send((completed, result));
            #[cfg(feature = "e1-linger-trace")]
            if let Some(trace) = &worker_trace {
                trace.record("worker-reply-sent", Some(i32::from(publication.is_ok())));
            }
            let _ = publication;
        });
        #[cfg(feature = "e1-linger-trace")]
        if let Some(trace) = &trace {
            trace.record("enqueue", Some(timeout.as_millis() as i32));
        }
        if self.queue.send(job).is_err() {
            self.busy.store(false, Ordering::Release);
            bail!("Backstage driver request worker is unavailable");
        }
        receive_completion(
            response,
            deadline,
            #[cfg(feature = "e1-linger-trace")]
            trace.as_ref(),
        )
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
        assert_eq!(
            receive_completion(
                response,
                deadline,
                #[cfg(feature = "e1-linger-trace")]
                None
            )
            .unwrap(),
            42
        );

        let (reply, response) = mpsc::sync_channel(1);
        reply
            .send((completed, Err::<(), _>(anyhow::anyhow!("definitive error"))))
            .unwrap();
        assert_eq!(
            receive_completion(
                response,
                deadline,
                #[cfg(feature = "e1-linger-trace")]
                None
            )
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
                receive_completion(
                    response,
                    deadline,
                    #[cfg(feature = "e1-linger-trace")]
                    None
                )
                .unwrap_err()
                .is::<RequestPending>()
            );
        }
    }

    #[cfg(feature = "e1-linger-trace")]
    #[test]
    fn trace_distinguishes_worker_entry_from_caller_deadline_without_waiting_for_drain() {
        let trace = super::E1LingerTrace::default();
        let worker = Worker::start(|| ()).unwrap();
        let (release, hold) = mpsc::sync_channel(1);
        let result = worker.call_traced(
            Duration::from_millis(100),
            move |_, _| {
                hold.recv().unwrap();
                Ok(())
            },
            trace.clone(),
        );
        assert!(result.unwrap_err().is::<RequestPending>());
        let stages: Vec<_> = trace
            .snapshot()
            .into_iter()
            .map(|marker| marker.stage)
            .collect();
        assert_eq!(
            stages,
            ["enqueue", "worker-entered", "caller-deadline-no-reply"]
        );
        release.send(()).unwrap();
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
