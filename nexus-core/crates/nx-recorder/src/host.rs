//! Async integration for the synchronous recorder service.
//!
//! The service serializes every operation on one lock and may fsync while holding it, so all of it runs on
//! one dedicated worker thread and the runtime only awaits the answers. A queued job always runs even if its
//! waiter is dropped, so a client disconnect cannot abandon a committed chunk or publish.
//!
//! Admission is bounded per lane: normal calls (`recorder_backpressure`) and the scheduler's background jobs
//! (`recorder_background_full`) cannot starve each other. Detach notifications bypass both through a coalesced,
//! bounded reserve; when it fills, overflow becomes a scan of the tracked active owner. If `startup` fails the
//! host fails closed (`recorder_startup_failed`).
//!
//! `close()` closes the scheduler first; only the scheduler's close future may still use `call_background`.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

use crate::{RecorderError, Result};

/// Matches the state coalescing interval, so coalesced state reaches a subscriber within about a second.
pub const SWEEP_INTERVAL: Duration = Duration::from_millis(500);
/// Queued or running normal service calls; beyond this callers get a retryable 503.
pub const MAX_PENDING_CALLS: usize = 32;
/// The scheduler's lane, independent of normal calls and control jobs.
pub const MAX_PENDING_BACKGROUND: usize = 8;
/// Generic fire-and-forget jobs.
pub const MAX_PENDING_CONTROL: usize = 16;
/// Distinct stream ids waiting for the detach drain.
pub const MAX_PENDING_DETACH: usize = 256;
pub const BACKPRESSURE_RETRY_AFTER: u64 = 1;

tokio::task_local! {
    static SCHEDULER_CLOSING: ();
}

/// The recorder host cannot run this operation now; callers answer 503 (retry when advertised).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecorderUnavailable {
    pub code: &'static str,
    pub message: &'static str,
    pub retry_after: Option<u64>,
}

impl RecorderUnavailable {
    pub const STATUS: u16 = 503;

    fn new(message: &'static str) -> Self {
        Self { code: "recorder_unavailable", message, retry_after: None }
    }

    fn busy(code: &'static str, message: &'static str) -> Self {
        Self { code, message, retry_after: Some(BACKPRESSURE_RETRY_AFTER) }
    }
}

impl std::fmt::Display for RecorderUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for RecorderUnavailable {}

/// What the host itself needs from the recorder service. Every method runs on the recorder worker.
pub trait HostService: Send + Sync + 'static {
    fn startup(&self) -> Result<()>;
    fn sweep(&self) -> Result<()>;
    fn on_stream_detached(&self, stream_id: &str) -> Result<()>;
    /// Whether the client stream is still connected.
    fn has_stream(&self, stream_id: &str) -> bool;
}

/// The scheduler's lifecycle as the host drives it.
pub trait HostScheduler: Send + Sync {
    /// Synchronous and non-blocking: record the host and start the driver.
    fn attach(self: Arc<Self>, host: Arc<RecorderHost>) -> Result<()>;
    fn close(&self) -> BoxFuture<'_, ()>;
}

#[derive(Clone, Debug)]
pub struct HostLimits {
    pub sweep_interval: Duration,
    pub max_pending_calls: usize,
    pub max_pending_background: usize,
    pub max_pending_control: usize,
    pub max_pending_detach: usize,
}

impl Default for HostLimits {
    fn default() -> Self {
        Self {
            sweep_interval: SWEEP_INTERVAL,
            max_pending_calls: MAX_PENDING_CALLS,
            max_pending_background: MAX_PENDING_BACKGROUND,
            max_pending_control: MAX_PENDING_CONTROL,
            max_pending_detach: MAX_PENDING_DETACH,
        }
    }
}

type Job = Box<dyn FnOnce() + Send>;

#[derive(Clone, Copy)]
enum Lane {
    Call,
    Background,
    Control,
}

#[derive(Default)]
struct State {
    started: bool,
    closed: bool,
    scheduler_attached: bool,
    scheduler_closing: bool,
    sender: Option<mpsc::Sender<Job>>,
    worker: Option<std::thread::JoinHandle<()>>,
    sweeper: Option<JoinHandle<()>>,
    shutdown: Option<watch::Receiver<bool>>,
    pending: [usize; 3],
    detach_pending: BTreeSet<String>,
    detach_job_queued: bool,
    detach_scan: bool,
    owner_stream: Option<String>,
}

struct Inner {
    service: Arc<dyn HostService>,
    limits: HostLimits,
    state: Mutex<State>,
    startup_failed: AtomicBool,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn failed(&self) -> bool {
        self.startup_failed.load(Ordering::SeqCst)
    }

    fn check_startup(&self) -> Result<(), RecorderUnavailable> {
        if self.failed() {
            return Err(RecorderUnavailable {
                code: "recorder_startup_failed",
                message: "recorder startup failed; the recorder is unavailable",
                retry_after: None,
            });
        }
        Ok(())
    }

    /// Deliver coalesced detach notifications, then any that arrived meanwhile.
    fn drain_detach(&self) {
        loop {
            let (scan, batch) = {
                let mut state = self.lock();
                if self.failed() {
                    if !state.detach_pending.is_empty() {
                        tracing::warn!(
                            "recorder startup failed; {} detach event(s) discarded",
                            state.detach_pending.len()
                        );
                    }
                    state.detach_pending.clear();
                    state.detach_job_queued = false;
                    state.detach_scan = false;
                    return;
                }
                let scan = std::mem::take(&mut state.detach_scan);
                if state.detach_pending.is_empty() && !scan {
                    state.detach_job_queued = false;
                    return;
                }
                (scan, std::mem::take(&mut state.detach_pending))
            };
            if scan {
                self.detach_disconnected_owner();
            }
            for stream_id in batch {
                if let Err(error) = self.service.on_stream_detached(&stream_id) {
                    tracing::warn!("recorder detach listener failed ({})", error.code);
                }
            }
        }
    }

    /// The overflow fallback: only one recording is active, so detaching the tracked owner when its stream is
    /// gone keeps its grace period even if unrelated detaches filled the reserve. A stale id is a no-op.
    fn detach_disconnected_owner(&self) {
        let Some(stream_id) = self.lock().owner_stream.clone() else {
            tracing::warn!("recorder detach overflow has no tracked active-owner stream to reconcile");
            return;
        };
        if self.service.has_stream(&stream_id) {
            return;
        }
        if let Err(error) = self.service.on_stream_detached(&stream_id) {
            tracing::warn!("recorder owner detach scan failed ({})", error.code);
        }
    }
}

/// One recorder worker thread, the sweeper and the scheduler lifecycle.
pub struct RecorderHost {
    inner: Arc<Inner>,
    scheduler: Mutex<Option<Arc<dyn HostScheduler>>>,
}

impl RecorderHost {
    pub fn new(
        service: Arc<dyn HostService>,
        scheduler: Option<Arc<dyn HostScheduler>>,
        limits: HostLimits,
    ) -> Result<Arc<Self>> {
        if limits.sweep_interval.is_zero() {
            return Err(RecorderError::invalid("bad_limit", "sweep_interval must be positive"));
        }
        if limits.max_pending_calls == 0
            || limits.max_pending_background == 0
            || limits.max_pending_control == 0
            || limits.max_pending_detach == 0
        {
            return Err(RecorderError::invalid("bad_limit", "admission limits must be positive"));
        }
        let inner = Inner { service, limits, state: Mutex::default(), startup_failed: AtomicBool::new(false) };
        Ok(Arc::new(Self { inner: Arc::new(inner), scheduler: Mutex::new(scheduler) }))
    }

    pub fn closed(&self) -> bool {
        self.inner.lock().closed
    }

    fn scheduler(&self) -> Option<Arc<dyn HostScheduler>> {
        self.scheduler.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Create the worker and sweeper and queue reconciliation without waiting for it. Must run in a runtime.
    pub fn start(self: &Arc<Self>) -> Result<()> {
        {
            let mut state = self.inner.lock();
            if state.closed {
                return Err(RecorderError::base("recorder_unavailable", "the recorder host is closed"));
            }
            if state.started {
                return Ok(());
            }
            let (sender, receiver) = mpsc::channel::<Job>();
            let worker = std::thread::Builder::new().name("recorder".into()).spawn(move || {
                for job in receiver {
                    // A panicking job drops its reply; the worker must survive it.
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                        tracing::warn!("recorder job panicked");
                    }
                }
            })?;
            state.sender = Some(sender);
            state.worker = Some(worker);
            state.started = true;
        }
        if let Some(scheduler) = self.scheduler() {
            if let Err(error) = scheduler.attach(self.clone()) {
                self.inner.lock().started = false;
                return Err(error);
            }
            self.inner.lock().scheduler_attached = true;
        }
        // FIFO: requests that arrive before startup finishes queue behind it and see reconciled state.
        let inner = self.inner.clone();
        let startup: Job = Box::new(move || {
            let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inner.service.startup()));
            if !matches!(failed, Ok(Ok(()))) {
                inner.startup_failed.store(true, Ordering::SeqCst);
                tracing::warn!("recorder startup failed");
            }
        });
        let weak = Arc::downgrade(self);
        let interval = self.inner.limits.sweep_interval;
        let sweeper = tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                let Some(host) = weak.upgrade() else { return };
                if host.closed() {
                    return;
                }
                // Awaited here, so a slow disk cannot queue overlapping sweeps.
                let service = host.inner.service.clone();
                if let Ok(Err(error)) = host.submit(Lane::Control, move || service.sweep()).await {
                    tracing::warn!("recorder sweep failed ({})", error.code);
                }
            }
        });
        let mut state = self.inner.lock();
        state.sweeper = Some(sweeper);
        match &state.sender {
            Some(sender) if sender.send(startup).is_ok() => Ok(()),
            _ => Err(RecorderError::base("recorder_unavailable", "the recorder executor is shut down")),
        }
    }

    /// Drain the worker and stop the sweeper; dropping one caller's future does not cancel the drain.
    pub async fn close(self: &Arc<Self>) {
        let mut done = {
            let mut state = self.inner.lock();
            match &state.shutdown {
                Some(done) => done.clone(),
                None => {
                    state.closed = true;
                    state.started = false;
                    let (tx, rx) = watch::channel(false);
                    state.shutdown = Some(rx.clone());
                    let host = self.clone();
                    tokio::spawn(async move {
                        host.shutdown().await;
                        let _ = tx.send(true);
                    });
                    rx
                }
            }
        };
        // An error means the shutdown task ended; there is nothing left to wait for.
        let _ = done.wait_for(|done| *done).await;
    }

    async fn shutdown(self: &Arc<Self>) {
        let scheduler = self.scheduler.lock().unwrap_or_else(PoisonError::into_inner).take();
        let attached = self.inner.lock().scheduler_attached;
        if let Some(scheduler) = scheduler.filter(|_| attached) {
            self.inner.lock().scheduler_closing = true;
            SCHEDULER_CLOSING.scope((), scheduler.close()).await;
            self.inner.lock().scheduler_closing = false;
        }
        let (sweeper, sender, worker) = {
            let mut state = self.inner.lock();
            state.scheduler_attached = false;
            (state.sweeper.take(), state.sender.take(), state.worker.take())
        };
        if let Some(sweeper) = sweeper {
            sweeper.abort();
            let _ = sweeper.await;
        }
        drop(sender);
        if let Some(worker) = worker
            && !matches!(tokio::task::spawn_blocking(move || worker.join()).await, Ok(Ok(())))
        {
            tracing::warn!("recorder worker did not stop cleanly");
        }
        let mut state = self.inner.lock();
        state.detach_pending.clear();
        state.detach_job_queued = false;
        state.detach_scan = false;
    }

    /// Run one service operation on the recorder worker (bounded admission).
    pub async fn call<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, RecorderUnavailable> {
        self.submit(Lane::Call, job).await
    }

    /// `call` for `create`/`rebind`: a successful one remembers the stream it bound, for detach overflow.
    pub async fn call_binding<T: Send + 'static, E: Send + 'static>(
        &self,
        stream_id: String,
        job: impl FnOnce() -> Result<T, E> + Send + 'static,
    ) -> Result<Result<T, E>, RecorderUnavailable> {
        let inner = self.inner.clone();
        self.submit(Lane::Call, move || {
            let result = job();
            if result.is_ok() {
                inner.lock().owner_stream = Some(stream_id);
            }
            result
        })
        .await
    }

    /// Run one scheduler or transcription job on the recorder worker (separately bounded lane).
    pub async fn call_background<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, RecorderUnavailable> {
        self.submit(Lane::Background, job).await
    }

    /// The job is queued before this returns its future, so dropping the future cannot lose it.
    fn submit<T: Send + 'static>(
        &self,
        lane: Lane,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> impl Future<Output = Result<T, RecorderUnavailable>> + Send + 'static {
        let queued = self.queue(lane, job);
        async move {
            match queued?.await {
                Ok(result) => result,
                Err(_) => Err(RecorderUnavailable::new("the recorder job did not finish")),
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn queue<T: Send + 'static>(
        &self,
        lane: Lane,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> Result<oneshot::Receiver<Result<T, RecorderUnavailable>>, RecorderUnavailable> {
        let limits = &self.inner.limits;
        let mut state = self.inner.lock();
        let closing = matches!(lane, Lane::Background)
            && state.closed
            && state.scheduler_closing
            && SCHEDULER_CLOSING.try_with(|()| ()).is_ok();
        if state.closed && !closing {
            return Err(RecorderUnavailable::new("the recorder host is closed"));
        }
        if state.sender.is_none() || (!state.started && !closing) {
            return Err(RecorderUnavailable::new("the recorder host is not started"));
        }
        if !closing && !matches!(lane, Lane::Control) {
            self.inner.check_startup()?;
        }
        let index = lane as usize;
        match lane {
            Lane::Call if state.pending[index] >= limits.max_pending_calls => {
                return Err(RecorderUnavailable::busy("recorder_backpressure", "the recorder is busy; retry shortly"));
            }
            Lane::Background if state.pending[index] >= limits.max_pending_background => {
                return Err(RecorderUnavailable::busy(
                    "recorder_background_full",
                    "the recorder background lane is busy; retry shortly",
                ));
            }
            _ => {}
        }
        let (tx, rx) = oneshot::channel();
        let inner = self.inner.clone();
        let wrapped: Job = Box::new(move || {
            // Released on unwind too, so a panic cannot leak an admission slot.
            let release = Release(&inner, index);
            let result = inner.check_startup().map(|()| job());
            drop(release);
            let _ = tx.send(result);
        });
        state.pending[index] += 1;
        if state.sender.as_ref().is_none_or(|sender| sender.send(wrapped).is_err()) {
            state.pending[index] -= 1;
            return Err(RecorderUnavailable::new("the recorder host is closed"));
        }
        Ok(rx)
    }

    /// Queue a bounded fire-and-forget job; never blocks.
    pub fn submit_nowait(&self, job: impl FnOnce() -> Result<()> + Send + 'static) -> bool {
        if self.inner.failed() {
            tracing::warn!("recorder startup failed; background job not queued");
            return false;
        }
        let mut state = self.inner.lock();
        if state.closed || !state.started {
            return false;
        }
        let index = Lane::Control as usize;
        if state.pending[index] >= self.inner.limits.max_pending_control {
            tracing::warn!("recorder control queue is full; background job not queued");
            return false;
        }
        let inner = self.inner.clone();
        let wrapped: Job = Box::new(move || {
            let _release = Release(&inner, index);
            // Only the code is logged: arguments and messages may carry ids.
            if !inner.failed()
                && let Err(error) = job()
            {
                tracing::warn!("recorder background job failed ({})", error.code);
            }
        });
        state.pending[index] += 1;
        let sent = state.sender.as_ref().is_some_and(|sender| sender.send(wrapped).is_ok());
        if !sent {
            state.pending[index] -= 1;
        }
        sent
    }

    /// Queue a detach notification, bypassing normal-call admission. Events coalesce by stream and drain
    /// through one job, so request callers cannot make them get lost.
    pub fn submit_detach(&self, stream_id: &str) -> bool {
        if self.inner.failed() {
            tracing::warn!("recorder startup failed; detach not queued");
            return false;
        }
        let mut state = self.inner.lock();
        if state.closed || !state.started {
            return false;
        }
        if state.detach_pending.contains(stream_id) {
            return true;
        }
        if state.detach_pending.len() >= self.inner.limits.max_pending_detach {
            state.detach_scan = true;
            tracing::warn!("recorder detach reserve is full; coalescing into the active-owner scan");
        } else {
            state.detach_pending.insert(stream_id.to_owned());
        }
        if state.detach_job_queued {
            return true;
        }
        let inner = self.inner.clone();
        let sent = state.sender.as_ref().is_some_and(|s| s.send(Box::new(move || inner.drain_detach())).is_ok());
        state.detach_job_queued = sent;
        sent
    }
}

/// A fire-and-forget job queued on the recorder worker's background lane.
pub type BackgroundJob = Box<dyn FnOnce() + Send + 'static>;

/// The scheduler's view of the host: run a job on the recorder worker and await its completion.
pub trait BackgroundHost: Send + Sync + 'static {
    fn submit_background(&self, job: BackgroundJob) -> BoxFuture<'static, Result<(), RecorderUnavailable>>;
}

impl BackgroundHost for RecorderHost {
    fn submit_background(&self, job: BackgroundJob) -> BoxFuture<'static, Result<(), RecorderUnavailable>> {
        let queued = self.submit(Lane::Background, job);
        Box::pin(queued)
    }
}

struct Release<'a>(&'a Inner, usize);

impl Drop for Release<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.pending[self.1] = state.pending[self.1].saturating_sub(1);
    }
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
