//! Durable, bounded transcription scheduler for the standalone recorder.
//!
//! The scheduler is owned by the runtime loop. `RecorderService` calls its hooks from the recorder worker
//! thread; those hooks only merge a tiny signal under a lock and wake the driver. Every disk or service
//! touch happens on the recorder worker through the host's background lane, so a recording directory has
//! one writer at a time and `delete` cannot race a transcript append. The transcriber is loop-bound, so
//! only the driver calls it.
//!
//! Durable transcript state lives in `recordings/<id>/transcript/` (`TranscriptLog`): a `seg` record is
//! both a closed range and a finalization job, a `rev` record is an accepted final/error/skipped revision,
//! and `end`/`resume` describe segmentation. Provisional text never reaches disk, and every
//! `recorder.segment` notification is live-only; the log is the source of truth. Pending finalization is a
//! disk cursor plus a bounded retry heap, not an in-memory list of audio.
//!
//! The service's hooks are notifications, not durable delivery (a hook can fail or be missed). The
//! scheduler therefore reconciles authoritative recording states periodically and on startup. A valid stop
//! retry re-signals `capture_ended`; repeated signals and repeated hook delivery are idempotent.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use nx_types::{BoxError, TranscribeError, WindowKind, WindowLoader, WindowResult, WindowTranscriber};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::host::{BackgroundHost, RecorderUnavailable};
use crate::segmenter::{MIN_INFERENCE_SECONDS, PcmSegmenter, PreviewWindow, Segment, SegmenterConfig, samples_for};
use crate::store::RecorderStore;
use crate::transcript::{MAX_ATTEMPTS, Transcript, TranscriptCheckpoint, TranscriptConfig, TranscriptSegment};
use crate::transcript_log::{Checkpoint, Counts, Hint, LogRecord, Page, Segmentation, TranscriptLog};
use crate::{ErrorKind, RecorderError};

// -- public limits (plan 54 C3c §2) ---------------------------------------------------------------------------

pub const MAX_OUTSTANDING_FINALS: usize = 2;
pub const MAX_RETRY_HEAP: usize = 16;
pub const MAX_PUMPED: usize = 2;
pub const ACTIVE_KEEP: usize = 8;
pub const PROGRESS_INTERVAL: f64 = 0.5;
pub const PROBE_INTERVAL: f64 = 30.0;
pub const BACKOFF: [f64; 3] = [2.0, 8.0, 30.0];
pub const LAG_CATCHUP_SECONDS: f64 = 5.0;
pub const LAG_LIVE_SECONDS: f64 = 2.0;
pub const LAG_DEGRADED_SECONDS: f64 = 20.0;
pub const FEED_SAMPLES: u64 = 32_000;
pub const CHECKPOINT_INTERVAL: f64 = 10.0;
pub const RECONCILE_INTERVAL: f64 = 5.0;
pub const RETRY_SOON: f64 = 0.25;
pub const MAX_JOBS: usize = 32;
pub const MAX_QUEUED: usize = 128;
pub const MAX_SIGNALS: usize = 256;
pub const MAX_CANCELLED: usize = 256;
pub const MAX_COMPLETE_HINTS: usize = 1024;
pub const ENUM_PAGE_LIMIT: usize = 50;
pub const MAX_ENUM_PAGES_PER_CYCLE: usize = 4;
pub const MAX_TEXT_CHARS: usize = 8_192;
pub const MAX_RETRY_TARGETS: usize = 100;

/// `RECORDER_BACKLOG_FULL` from `nx_voice`; kept literal so the crates stay acyclic.
const RECORDER_BACKLOG_FULL: &str = "recorder_backlog_full";
const VOICE_TIMEOUT: &str = "voice_timeout";

fn samples(seconds: f64) -> u64 {
    samples_for(seconds).unwrap_or(1)
}

fn unavailable_reason(code: &str) -> Option<&'static str> {
    Some(match code {
        "voice_model_not_cached" => "model_not_cached",
        "voice_dependency_missing" => "dependency_missing",
        "voice_model_unsupported" => "model_unsupported",
        "voice_model_invalid" => "model_invalid",
        _ => return None,
    })
}

fn is_backpressure(code: &str) -> bool {
    code == RECORDER_BACKLOG_FULL || code == "recorder_background_full" || code == "recorder_backpressure"
}

fn is_retryable_voice(code: &str) -> bool {
    matches!(code, "voice_failed" | "voice_load_failed" | "voice_model_invalid" | "voice_bad_audio" | VOICE_TIMEOUT)
}

fn is_drop_code(code: &str) -> bool {
    matches!(
        code,
        "voice_superseded"
            | "stale_revision"
            | "boundary_regression"
            | "final_immutable"
            | "segment_paged_out"
            | "segment_not_active"
    )
}

fn is_terminal_state(state: &str) -> bool {
    state == "complete" || state == "failed"
}

fn voice_reason(code: &str) -> &'static str {
    match code {
        VOICE_TIMEOUT => "timeout",
        "voice_bad_audio" => "audio_invalid",
        "voice_load_failed" => "model_load_failed",
        "voice_model_invalid" => "model_invalid",
        _ => "engine_failed",
    }
}

/// A scheduler request was refused with a stable code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchedulerError {
    pub code: &'static str,
    pub message: &'static str,
}

impl SchedulerError {
    fn new(code: &'static str, message: &'static str) -> Self {
        Self { code, message }
    }
    pub fn retry_while_active() -> Self {
        Self::new("retry_while_active", "stop the recording before retrying its transcript")
    }
}

impl std::fmt::Display for SchedulerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for SchedulerError {}

/// Tunable bounds. Defaults are the named module constants from plan 54.
#[derive(Clone, Debug, PartialEq)]
pub struct SchedulerLimits {
    pub max_outstanding_finals: usize,
    pub max_retry_heap: usize,
    pub max_pumped: usize,
    pub active_keep: usize,
    pub progress_interval: f64,
    pub probe_interval: f64,
    pub backoff: Vec<f64>,
    pub checkpoint_interval: f64,
    pub reconcile_interval: f64,
    pub retry_soon: f64,
    pub max_jobs: usize,
    pub max_queued: usize,
    pub max_signals: usize,
    pub max_cancelled: usize,
}

impl Default for SchedulerLimits {
    fn default() -> Self {
        Self {
            max_outstanding_finals: MAX_OUTSTANDING_FINALS,
            max_retry_heap: MAX_RETRY_HEAP,
            max_pumped: MAX_PUMPED,
            active_keep: ACTIVE_KEEP,
            progress_interval: PROGRESS_INTERVAL,
            probe_interval: PROBE_INTERVAL,
            backoff: BACKOFF.to_vec(),
            checkpoint_interval: CHECKPOINT_INTERVAL,
            reconcile_interval: RECONCILE_INTERVAL,
            retry_soon: RETRY_SOON,
            max_jobs: MAX_JOBS,
            max_queued: MAX_QUEUED,
            max_signals: MAX_SIGNALS,
            max_cancelled: MAX_CANCELLED,
        }
    }
}

/// A live `recorder.segment` notification.
#[derive(Clone, Debug, PartialEq)]
pub struct PublishedSegment {
    pub segment_id: u64,
    pub revision: u64,
    pub start: u64,
    pub end: u64,
    pub status: String,
    pub text: String,
    pub generation: u64,
}

/// What the scheduler needs from `RecorderService`. Methods are synchronous and run on the recorder
/// worker.
pub trait SchedulerService: Send + Sync + 'static {
    fn get(&self, recording_id: &str) -> crate::Result<Value>;
    fn list(&self, limit: usize) -> crate::Result<Vec<Value>>;
    fn enumerate_recordings(&self, after: Option<&str>, limit: usize) -> crate::Result<Value>;
    fn publish_segment(&self, recording_id: &str, segment: &PublishedSegment) -> crate::Result<()>;
    fn set_transcription_progress(&self, recording_id: &str, state: &str, progress: &Value) -> crate::Result<()>;
}

/// Clock for all scheduling deadlines; tests inject a clock and never sleep.
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Explicit retry scope: `"failed"`, `"all"` or an explicit list of segment ids (even an empty one).
#[derive(Clone, Debug, PartialEq)]
pub enum RetryScope {
    Failed,
    All,
    Explicit(Vec<u64>),
}

impl RetryScope {
    fn document(&self) -> Value {
        match self {
            Self::Failed => Value::String("failed".into()),
            Self::All => Value::String("all".into()),
            Self::Explicit(ids) => Value::Array(ids.iter().map(|i| Value::from(*i)).collect()),
        }
    }
}

#[derive(Clone, Default)]
struct Signal {
    generation: u64,
    generation_known: bool,
    durable_offset: u64,
    ended: bool,
    end_offset: u64,
    end_state: Option<String>,
    recovered: bool,
    merged: u64,
    cancelled: bool,
    token: Option<u64>,
}

#[derive(Clone)]
struct FinalWork {
    segment_id: u64,
    revision: u64,
    attempt: u32,
    start: u64,
    end: u64,
    window_start: u64,
    window_end: u64,
    #[allow(dead_code)]
    close_reason: String,
    offset: u64,
    retranscription_token: Option<String>,
    isolated: Option<Arc<Transcript>>,
    previous_status: Option<String>,
    due: f64,
}

#[derive(Clone)]
struct PreviewWork {
    segment_id: u64,
    revision: u64,
    start: u64,
    end: u64,
    window_start: u64,
    window_end: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkKind {
    Preview,
    Final,
}

#[derive(Clone)]
enum Work {
    Preview(PreviewWork),
    Final(FinalWork),
}

impl Work {
    fn start(&self) -> u64 {
        match self {
            Work::Preview(w) => w.start,
            Work::Final(w) => w.start,
        }
    }
    fn end(&self) -> u64 {
        match self {
            Work::Preview(w) => w.end,
            Work::Final(w) => w.end,
        }
    }
    fn window_start(&self) -> u64 {
        match self {
            Work::Preview(w) => w.window_start,
            Work::Final(w) => w.window_start,
        }
    }
    fn window_end(&self) -> u64 {
        match self {
            Work::Preview(w) => w.window_end,
            Work::Final(w) => w.window_end,
        }
    }
}

struct QueuedResult {
    rid: String,
    token: u64,
    kind: WorkKind,
    work: Work,
    value: Result<WindowResult, TranscribeError>,
}

/// Insertion-ordered map (`OrderedDict` semantics for the bounded scheduler tables).
struct Ordered<V> {
    order: VecDeque<String>,
    values: HashMap<String, V>,
}

impl<V> Default for Ordered<V> {
    fn default() -> Self {
        Self { order: VecDeque::new(), values: HashMap::new() }
    }
}

impl<V> Ordered<V> {
    fn get(&self, key: &str) -> Option<&V> {
        self.values.get(key)
    }
    fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.values.get_mut(key)
    }
    fn contains(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }
    fn insert(&mut self, key: String, value: V) {
        if !self.values.contains_key(&key) {
            self.order.push_back(key.clone());
        }
        self.values.insert(key, value);
    }
    fn shift_remove(&mut self, key: &str) -> Option<V> {
        self.order.retain(|k| k != key);
        self.values.remove(key)
    }
    fn move_to_end(&mut self, key: &str) {
        if self.values.contains_key(key) {
            self.order.retain(|k| k != key);
            self.order.push_back(key.to_owned());
        }
    }
    fn pop_oldest(&mut self) {
        if let Some(key) = self.order.pop_front() {
            self.values.remove(&key);
        }
    }
    fn keys(&self) -> Vec<String> {
        self.order.iter().filter(|k| self.values.contains_key(*k)).cloned().collect()
    }
    fn len(&self) -> usize {
        self.values.len()
    }
}

#[derive(Default)]
struct SignalState {
    signals: HashMap<String, Signal>,
    tokens: HashMap<u64, String>,
    cancelled: Ordered<()>,
    queue: VecDeque<String>,
    complete_hints: Ordered<()>,
}

fn std_lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct RecordingJob {
    rid: String,
    token: u64,
    generation: u64,
    transcript: Option<Arc<Transcript>>,
    segmenter: Option<PcmSegmenter>,
    log: Option<Arc<TranscriptLog>>,
    ready: bool,
    pumping: bool,
    active_capture: bool,
    ended: bool,
    end_target: u64,
    end_state: String,
    finish_target: Option<u64>,
    finished_durable: Option<u64>,
    segment_finished: bool,
    fed: u64,
    durable: u64,
    resume_sample: u64,
    cursor_offset: u64,
    cursor_exhausted: bool,
    cursor_next_start: Option<u64>,
    counts: Counts,
    transcript_revision: u64,
    log_offset: u64,
    checkpoint_log_offset: u64,
    prefix_counts: Counts,
    prefix_transcript_revision: u64,
    state: String,
    reason: Option<String>,
    first_success: bool,
    probe_code: Option<String>,
    last_probe_at: f64,
    download_state: Option<String>,
    last_progress_at: f64,
    progress_task: Option<(JoinHandle<()>, Arc<AtomicBool>)>,
    last_checkpoint_at: f64,
    checkpoint_dirty: bool,
    checkpoint_task: Option<(JoinHandle<()>, Arc<AtomicBool>)>,
    log_failures: u32,
    audio_fault: bool,
    corrupt: bool,
    outstanding: Vec<(u64, JoinHandle<()>)>,
    final_work: Vec<FinalWork>,
    preview_task: Option<JoinHandle<()>>,
    preview_work: Option<PreviewWork>,
    last_preview_end: i64,
    preview_through: u64,
    final_wait_until: f64,
    retry_heap: Vec<FinalWork>,
    deferred_segments: VecDeque<Value>,
    deferred_uncertain: bool,
    retry_pass: bool,
    retry_targets: VecDeque<FinalWork>,
    terminal: bool,
    handled_merged: u64,
}

const DEFERRED_MAX: usize = 32;

impl RecordingJob {
    fn new(rid: String, token: u64, signal: &Signal) -> Self {
        let mut job = Self {
            rid,
            token,
            generation: signal.generation,
            transcript: None,
            segmenter: None,
            log: None,
            ready: false,
            pumping: true,
            active_capture: true,
            ended: false,
            end_target: 0,
            end_state: "interrupted".into(),
            finish_target: None,
            finished_durable: None,
            segment_finished: false,
            fed: 0,
            durable: signal.durable_offset,
            resume_sample: 0,
            cursor_offset: 0,
            cursor_exhausted: true,
            cursor_next_start: None,
            counts: Counts::default(),
            transcript_revision: 0,
            log_offset: 0,
            checkpoint_log_offset: 0,
            prefix_counts: Counts::default(),
            prefix_transcript_revision: 0,
            state: "preparing".into(),
            reason: None,
            first_success: false,
            probe_code: None,
            last_probe_at: 0.0,
            download_state: None,
            last_progress_at: -1000.0,
            progress_task: None,
            last_checkpoint_at: -1000.0,
            checkpoint_dirty: false,
            checkpoint_task: None,
            log_failures: 0,
            audio_fault: false,
            corrupt: false,
            outstanding: Vec::new(),
            final_work: Vec::new(),
            preview_task: None,
            preview_work: None,
            last_preview_end: -1,
            preview_through: 0,
            final_wait_until: 0.0,
            retry_heap: Vec::new(),
            deferred_segments: VecDeque::new(),
            deferred_uncertain: false,
            retry_pass: false,
            retry_targets: VecDeque::new(),
            terminal: false,
            handled_merged: 0,
        };
        if signal.ended {
            job.ended = true;
            job.end_target = signal.end_offset;
            job.end_state = signal.end_state.clone().unwrap_or_else(|| "interrupted".into());
            job.active_capture = false;
        }
        job
    }

    fn counts_add(&mut self, status: &str, delta: i64) {
        let field = match status {
            "final" => &mut self.counts.r#final,
            "error" => &mut self.counts.error,
            "skipped" => &mut self.counts.skipped,
            _ => &mut self.counts.pending,
        };
        let next = (*field as i64 + delta).max(0);
        *field = next as u64;
    }
    fn preview_in_flight(&self) -> bool {
        self.preview_task.is_some()
    }
    fn progress_running(&self) -> bool {
        self.progress_task.as_ref().is_some_and(|(_, done)| !done.load(Ordering::SeqCst))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Guard {
    Unguarded,
    Guarded,
}

struct SnapshotJob {
    id: String,
    generation: u64,
    state: String,
    reason: Option<String>,
    capture_active: bool,
    ended: bool,
    segment_finished: bool,
    durable_offset: u64,
    fed_offset: u64,
    processed_through: u64,
    lag_samples: u64,
    preview_through: u64,
    pending_finals: u64,
    outstanding_finals: usize,
    retry_heap: usize,
    preview_in_flight: bool,
    transcript_revision: u64,
    counts: Counts,
    active_segments: usize,
    paged_through: i64,
    transcript_corrupt: bool,
    log_failures: u32,
    retry_pass: bool,
}

impl SnapshotJob {
    fn document(&self) -> Value {
        json!({
            "id": self.id,
            "generation": self.generation,
            "state": self.state,
            "reason": self.reason,
            "capture_active": self.capture_active,
            "ended": self.ended,
            "segment_finished": self.segment_finished,
            "durable_offset": self.durable_offset,
            "fed_offset": self.fed_offset,
            "processed_through": self.processed_through,
            "lag_samples": self.lag_samples,
            "preview_through": self.preview_through,
            "pending_finals": self.pending_finals,
            "outstanding_finals": self.outstanding_finals,
            "retry_heap": self.retry_heap,
            "preview_in_flight": self.preview_in_flight,
            "transcript_revision": self.transcript_revision,
            "counts": {
                "final": self.counts.r#final,
                "error": self.counts.error,
                "skipped": self.counts.skipped,
                "pending": self.counts.pending,
            },
            "active_segments": self.active_segments,
            "paged_through": self.paged_through,
            "transcript_corrupt": self.transcript_corrupt,
            "log_failures": self.log_failures,
            "retry_pass": self.retry_pass,
        })
    }
}

enum CallError {
    StaleJob,
    Unavailable(#[allow(dead_code)] RecorderUnavailable),
    Recorder(RecorderError),
}

impl From<RecorderError> for CallError {
    fn from(error: RecorderError) -> Self {
        Self::Recorder(error)
    }
}

impl CallError {
    fn is_not_found(&self) -> bool {
        matches!(self, Self::Recorder(e) if e.kind == ErrorKind::NotFound)
    }
    fn is_corrupt(&self) -> bool {
        matches!(self, Self::Recorder(e) if e.kind == ErrorKind::Corrupt)
    }
    fn is_invalid(&self) -> bool {
        matches!(self, Self::Recorder(e) if e.kind == ErrorKind::Invalid)
    }
    fn log_code(&self) -> &'static str {
        match self {
            Self::StaleJob => "stale_job",
            Self::Unavailable(_) => "recorder_unavailable",
            Self::Recorder(_) => "recorder_error",
        }
    }
}

struct Driver {
    jobs: Ordered<RecordingJob>,
    last_reconcile_at: f64,
    last_now: f64,
    enum_after: Option<String>,
}

struct Shared {
    voice: Arc<dyn WindowTranscriber>,
    config: SegmenterConfig,
    clock: Clock,
    limits: SchedulerLimits,
    service: Arc<dyn SchedulerService>,
    store: Arc<RecorderStore>,
    host: Mutex<Option<Arc<dyn BackgroundHost>>>,
    closed: AtomicBool,
    attached: AtomicBool,
    signals: Mutex<SignalState>,
    wake: Notify,
    results: Mutex<VecDeque<QueuedResult>>,
    next_token: AtomicU64,
    driver: Mutex<Driver>,
    wake_queued: AtomicBool,
}

impl Shared {
    fn now(&self) -> f64 {
        (self.clock)()
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn guarded_live(&self, token: u64) -> bool {
        if self.is_closed() {
            return false;
        }
        let state = std_lock(&self.signals);
        let Some(rid) = state.tokens.get(&token) else { return false };
        if state.cancelled.contains(rid) {
            return false;
        }
        let Some(signal) = state.signals.get(rid) else { return false };
        !signal.cancelled && signal.token == Some(token)
    }

    fn notify(&self) {
        if self.is_closed() {
            return;
        }
        if self.wake_queued.swap(true, Ordering::SeqCst) {
            return;
        }
        self.wake.notify_one();
    }

    /// Run `job` on the recorder worker. A guarded job re-checks the cancellation flag before touching
    /// files. The job is queued before the returned future is polled, so dropping the future cannot lose
    /// it.
    fn call<T, F>(
        self: &Arc<Self>,
        guard: Guard,
        token: Option<u64>,
        job: F,
    ) -> impl Future<Output = Result<T, CallError>> + Send + 'static
    where
        T: Send + 'static,
        F: FnOnce() -> crate::Result<T> + Send + 'static,
    {
        let host = std_lock(&self.host).clone();
        let shared = self.clone();
        async move {
            let Some(host) = host else {
                return Err(CallError::Unavailable(RecorderUnavailable {
                    code: "recorder_unavailable",
                    message: "the scheduler is not attached",
                    retry_after: None,
                }));
            };
            if guard == Guard::Guarded && token.is_none() {
                return Err(CallError::StaleJob);
            }
            let (tx, rx) = tokio::sync::oneshot::channel::<Result<crate::Result<T>, CallError>>();
            let job = Box::new(move || {
                let outcome = if guard == Guard::Guarded && !shared.guarded_live(token.unwrap_or_default()) {
                    Err(CallError::StaleJob)
                } else {
                    Ok(job())
                };
                let _ = tx.send(outcome);
            });
            let ran = host.submit_background(job).await;
            match ran {
                Err(error) => Err(CallError::Unavailable(error)),
                Ok(()) => match rx.await {
                    Ok(Ok(Ok(value))) => Ok(value),
                    Ok(Ok(Err(error))) => Err(CallError::Recorder(error)),
                    Ok(Err(error)) => Err(error),
                    Err(_) => Err(CallError::Unavailable(RecorderUnavailable {
                        code: "recorder_unavailable",
                        message: "the recorder job did not finish",
                        retry_after: None,
                    })),
                },
            }
        }
    }

    fn notify_wake_consumed(&self) {
        self.wake_queued.store(false, Ordering::SeqCst);
    }

    fn process_through(processed: &ProcessedInput) -> u64 {
        let mut candidates: Vec<u64> = processed.starts.clone();
        if let Some(start) = processed.cursor_next_start {
            candidates.push(start);
        }
        if let Some(start) = candidates.into_iter().min() {
            return start;
        }
        if let Some(active) = processed.active_start {
            return processed.fed.min(active);
        }
        processed.fed
    }
}

struct ProcessedInput {
    starts: Vec<u64>,
    cursor_next_start: Option<u64>,
    active_start: Option<u64>,
    fed: u64,
}

impl RecordingJob {
    fn processed_input(&self) -> ProcessedInput {
        let mut starts: Vec<u64> = self.final_work.iter().map(|w| w.start).collect();
        starts.extend(self.retry_heap.iter().map(|w| w.start));
        starts.extend(self.retry_targets.iter().map(|w| w.start));
        ProcessedInput {
            starts,
            cursor_next_start: self.cursor_next_start,
            active_start: self.segmenter.as_ref().and_then(|s| s.active_start()),
            fed: self.fed,
        }
    }
    fn processed_through(&self) -> u64 {
        Shared::process_through(&self.processed_input())
    }
    fn lag(&self) -> u64 {
        self.durable.saturating_sub(self.processed_through())
    }
    fn snapshot_job(&self) -> SnapshotJob {
        SnapshotJob {
            id: self.rid.clone(),
            generation: self.generation,
            state: self.state.clone(),
            reason: self.reason.clone(),
            capture_active: self.active_capture,
            ended: self.ended,
            segment_finished: self.segment_finished,
            durable_offset: self.durable,
            fed_offset: self.fed,
            processed_through: self.processed_through(),
            lag_samples: self.lag(),
            preview_through: self.preview_through,
            pending_finals: self.counts.pending,
            outstanding_finals: self.outstanding.len(),
            retry_heap: self.retry_heap.len(),
            preview_in_flight: self.preview_in_flight(),
            transcript_revision: self.transcript_revision,
            counts: self.counts,
            active_segments: self.transcript.as_ref().and_then(|t| t.active_segment_ids().ok()).map_or(0, |v| v.len()),
            paged_through: self.transcript.as_ref().and_then(|t| t.paged_through().ok()).unwrap_or(-1),
            transcript_corrupt: self.corrupt,
            log_failures: self.log_failures,
            retry_pass: self.retry_pass,
        }
    }
}

/// The loop-owned scheduler that turns durable recorder audio into a durable transcript.
pub struct RecorderScheduler {
    shared: Arc<Shared>,
    driver_handle: Mutex<Option<JoinHandle<()>>>,
}

impl RecorderScheduler {
    pub fn new(
        voice: Arc<dyn WindowTranscriber>,
        service: Arc<dyn SchedulerService>,
        store: Arc<RecorderStore>,
        config: Option<SegmenterConfig>,
        clock: Option<Clock>,
        limits: Option<SchedulerLimits>,
    ) -> Result<Arc<Self>, RecorderError> {
        let limits = limits.unwrap_or_default();
        if limits.max_pumped < 1 {
            return Err(RecorderError::invalid("bad_limits", "max_pumped must be at least 1"));
        }
        if limits.max_outstanding_finals < 1 {
            return Err(RecorderError::invalid("bad_limits", "max_outstanding_finals must be at least 1"));
        }
        if limits.backoff.is_empty() || limits.backoff.iter().any(|d| *d < 0.0) {
            return Err(RecorderError::invalid(
                "bad_limits",
                "backoff must be a non-empty sequence of non-negative delays",
            ));
        }
        let clock: Clock = clock.unwrap_or_else(|| {
            let start = std::time::Instant::now();
            Arc::new(move || start.elapsed().as_secs_f64())
        });
        let shared = Arc::new(Shared {
            voice,
            config: config.unwrap_or_default(),
            clock,
            limits,
            service,
            store,
            host: Mutex::default(),
            closed: AtomicBool::new(false),
            attached: AtomicBool::new(false),
            signals: Mutex::default(),
            wake: Notify::new(),
            results: Mutex::default(),
            next_token: AtomicU64::new(1),
            driver: Mutex::new(Driver {
                jobs: Ordered::default(),
                last_reconcile_at: -1000.0,
                last_now: -1000.0,
                enum_after: None,
            }),
            wake_queued: AtomicBool::new(false),
        });
        Ok(Arc::new(Self { shared, driver_handle: Mutex::default() }))
    }

    // -- lifecycle ---------------------------------------------------------------------------------------------

    /// Record the host and start the driver. Synchronous and non-blocking.
    pub fn attach(self: &Arc<Self>, host: Arc<dyn BackgroundHost>) -> Result<(), RecorderError> {
        if self.shared.is_closed() {
            return Err(RecorderError::base("scheduler_closed", "the scheduler is closed"));
        }
        if self.shared.attached.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        *std_lock(&self.shared.host) = Some(host);
        let shared = self.shared.clone();
        let handle = tokio::spawn(async move { drive(shared).await });
        *std_lock(&self.driver_handle) = Some(handle);
        Ok(())
    }

    /// Cancel and join all pre-existing work, then checkpoint in the host's close context.
    pub async fn close(&self) {
        if self.shared.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut state = std_lock(&self.shared.signals);
            for signal in state.signals.values_mut() {
                signal.cancelled = true;
                signal.token = None;
            }
        }
        self.shared.wake.notify_one();
        let handle = std_lock(&self.driver_handle).take();
        if let Some(handle) = handle {
            handle.abort();
            let _ = handle.await;
        }
        let mut tasks = Vec::new();
        {
            let mut driver = std_lock(&self.shared.driver);
            for rid in driver.jobs.keys() {
                if let Some(job) = driver.jobs.get_mut(&rid) {
                    for (_, task) in job.outstanding.drain(..) {
                        tasks.push(task);
                    }
                    job.final_work.clear();
                    if let Some(task) = job.preview_task.take() {
                        tasks.push(task);
                    }
                    if let Some((task, _)) = job.progress_task.take() {
                        tasks.push(task);
                    }
                    if let Some((task, _)) = job.checkpoint_task.take() {
                        tasks.push(task);
                    }
                }
            }
        }
        for task in &tasks {
            task.abort();
        }
        for task in tasks {
            let _ = task.await;
        }
        self.shared.final_checkpoints().await;
        {
            let mut state = std_lock(&self.shared.signals);
            state.signals.clear();
            state.tokens.clear();
            state.queue.clear();
        }
        std_lock(&self.shared.driver).jobs = Ordered::default();
    }

    // -- hooks (called from the recorder worker) ---------------------------------------------------------------

    /// A durable chunk advanced the recording. Idempotent: merge the maximum offset.
    pub fn audio_committed(&self, recording_id: &str, generation: u64, durable_offset: u64) {
        self.merge(recording_id, Some(generation), Some(durable_offset), false, None, None);
    }

    /// Capture ended (stopped or interrupted). A stop retry may re-signal this idempotently.
    pub fn capture_ended(&self, recording_id: &str, generation: u64, end_offset: u64, state: &str) {
        self.merge(recording_id, Some(generation), None, true, Some(end_offset), Some(state));
    }

    /// Queue recordings reported by startup reconciliation. The queue is bounded; a recording beyond
    /// the bound is rediscovered by the periodic bounded enumeration.
    pub fn recovered(&self, recording_ids: impl IntoIterator<Item = String>) {
        {
            let mut state = std_lock(&self.shared.signals);
            if self.shared.is_closed() {
                return;
            }
            for recording_id in recording_ids {
                if state.cancelled.contains(&recording_id) {
                    continue;
                }
                let in_jobs = std_lock(&self.shared.driver).jobs.contains(&recording_id);
                if in_jobs || state.queue.contains(&recording_id) {
                    continue;
                }
                if state.queue.len() >= self.shared.limits.max_queued {
                    break;
                }
                state.queue.push_back(recording_id);
            }
        }
        self.shared.notify();
    }

    /// Mark a deleted recording stale before `store.delete` runs on the same worker thread.
    pub fn cancel(&self, recording_id: &str) {
        {
            let mut state = std_lock(&self.shared.signals);
            let limit = self.shared.limits.max_cancelled;
            state.cancelled.insert(recording_id.to_owned(), ());
            state.cancelled.move_to_end(recording_id);
            while state.cancelled.len() > limit {
                state.cancelled.pop_oldest();
            }
            if let Some(signal) = state.signals.get_mut(recording_id) {
                signal.cancelled = true;
            }
            state.tokens.retain(|_, owner| owner != recording_id);
            state.queue.retain(|rid| rid != recording_id);
            state.complete_hints.shift_remove(recording_id);
        }
        let mut driver = std_lock(&self.shared.driver);
        if let Some(job) = driver.jobs.shift_remove(recording_id) {
            for (_, task) in job.outstanding {
                task.abort();
            }
            if let Some(task) = job.preview_task {
                task.abort();
            }
            if let Some((task, _)) = job.progress_task {
                task.abort();
            }
            if let Some((task, _)) = job.checkpoint_task {
                task.abort();
            }
        }
        drop(driver);
        self.shared.notify();
    }

    /// Wake the driver (used after an injected-clock advance or by an embedding surface).
    pub fn wake(&self) {
        self.shared.notify();
    }

    // -- observation -------------------------------------------------------------------------------------------

    /// Bounded scheduler state for tests/diagnostics. Never includes transcript text.
    pub fn snapshot(&self, recording_id: &str) -> Option<Value> {
        let driver = std_lock(&self.shared.driver);
        driver.jobs.get(recording_id).map(|job| job.snapshot_job().document())
    }

    /// The live bounded transcript view (diagnostics/tests only; the log remains authoritative).
    pub fn transcript(&self, recording_id: &str) -> Option<Arc<Transcript>> {
        let driver = std_lock(&self.shared.driver);
        driver.jobs.get(recording_id).and_then(|job| job.transcript.clone())
    }

    // -- explicit retry after capture (plan 54 §2.9, bounded V1) ------------------------------------------------

    /// Retry failed/all/explicit segments after capture. Bounded to `MAX_RETRY_TARGETS` and refused while
    /// capture is active or a pass runs. Paged segments are retried through an isolated single-segment
    /// transcript so the main bounded view does not grow.
    pub async fn retry(self: &Arc<Self>, recording_id: &str, scope: RetryScope) -> Result<Value, SchedulerError> {
        let found = {
            let driver = std_lock(&self.shared.driver);
            driver.jobs.get(recording_id).map(|job| {
                (
                    job.active_capture,
                    job.ended,
                    job.retry_pass,
                    job.ready,
                    job.transcript.is_some(),
                    job.log.is_some(),
                    job.corrupt,
                    job.token,
                )
            })
        };
        let Some((active, ended, retry_pass, ready, has_transcript, has_log, corrupt, token)) = found else {
            let service = self.shared.service.clone();
            let rid = recording_id.to_owned();
            let state = self.shared.call(Guard::Unguarded, None, move || service.get(&rid)).await;
            if let Ok(state) = state
                && (state.get("active").and_then(Value::as_bool) == Some(true)
                    || state.get("capture_state").and_then(Value::as_str) == Some("recording"))
            {
                return Err(SchedulerError::retry_while_active());
            }
            return Err(SchedulerError::new("not_found", "the recording has no scheduler state"));
        };
        if active || !ended {
            return Err(SchedulerError::retry_while_active());
        }
        if retry_pass {
            return Err(SchedulerError::new("retry_in_progress", "a transcript retry is already running"));
        }
        if !ready || !has_transcript || !has_log {
            return Err(SchedulerError::new("not_ready", "the transcript is not ready"));
        }
        if corrupt {
            return Err(SchedulerError::new("transcript_corrupt", "a corrupt transcript needs a new log generation"));
        }
        let targets = self.shared.retry_targets(recording_id, token, &scope).await;
        if targets.is_empty() {
            return Ok(json!({"accepted": 0, "scope": scope.document()}));
        }
        let accepted = targets.len();
        {
            let mut driver = std_lock(&self.shared.driver);
            let Some(job) = driver.jobs.get_mut(recording_id) else {
                return Err(SchedulerError::new("not_found", "the recording has no scheduler state"));
            };
            job.retry_pass = true;
            job.retry_targets.extend(targets);
            job.state = "catching_up".into();
            job.reason = None;
            job.terminal = false;
            job.pumping = true;
        }
        std_lock(&self.shared.signals).complete_hints.shift_remove(recording_id);
        self.shared.publish_progress(recording_id, true).await;
        self.shared.notify();
        Ok(json!({"accepted": accepted, "scope": scope.document()}))
    }

    fn merge(
        &self,
        recording_id: &str,
        generation: Option<u64>,
        durable_offset: Option<u64>,
        ended: bool,
        end_offset: Option<u64>,
        state: Option<&str>,
    ) {
        let known = std_lock(&self.shared.driver).jobs.contains(recording_id);
        {
            let mut signals = std_lock(&self.shared.signals);
            if self.shared.is_closed() || signals.cancelled.contains(recording_id) {
                return;
            }
            let SignalState { signals, complete_hints, queue, .. } = &mut *signals;
            let signal = signals.entry(recording_id.to_owned()).or_default();
            let mut stale_generation = false;
            let mut durable_moved = false;
            if let Some(generation) = generation {
                if !signal.generation_known {
                    signal.generation = generation;
                    signal.generation_known = true;
                } else if generation != signal.generation {
                    // A notification from a previous recording incarnation must not move any offset.
                    stale_generation = true;
                }
                signal.merged += 1;
            }
            if !stale_generation {
                if let Some(durable_offset) = durable_offset
                    && signal.generation_known
                {
                    signal.durable_offset = signal.durable_offset.max(durable_offset);
                    durable_moved = true;
                }
                if ended {
                    signal.ended = true;
                    if let Some(end_offset) = end_offset {
                        signal.end_offset = signal.end_offset.max(end_offset);
                    }
                    if let Some(state) = state {
                        signal.end_state = Some(state.to_owned());
                    }
                }
            }
            if durable_moved {
                complete_hints.shift_remove(recording_id);
            }
            if !stale_generation
                && !signal.cancelled
                && signal.token.is_none()
                && !known
                && !queue.contains(&recording_id.to_owned())
            {
                let rid = recording_id.to_owned();
                queue.push_back(rid);
                let max = self.shared.limits.max_queued;
                while queue.len() > max {
                    if let Some(dropped) = queue.pop_front() {
                        signals.remove(&dropped);
                    }
                }
            }
        }
        self.shared.notify();
    }
}

async fn drive(shared: Arc<Shared>) {
    while !shared.is_closed() {
        let outcome = std::panic::AssertUnwindSafe(shared.tick()).catch_unwind().await;
        if outcome.is_err() {
            tracing::warn!("recorder scheduler tick failed");
            tokio::time::sleep(Duration::from_secs_f64(RETRY_SOON)).await;
        }
        if shared.is_closed() {
            break;
        }
        shared.wait_for_work().await;
    }
}

impl Shared {
    fn job_token(&self, rid: &str) -> Option<u64> {
        std_lock(&self.driver).jobs.get(rid).map(|job| job.token)
    }

    fn lock_job<R>(&self, rid: &str, f: impl FnOnce(&mut RecordingJob) -> R) -> Option<R> {
        let mut driver = std_lock(&self.driver);
        driver.jobs.get_mut(rid).map(f)
    }

    fn view_job<R>(&self, rid: &str, f: impl FnOnce(&RecordingJob) -> R) -> Option<R> {
        let driver = std_lock(&self.driver);
        driver.jobs.get(rid).map(f)
    }

    fn signal_ended(&self, rid: &str) -> bool {
        let state = std_lock(&self.signals);
        state.signals.get(rid).is_some_and(|signal| signal.ended && !signal.cancelled)
    }

    fn current_merged(&self, rid: &str) -> Option<u64> {
        let state = std_lock(&self.signals);
        state.signals.get(rid).map(|signal| signal.merged)
    }

    // -- driver ------------------------------------------------------------------------------------------------

    async fn tick(self: &Arc<Self>) {
        let now = self.now();
        std_lock(&self.driver).last_now = now;
        self.admit_queue().await;
        self.maybe_reconcile(now).await;
        self.revive_terminal_jobs();
        let pumped: Vec<String> = {
            let driver = std_lock(&self.driver);
            driver
                .jobs
                .keys()
                .into_iter()
                .filter(|rid| driver.jobs.get(rid).is_some_and(|job| job.pumping && !job.terminal))
                .take(self.limits.max_pumped)
                .collect()
        };
        for rid in pumped {
            if self.is_closed() {
                return;
            }
            self.step(&rid, now).await;
        }
        self.trim_jobs();
        self.prune_signals();
    }

    fn prune_signals(&self) {
        let max = self.limits.max_signals;
        let mut state = std_lock(&self.signals);
        if state.signals.len() <= max {
            return;
        }
        let job_ids: Vec<String> = {
            let driver = std_lock(&self.driver);
            driver.jobs.keys()
        };
        for rid in state.signals.keys().cloned().collect::<Vec<_>>() {
            if state.signals.len() <= max {
                break;
            }
            if job_ids.contains(&rid) || state.queue.contains(&rid) {
                continue;
            }
            state.signals.remove(&rid);
            // Drop token ownership too: any queued guarded operation now fails closed instead of being
            // allowed to write after its recording was cancelled or evicted.
            state.tokens.retain(|_, owner| owner != &rid);
        }
    }

    async fn wait_for_work(self: &Arc<Self>) {
        if self.has_immediate_work() {
            self.notify_wake_consumed();
            tokio::task::yield_now().await;
            return;
        }
        let timeout = self.next_timeout();
        let _ = tokio::time::timeout(Duration::from_secs_f64(timeout), self.wake.notified()).await;
        self.notify_wake_consumed();
    }

    #[allow(clippy::type_complexity)]
    fn has_immediate_work(self: &Arc<Self>) -> bool {
        let pending_results: BTreeSet<String> = std_lock(&self.results).iter().map(|r| r.rid.clone()).collect();
        let (queue_len, pumped, job_states) = {
            let driver = std_lock(&self.driver);
            let pumped = driver.jobs.values.values().filter(|job| job.pumping && !job.terminal).count();
            let states: Vec<(
                String,
                bool,
                u64,
                bool,
                bool,
                bool,
                bool,
                usize,
                usize,
                bool,
                bool,
                bool,
                bool,
                Option<String>,
                f64,
            )> = driver
                .jobs
                .values
                .values()
                .map(|job| {
                    (
                        job.rid.clone(),
                        job.terminal,
                        job.handled_merged,
                        job.ready,
                        job.corrupt,
                        pending_results.contains(&job.rid),
                        job.segmenter.as_ref().is_some_and(|s| !s.finished()) && job.fed < job.durable,
                        job.retry_heap.len(),
                        job.outstanding.len(),
                        job.ended && !job.segment_finished,
                        job.ended && job.segment_finished && job.finished_durable.is_some_and(|f| job.durable > f),
                        !job.deferred_segments.is_empty(),
                        job.deferred_uncertain,
                        job.probe_code.clone(),
                        job.final_wait_until,
                    )
                })
                .collect();
            let queue_len = std_lock(&self.signals).queue.len();
            (queue_len, pumped, states)
        };
        if queue_len > 0 && pumped < self.limits.max_pumped {
            return true;
        }
        let now = self.now();
        let driver = std_lock(&self.driver);
        for (
            rid,
            terminal,
            handled_merged,
            ready,
            corrupt,
            results,
            feedable,
            heap_len,
            outstanding_len,
            unfinished_end,
            extended,
            deferred,
            deferred_uncertain,
            probe_code,
            final_wait_until,
        ) in job_states
        {
            if terminal {
                let merged = self.current_merged(&rid).unwrap_or(handled_merged);
                if merged > handled_merged {
                    return true;
                }
                continue;
            }
            let Some(job) = driver.jobs.get(&rid) else { continue };
            if !ready {
                if !corrupt && job.log_failures < 3 {
                    return true;
                }
                continue;
            }
            if results || feedable || unfinished_end || extended || deferred || deferred_uncertain {
                return true;
            }
            if !job.cursor_exhausted
                && !corrupt
                && !job.audio_fault
                && job.state != "unavailable"
                && probe_code.is_none()
                && outstanding_len < self.limits.max_outstanding_finals
                && heap_len + outstanding_len < self.limits.max_retry_heap
                && now >= final_wait_until
            {
                return true;
            }
        }
        false
    }

    #[allow(clippy::type_complexity)]
    fn next_timeout(self: &Arc<Self>) -> f64 {
        let now = self.now();
        let (last_reconcile, states) = {
            let driver = std_lock(&self.driver);
            let states: Vec<(f64, bool, Option<String>, Vec<f64>, f64, bool, f64)> = driver
                .jobs
                .values
                .values()
                .filter(|job| !job.terminal)
                .map(|job| {
                    (
                        job.last_probe_at,
                        job.state != "unavailable" && job.probe_code.is_none(),
                        job.probe_code.clone(),
                        job.retry_heap.iter().map(|w| w.due).collect(),
                        job.final_wait_until,
                        job.checkpoint_dirty,
                        job.last_checkpoint_at,
                    )
                })
                .collect();
            (driver.last_reconcile_at, states)
        };
        let mut delays = vec![(self.limits.reconcile_interval - (now - last_reconcile)).max(0.0)];
        for (last_probe_at, retry_allowed, probe_code, dues, final_wait_until, dirty, last_checkpoint_at) in states {
            delays.push((self.limits.probe_interval - (now - last_probe_at)).max(0.0));
            if !dues.is_empty() && retry_allowed && probe_code.is_none() {
                let min_due = dues.into_iter().fold(f64::INFINITY, f64::min);
                delays.push((min_due - now).max(0.0));
            }
            if final_wait_until > now {
                delays.push(final_wait_until - now);
            }
            if dirty {
                delays.push((self.limits.checkpoint_interval - (now - last_checkpoint_at)).max(0.0));
            }
        }
        let delay = delays.into_iter().fold(f64::INFINITY, f64::min);
        delay.max(0.01)
    }

    async fn admit_queue(self: &Arc<Self>) {
        while !self.is_closed() {
            let has_queued = !std_lock(&self.signals).queue.is_empty();
            if !has_queued {
                return;
            }
            let pumping = {
                let driver = std_lock(&self.driver);
                driver.jobs.values.values().filter(|job| job.pumping && !job.terminal).count()
            };
            if pumping >= self.limits.max_pumped {
                return;
            }
            let rid = match std_lock(&self.signals).queue.pop_front() {
                Some(rid) => rid,
                None => return,
            };
            if std_lock(&self.signals).cancelled.contains(&rid) || self.job_token(&rid).is_some() {
                continue;
            }
            let need_load = {
                let mut signals = std_lock(&self.signals);
                let signal = signals
                    .signals
                    .entry(rid.clone())
                    .or_insert_with(|| Signal { recovered: true, ..Signal::default() });
                if signal.cancelled {
                    continue;
                }
                !signal.generation_known
            };
            if need_load && !self.load_recording_signal(&rid).await {
                continue;
            }
            let signal = match std_lock(&self.signals).signals.get(&rid).cloned() {
                Some(signal) => signal,
                None => continue,
            };
            let token = self.next_token.fetch_add(1, Ordering::SeqCst);
            {
                let mut signals = std_lock(&self.signals);
                let Some(current) = signals.signals.get_mut(&rid) else { continue };
                if current.cancelled {
                    continue;
                }
                current.token = Some(token);
                signals.tokens.insert(token, rid.clone());
            }
            let job = RecordingJob::new(rid.clone(), token, &signal);
            std_lock(&self.driver).jobs.insert(rid, job);
            self.trim_jobs();
        }
    }

    async fn load_recording_signal(self: &Arc<Self>, rid: &str) -> bool {
        let service = self.service.clone();
        let id = rid.to_owned();
        let state = match self.call(Guard::Unguarded, None, move || service.get(&id)).await {
            Ok(state) => state,
            Err(error) if error.is_not_found() || matches!(error, CallError::StaleJob | CallError::Unavailable(_)) => {
                return false;
            }
            Err(_) => return false,
        };
        let mut signals = std_lock(&self.signals);
        let Some(signal) = signals.signals.get_mut(rid) else { return false };
        if signal.cancelled {
            return false;
        }
        merge_state_locked(signal, &state);
        signal.generation_known
    }

    fn revive_terminal_jobs(&self) {
        let candidates: Vec<(String, u64, u64)> = {
            let driver = std_lock(&self.driver);
            driver
                .jobs
                .values
                .values()
                .filter(|job| job.terminal)
                .map(|job| (job.rid.clone(), job.token, job.handled_merged))
                .collect()
        };
        for (rid, token, handled) in candidates {
            let merged = {
                let signals = std_lock(&self.signals);
                match signals.signals.get(&rid) {
                    Some(signal) if !signal.cancelled && signal.token == Some(token) => signal.merged,
                    _ => continue,
                }
            };
            if merged <= handled {
                continue;
            }
            self.lock_job(&rid, |job| {
                job.handled_merged = merged;
                job.terminal = false;
                job.pumping = true;
                job.state = "catching_up".into();
                job.reason = None;
            });
            std_lock(&self.signals).complete_hints.shift_remove(&rid);
        }
    }

    // -- per-job step ------------------------------------------------------------------------------------------

    async fn step(self: &Arc<Self>, rid: &str, now: f64) {
        if std_lock(&self.signals).cancelled.contains(rid) {
            return;
        }
        let Some(token) = self.job_token(rid) else { return };
        self.sync_signal(rid, token).await;
        let (ready, corrupt) = match self.view_job(rid, |job| (job.ready, job.corrupt)) {
            Some(v) => v,
            None => return,
        };
        if !ready && !self.prepare_job(rid).await {
            return;
        }
        if self.view_job(rid, |_| ()).is_none() {
            return;
        }
        self.process_results(rid, now).await;
        if self.maybe_resume(rid).await {
            // Reopened; the rest of the step handles the extended audio.
        }
        self.probe(rid, now).await;
        let corrupt = self.view_job(rid, |job| job.corrupt).unwrap_or(corrupt);
        if !corrupt {
            self.feed(rid).await;
            self.finish(rid).await;
            self.preview(rid).await;
            self.finals(rid, now).await;
        }
        self.drop_stale_preview(rid);
        self.update_state(rid);
        self.maybe_page(rid);
        self.publish_progress(rid, false).await;
        self.maybe_checkpoint(rid, now).await;
        let finished = self.view_job(rid, |job| job.terminal && job.pumping).unwrap_or(false);
        if finished {
            let merged = self.current_merged(rid);
            self.lock_job(rid, |job| {
                job.pumping = false;
                if let Some(merged) = merged {
                    job.handled_merged = merged;
                }
            });
            let mut signals = std_lock(&self.signals);
            signals.complete_hints.insert(rid.to_owned(), ());
            signals.complete_hints.move_to_end(rid);
            while signals.complete_hints.len() > MAX_COMPLETE_HINTS {
                signals.complete_hints.pop_oldest();
            }
        }
    }

    async fn sync_signal(self: &Arc<Self>, rid: &str, token: u64) {
        let snapshot = {
            let signals = std_lock(&self.signals);
            match signals.signals.get(rid) {
                Some(signal) if !signal.cancelled && signal.token == Some(token) => Some((
                    signal.generation,
                    signal.generation_known,
                    signal.durable_offset,
                    signal.ended,
                    signal.end_offset,
                    signal.end_state.clone(),
                )),
                _ => None,
            }
        };
        let Some((generation, generation_known, durable, ended, end_offset, end_state)) = snapshot else {
            self.cancel_job(rid, token);
            return;
        };
        let current_generation = self.view_job(rid, |job| job.generation).unwrap_or(0);
        if generation_known && generation != current_generation {
            // A stale generation belongs to a previous recording incarnation; never mutate this job with it.
            return;
        }
        let reopen = self
            .lock_job(rid, |job| {
                let mut reopen = false;
                job.durable = job.durable.max(durable);
                if ended {
                    job.ended = true;
                    job.end_target = job.end_target.max(end_offset);
                    if let Some(state) = end_state
                        && !state.is_empty()
                    {
                        job.end_state = state;
                    }
                    job.active_capture = false;
                } else {
                    if job.ended && job.finished_durable.is_some_and(|f| job.durable > f) {
                        // Recovery uploads extended durable audio after an interrupted finish.
                        reopen = true;
                    } else if !ended && job.end_state == "recording" {
                        job.active_capture = true;
                    }
                }
                reopen
            })
            .unwrap_or(false);
        if reopen {
            self.reopen(rid).await;
        }
    }

    async fn maybe_resume(self: &Arc<Self>, rid: &str) -> bool {
        let resume = self
            .view_job(rid, |job| {
                job.ended && job.segment_finished && job.finished_durable.is_some_and(|f| job.durable > f)
            })
            .unwrap_or(false);
        if !resume {
            return false;
        }
        self.reopen(rid).await;
        true
    }

    async fn reopen(self: &Arc<Self>, rid: &str) {
        let Some(Some((token, log, generation, from_sample))) = self.view_job(rid, |job| {
            job.log.as_ref().map(|log| {
                let from = job.finished_durable.unwrap_or(job.fed);
                (job.token, log.clone(), job.generation, from)
            })
        }) else {
            return;
        };
        if self.view_job(rid, |job| job.transcript.is_some()) != Some(true) {
            return;
        }
        let record = json!({"k": "resume", "generation": generation, "from_sample": from_sample});
        let result = self.call(Guard::Guarded, Some(token), move || log.append(record)).await;
        match result {
            Ok(_) => {}
            Err(error) if error.is_not_found() || matches!(error, CallError::StaleJob) => {
                self.cancel_job(rid, token);
                return;
            }
            Err(error) => {
                // A raw OSError keeps the recording ended and retries later.
                let failed = self
                    .lock_job(rid, |job| {
                        job.log_failures += 1;
                        if job.log_failures >= 3 {
                            job.state = "failed".into();
                            job.reason = Some("storage".into());
                            job.terminal = true;
                        }
                        job.log_failures >= 3
                    })
                    .unwrap_or(false);
                if !matches!(error, CallError::Recorder(_)) && !failed {
                    tracing::warn!("recorder transcript resume append failed for {rid} ({})", error.log_code());
                }
                return;
            }
        }
        let config = self.config.clone();
        self.lock_job(rid, |job| {
            job.log_failures = 0;
            let next_id = job.segmenter.as_ref().map_or(0, |s| s.next_segment_id());
            job.segmenter = PcmSegmenter::new(Some(config), job.generation, next_id).ok();
            job.fed = from_sample;
            job.resume_sample = from_sample;
            // A sealed/interrupted recording stays ended: the recovery audio only extends the finished range.
            job.ended = false;
            job.segment_finished = false;
            job.finished_durable = None;
            job.active_capture = false;
            job.cursor_exhausted = false;
            job.checkpoint_dirty = true;
            if is_terminal_state(&job.state) {
                job.state = "catching_up".into();
                job.reason = None;
            }
        });
        let ended = self.signal_ended(rid);
        self.lock_job(rid, |job| job.ended = ended);
    }

    async fn probe(self: &Arc<Self>, rid: &str, now: f64) {
        let download_state = self.voice.download_state();
        let reset_probe = self
            .lock_job(rid, |job| {
                if job.download_state != download_state {
                    job.download_state = download_state.clone();
                    job.last_probe_at = -1000.0;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        let _ = reset_probe;
        if self.voice.downloading() {
            self.lock_job(rid, |job| {
                job.state = "preparing".into();
                job.reason = Some("downloading".into());
                job.probe_code = None;
            });
            return;
        }
        let last = self.view_job(rid, |job| job.last_probe_at).unwrap_or(0.0);
        if now - last < self.limits.probe_interval {
            return;
        }
        self.lock_job(rid, |job| job.last_probe_at = now);
        let code = self.voice.readiness().await;
        if code.as_deref() == Some("voice_unavailable") {
            self.lock_job(rid, |job| {
                job.state = "failed".into();
                job.reason = Some("unavailable".into());
                job.terminal = true;
                job.active_capture = false;
            });
            return;
        }
        self.apply_probe_code(rid, code);
    }

    fn apply_probe_code(self: &Arc<Self>, rid: &str, code: Option<String>) {
        self.lock_job(rid, |job| match &code {
            None => {
                job.probe_code = None;
                job.reason = None;
                if job.state == "unavailable" || job.state == "preparing" {
                    job.state = "preparing".into();
                }
                if job.first_success && job.state == "preparing" {
                    job.state = "catching_up".into();
                }
            }
            Some(code) => {
                job.probe_code = Some(code.clone());
                job.state = "unavailable".into();
                job.reason = Some(unavailable_reason(code).unwrap_or("unavailable").to_owned());
            }
        });
    }

    // -- preparation -------------------------------------------------------------------------------------------

    /// Replay the durable log and build the segmenter/transcript on the recorder worker.
    async fn prepare_job(self: &Arc<Self>, rid: &str) -> bool {
        let Some((token, generation)) = self.view_job(rid, |job| (job.token, job.generation)) else {
            return false;
        };
        let store = self.store.clone();
        let id = rid.to_owned();
        let log = Arc::new(TranscriptLog::with_provider(move || store.transcript_dir(&id), None));
        self.lock_job(rid, |job| job.log = Some(log.clone()));
        let replayed = self
            .call(Guard::Guarded, Some(token), {
                let log = log.clone();
                move || log.replay(Hint::Stored)
            })
            .await;
        let (mut transcript, cursors) = match replayed {
            Ok(pair) => pair,
            Err(CallError::StaleJob) => {
                self.cancel_job(rid, token);
                return false;
            }
            Err(error) if error.is_not_found() => {
                self.cancel_job(rid, token);
                return false;
            }
            Err(error) if error.is_corrupt() => {
                self.lock_job(rid, |job| {
                    job.state = "failed".into();
                    job.reason = Some("transcript_corrupt".into());
                    job.corrupt = true;
                    job.terminal = true;
                });
                return false;
            }
            Err(CallError::Recorder(_)) => {
                self.lock_job(rid, |job| {
                    job.log_failures += 1;
                    if job.log_failures >= 3 {
                        job.state = "failed".into();
                        job.reason = Some("storage".into());
                        job.terminal = true;
                    }
                });
                return false;
            }
            Err(error) => {
                tracing::warn!("recorder transcript replay failed for {rid} ({})", error.log_code());
                self.lock_job(rid, |job| job.log_failures += 1);
                return false;
            }
        };
        let mut generation_now = cursors.generation;
        if cursors.end_offset == 0 && cursors.final_cursor.is_none() {
            // An empty log has no generation yet; adopt the recording generation before appending.
            generation_now = generation;
            transcript.generation = generation_now;
        } else if generation_now != generation {
            self.lock_job(rid, |job| {
                job.state = "failed".into();
                job.reason = Some("transcript_generation".into());
                job.corrupt = true;
                job.terminal = true;
            });
            return false;
        }
        let transcript = Arc::new(transcript);
        let last_seg_end = {
            let log = log.clone();
            self.last_seg_end(token, log).await.ok().unwrap_or(0)
        };
        let config = self.config.clone();
        let ended_signal = self.signal_ended(rid);
        self.lock_job(rid, |job| {
            job.generation = generation_now;
            job.transcript = Some(transcript);
            job.counts = cursors.counts;
            job.transcript_revision = cursors.transcript_revision;
            job.log_offset = cursors.log_offset;
            job.checkpoint_log_offset = cursors.log_offset;
            job.prefix_counts = cursors.prefix_counts;
            job.prefix_transcript_revision = cursors.prefix_transcript_revision;
            // `segmentation.resume_sample` only tracks explicit end/resume records. An unfinished capture
            // that crashed mid-segmentation must resume at the last durable segment's end.
            job.resume_sample = cursors.segmentation.resume_sample.max(last_seg_end);
            job.segmenter = PcmSegmenter::new(Some(config), generation_now, cursors.segmentation.next_segment_id).ok();
            job.fed = job.resume_sample;
            if let Some(ended_at) = cursors.segmentation.ended_at {
                job.ended = true;
                job.segment_finished = true;
                job.finished_durable = Some(ended_at);
                job.end_target = job.end_target.max(ended_at);
                job.active_capture = !ended_signal;
            }
            match cursors.final_cursor {
                Some(cursor) => {
                    job.cursor_offset = cursor.log_offset;
                    job.cursor_exhausted = false;
                }
                None => {
                    job.cursor_offset = cursors.end_offset;
                    job.cursor_exhausted = true;
                }
            }
            if let Some(state) = &cursors.state
                && matches!(
                    state.as_str(),
                    "preparing" | "live" | "catching_up" | "failed" | "complete" | "unavailable"
                )
            {
                job.state = state.clone();
            }
            job.reason = cursors.reason.clone();
            job.ready = true;
        });
        // A failed replay cancellation may have removed the job; only continue when it is still there.
        self.view_job(rid, |_| ()).is_some()
    }

    async fn last_seg_end(self: &Arc<Self>, token: u64, log: Arc<TranscriptLog>) -> Result<u64, CallError> {
        self.call(Guard::Guarded, Some(token), move || Self::last_seg_end_sync(&log)).await
    }

    fn last_seg_end_sync(log: &TranscriptLog) -> crate::Result<u64> {
        let mut last = 0;
        for record in log.iter_seg(0)? {
            let record = record?;
            let end = record.document.get("end").and_then(Value::as_u64).unwrap_or(0);
            last = last.max(end);
        }
        Ok(last)
    }

    // -- results -----------------------------------------------------------------------------------------------

    async fn process_results(self: &Arc<Self>, rid: &str, now: f64) {
        loop {
            if self.is_closed() {
                return;
            }
            let token = match self.job_token(rid) {
                Some(token) => token,
                None => return,
            };
            let next = {
                let mut results = std_lock(&self.results);
                let position = results.iter().position(|r| r.rid == rid);
                position.and_then(|index| results.remove(index))
            };
            let Some(result) = next else { return };
            if result.token != token {
                continue;
            }
            match result.kind {
                WorkKind::Preview => self.preview_result(rid, result).await,
                WorkKind::Final => {
                    if let Err(error) = self.final_result(rid, result, now).await {
                        tracing::warn!("recorder final result failed ({})", error.code);
                    }
                }
            }
        }
    }

    async fn preview_result(self: &Arc<Self>, rid: &str, result: QueuedResult) {
        let Work::Preview(work) = result.work else { return };
        let matches = self
            .view_job(rid, |job| {
                job.preview_work.as_ref().is_some_and(|current| {
                    current.segment_id == work.segment_id
                        && current.revision == work.revision
                        && current.start == work.start
                        && current.end == work.end
                        && current.window_start == work.window_start
                        && current.window_end == work.window_end
                })
            })
            .unwrap_or(false);
        if !matches {
            return;
        }
        self.lock_job(rid, |job| {
            job.preview_task = None;
            job.preview_work = None;
        });
        match result.value {
            Err(error) => {
                if self.drop_error(&error) {
                    return;
                }
                if let TranscribeError::Voice { code, .. } = &error
                    && let Some(reason) = unavailable_reason(code)
                {
                    self.lock_job(rid, |job| {
                        job.probe_code = Some(code.clone());
                        job.state = "unavailable".into();
                        job.reason = Some(reason.to_owned());
                    });
                }
            }
            Ok(value) => {
                let (generation, transcript) = match self.view_job(rid, |job| (job.generation, job.transcript.clone()))
                {
                    Some(pair) => pair,
                    None => return,
                };
                if value.generation != generation {
                    return;
                }
                let Some(transcript) = transcript else { return };
                let text = bounded_text(&value.text);
                let mut segment = TranscriptSegment::new(
                    work.segment_id,
                    work.revision,
                    work.start,
                    work.end,
                    "provisional",
                    text.clone(),
                );
                segment.raw_text = text;
                segment.window_start = Some(work.window_start);
                segment.attempt = 1;
                segment.generation = generation;
                let applied = match transcript.apply(segment.clone()) {
                    Ok(applied) => applied,
                    Err(error) => {
                        if matches!(error.code.as_str(), "segment_paged_out" | "active_segments_full" | "text_too_long")
                        {
                            return;
                        }
                        tracing::warn!("recorder preview apply failed ({})", error.code);
                        return;
                    }
                };
                if applied.accepted && (applied.reason == "applied" || applied.reason == "duplicate") {
                    self.lock_job(rid, |job| {
                        job.first_success = true;
                        job.preview_through = job.preview_through.max(work.end);
                    });
                    if applied.reason == "applied" {
                        let _ = self.publish_segment_async(rid, segment).await;
                    }
                }
            }
        }
    }

    async fn final_result(self: &Arc<Self>, rid: &str, result: QueuedResult, _now: f64) -> Result<(), RecorderError> {
        let Work::Final(work) = result.work else { return Ok(()) };
        let token = match self.job_token(rid) {
            Some(token) => token,
            None => return Ok(()),
        };
        let removed = self
            .lock_job(rid, |job| {
                let Some(position) = job.outstanding.iter().position(|(id, _)| *id == work.segment_id) else {
                    return false;
                };
                job.outstanding.remove(position);
                job.final_work.retain(|w| w.segment_id != work.segment_id);
                true
            })
            .unwrap_or(false);
        if !removed {
            return Ok(());
        }
        if let Err(error) = result.value {
            self.final_error(rid, token, &work, &error, _now).await;
            return Ok(());
        }
        let Ok(value) = result.value else { return Ok(()) };
        let (generation, transcript) = match self.view_job(rid, |job| (job.generation, job.transcript.clone())) {
            Some(pair) => pair,
            None => return Ok(()),
        };
        if value.generation != generation {
            // A stale-generation result must not advance the cursor or consume an attempt.
            self.requeue(rid, &work, _now, self.limits.retry_soon);
            return Ok(());
        }
        let target = work.isolated.clone().or(transcript);
        let Some(target) = target else { return Ok(()) };
        let text = bounded_text(&value.text);
        let mut segment =
            TranscriptSegment::new(work.segment_id, work.revision, work.start, work.end, "final", text.clone());
        segment.raw_text = text;
        segment.window_start = Some(work.window_start);
        segment.attempt = work.attempt;
        segment.generation = generation;
        segment.retranscription_token = work.retranscription_token.clone();
        self.commit_segment(rid, token, &work, segment, target, false).await?;
        Ok(())
    }

    async fn final_error(self: &Arc<Self>, rid: &str, token: u64, work: &FinalWork, error: &TranscribeError, now: f64) {
        if self.drop_error(error) {
            return;
        }
        if let TranscribeError::Voice { code, .. } = error {
            if is_backpressure(code) || code == "voice_busy" {
                // No attempt was consumed and no audio was read. Requeue the same disk cursor.
                self.requeue(rid, work, now, self.limits.retry_soon);
                return;
            }
            if let Some(reason) = unavailable_reason(code) {
                self.lock_job(rid, |job| {
                    job.probe_code = Some(code.clone());
                    job.state = "unavailable".into();
                    job.reason = Some(reason.to_owned());
                    job.last_probe_at = -1000.0;
                });
                self.requeue(rid, work, now, self.limits.retry_soon);
                return;
            }
            if code == "voice_unavailable" {
                self.cancel_job(rid, token);
                return;
            }
            if is_drop_code(code) {
                return;
            }
            if is_retryable_voice(code) {
                self.record_error(rid, token, work, now, voice_reason(code), false).await;
                return;
            }
        }
        if let TranscribeError::Load(inner) = error {
            let Some(recorder) = inner.downcast_ref::<RecorderError>() else {
                tracing::warn!("recorder transcription job failed for {rid} ({})", transcribe_log_code(error));
                self.record_error(rid, token, work, now, "engine_failed", false).await;
                return;
            };
            match recorder.kind {
                ErrorKind::Corrupt | ErrorKind::Invalid => {
                    self.record_error(rid, token, work, now, "audio_unavailable", true).await;
                    return;
                }
                ErrorKind::Conflict => {
                    // A range became unavailable while a job was queued; retry without consuming an attempt.
                    self.requeue(rid, work, now, self.limits.retry_soon);
                    return;
                }
                ErrorKind::NotFound => {
                    self.cancel_job(rid, token);
                    return;
                }
                _ => {}
            }
        }
        tracing::warn!("recorder transcription job failed for {rid} ({})", transcribe_log_code(error));
        self.record_error(rid, token, work, now, "engine_failed", false).await;
    }

    async fn record_error(
        self: &Arc<Self>,
        rid: &str,
        token: u64,
        work: &FinalWork,
        now: f64,
        reason: &str,
        terminal: bool,
    ) {
        let _ = reason;
        let attempt = MAX_ATTEMPTS.min(work.attempt).max(1);
        let mut work = work.clone();
        work.attempt = attempt;
        let (generation, target) = match self
            .view_job(rid, |job| (job.generation, work.isolated.clone().or_else(|| job.transcript.clone())))
        {
            Some(pair) => pair,
            None => return,
        };
        let Some(target) = target else { return };
        let segment = TranscriptSegment {
            segment_id: work.segment_id,
            revision: work.revision,
            start: work.start,
            end: work.end,
            status: "error".into(),
            raw_text: String::new(),
            text: String::new(),
            attempt,
            generation,
            window_start: Some(work.window_start),
            uncertain_join: false,
            join: "none".into(),
            retranscription_token: work.retranscription_token.clone(),
        };
        let terminal = terminal || attempt >= MAX_ATTEMPTS;
        let _ = self.commit_segment(rid, token, &work, segment, target, terminal).await;
        if terminal {
            return;
        }
        let mut follow = work.clone();
        follow.attempt = attempt + 1;
        let index = (attempt as usize).saturating_sub(1).min(self.limits.backoff.len() - 1);
        follow.due = now + self.limits.backoff[index];
        let max = self.limits.max_retry_heap;
        self.lock_job(rid, |job| {
            if job.retry_heap.len() < max {
                job.retry_heap.push(follow);
            }
        });
    }

    async fn commit_segment(
        self: &Arc<Self>,
        rid: &str,
        token: u64,
        work: &FinalWork,
        segment: TranscriptSegment,
        target: Arc<Transcript>,
        _terminal: bool,
    ) -> Result<bool, RecorderError> {
        let applied = match target.apply(segment.clone()) {
            Ok(applied) => applied,
            Err(error) => {
                if error.kind == ErrorKind::Invalid
                    && matches!(
                        error.code.as_str(),
                        "segment_paged_out"
                            | "active_segments_full"
                            | "final_immutable"
                            | "stale_revision"
                            | "text_too_long"
                    )
                {
                    return Ok(false);
                }
                return Err(error);
            }
        };
        if !applied.accepted {
            return Ok(false);
        }
        let Some(log) = self.view_job(rid, |job| job.log.clone()).flatten() else {
            return Ok(false);
        };
        let mut record = serde_json::Map::new();
        record.insert("k".into(), Value::String("rev".into()));
        if let Value::Object(map) = segment.as_document() {
            for (key, value) in map.iter() {
                record.insert(key.clone(), value.clone());
            }
        }
        let result = self.call(Guard::Guarded, Some(token), move || log.append(Value::Object(record))).await;
        match result {
            Ok(_) => {}
            Err(error) if error.is_not_found() || matches!(error, CallError::StaleJob) => {
                self.cancel_job(rid, token);
                return Ok(false);
            }
            Err(error) if error.is_corrupt() => {
                self.lock_job(rid, |job| {
                    job.state = "failed".into();
                    job.reason = Some("transcript_corrupt".into());
                    job.corrupt = true;
                    job.terminal = true;
                });
                return Ok(false);
            }
            Err(error) => {
                let _ = error;
                self.lock_job(rid, |job| job.log_failures += 1);
                let terminal = self
                    .lock_job(rid, |job| {
                        if job.log_failures >= 3 {
                            job.state = "failed".into();
                            job.reason = Some("storage".into());
                            job.terminal = true;
                        }
                        job.terminal
                    })
                    .unwrap_or(false);
                if !terminal {
                    // A raw OSError or fsync failure takes the same fail-closed path.
                    let _ = self.rebuild_after_append_failure(rid, token).await;
                    let still_terminal = self.view_job(rid, |job| job.terminal).unwrap_or(true);
                    if !still_terminal {
                        let now = self.now();
                        self.requeue(rid, work, now, self.limits.retry_soon);
                    }
                }
                return Ok(false);
            }
        }
        let current = logical_status(&segment);
        self.lock_job(rid, |job| {
            job.log_failures = 0;
            job.checkpoint_dirty = true;
            job.transcript_revision += 1;
            let previous = work.previous_status.clone().unwrap_or_else(|| "pending".into());
            // Every segment record counted as pending when it became durable. A new revision replaces the
            // aggregate status, including a retryable error that remains logically pending.
            if previous != current {
                job.counts_add(&previous, -1);
                job.counts_add(&current, 1);
            }
            if segment.status == "final" {
                job.first_success = true;
            }
        });
        self.publish_segment(rid, token, segment).await;
        Ok(true)
    }

    async fn rebuild_after_append_failure(self: &Arc<Self>, rid: &str, token: u64) {
        let Some(log) = self.view_job(rid, |job| job.log.clone()).flatten() else {
            return;
        };
        let replayed = self.call(Guard::Guarded, Some(token), move || log.replay(Hint::Stored)).await;
        let (mut transcript, cursors) = match replayed {
            Ok(pair) => pair,
            Err(CallError::StaleJob) => {
                self.cancel_job(rid, token);
                return;
            }
            Err(error) if error.is_not_found() => {
                self.cancel_job(rid, token);
                return;
            }
            Err(error) if error.is_corrupt() => {
                self.lock_job(rid, |job| {
                    job.state = "failed".into();
                    job.reason = Some("transcript_corrupt".into());
                    job.corrupt = true;
                    job.terminal = true;
                });
                return;
            }
            Err(_) => {
                // A rebuild failure is a storage failure, never a lost result.
                self.lock_job(rid, |job| {
                    job.state = "failed".into();
                    job.reason = Some("storage".into());
                    job.terminal = true;
                });
                return;
            }
        };
        let generation = self.view_job(rid, |job| job.generation).unwrap_or(0);
        if cursors.end_offset == 0 && cursors.final_cursor.is_none() {
            transcript.generation = generation;
        }
        let transcript = Arc::new(transcript);
        self.lock_job(rid, |job| {
            job.transcript = Some(transcript);
            job.transcript_revision = cursors.transcript_revision;
            job.counts = cursors.counts;
        });
    }

    async fn publish_segment_async(self: &Arc<Self>, rid: &str, segment: TranscriptSegment) -> Option<()> {
        let token = self.job_token(rid)?;
        self.publish_segment(rid, token, segment).await;
        Some(())
    }

    async fn publish_segment(self: &Arc<Self>, rid: &str, token: u64, segment: TranscriptSegment) {
        let Some(generation) = self.view_job(rid, |job| job.generation) else {
            return;
        };
        let service = self.service.clone();
        let id = rid.to_owned();
        let published = PublishedSegment {
            segment_id: segment.segment_id,
            revision: segment.revision,
            start: segment.start,
            end: segment.end,
            status: segment.status.clone(),
            text: segment.text.clone(),
            generation,
        };
        // The durable log already owns the truth; live publish is best effort.
        let _ = self.call(Guard::Guarded, Some(token), move || service.publish_segment(&id, &published)).await;
    }

    // -- feed, finish, preview, finals -------------------------------------------------------------------------

    async fn feed(self: &Arc<Self>, rid: &str) {
        let Some((token, _fed, _durable, deferred, corrupt, finished)) = self.view_job(rid, |job| {
            (
                job.token,
                job.fed,
                job.durable,
                !job.deferred_segments.is_empty(),
                job.corrupt,
                job.segmenter.as_ref().is_some_and(|s| s.finished()),
            )
        }) else {
            return;
        };
        if self.view_job(rid, |job| job.segmenter.is_some()) != Some(true) {
            return;
        }
        if deferred && !corrupt && !finished {
            let flushed = self.append_closed(rid, token, Vec::new()).await.unwrap_or(false);
            if !flushed {
                return;
            }
        }
        let (fed, durable, finished) = match self
            .view_job(rid, |job| (job.fed, job.durable, job.segmenter.as_ref().is_some_and(|s| s.finished())))
        {
            Some(v) => v,
            None => return,
        };
        if fed >= durable || finished {
            return;
        }
        let next_segment_id =
            self.view_job(rid, |job| job.segmenter.as_ref().map(|s| s.next_segment_id())).flatten().unwrap_or(0);
        if !self.ensure_capacity(rid, next_segment_id) {
            return;
        }
        let end = (fed + FEED_SAMPLES).min(durable);
        let store = self.store.clone();
        let id = rid.to_owned();
        let result = self.call(Guard::Guarded, Some(token), move || store.read_pcm(&id, fed, end)).await;
        let data = match result {
            Ok(data) => data,
            Err(error) if error.is_not_found() || matches!(error, CallError::StaleJob) => {
                self.cancel_job(rid, token);
                return;
            }
            Err(error) if error.is_corrupt() || error.is_invalid() => {
                self.lock_job(rid, |job| {
                    job.state = "failed".into();
                    job.reason = Some("audio_unavailable".into());
                    job.audio_fault = true;
                });
                return;
            }
            Err(_) => return,
        };
        let closed =
            match self.lock_job(rid, |job| job.segmenter.as_mut().map(|segmenter| segmenter.feed(&data, Some(fed)))) {
                Some(Some(Ok(closed))) => closed,
                Some(_) => {
                    self.lock_job(rid, |job| {
                        job.state = "failed".into();
                        job.reason = Some("audio_unavailable".into());
                        job.audio_fault = true;
                    });
                    return;
                }
                None => return,
            };
        self.lock_job(rid, |job| job.fed = end);
        if !closed.is_empty() {
            let _ = self.append_closed(rid, token, closed).await;
        }
    }

    async fn finish(self: &Arc<Self>, rid: &str) {
        let Some((
            token,
            ended,
            segment_finished,
            has_segmenter,
            has_log,
            finish_target,
            fed,
            durable,
            end_target,
            end_state,
            segmenter_finished,
        )) = self.view_job(rid, |job| {
            (
                job.token,
                job.ended,
                job.segment_finished,
                job.segmenter.is_some(),
                job.log.is_some(),
                job.finish_target,
                job.fed,
                job.durable,
                job.end_target,
                job.end_state.clone(),
                job.segmenter.as_ref().is_some_and(|s| s.finished()),
            )
        })
        else {
            return;
        };
        if !ended || segment_finished || !has_segmenter || !has_log {
            return;
        }
        let (target, closed) = if let Some(target) = finish_target {
            (target, Vec::new())
        } else {
            let target = if end_target != 0 { end_target } else { durable }.min(durable);
            if fed < target {
                return;
            }
            if segmenter_finished {
                return;
            }
            let closed = match self
                .lock_job(rid, |job| job.segmenter.as_mut().map(|segmenter| segmenter.finish(Some(target))))
            {
                Some(Some(Ok(closed))) => closed,
                Some(_) => {
                    self.lock_job(rid, |job| {
                        job.state = "failed".into();
                        job.reason = Some("audio_unavailable".into());
                    });
                    return;
                }
                None => return,
            };
            self.lock_job(rid, |job| job.finish_target = Some(target));
            (target, closed)
        };
        // The finish is retried independently of new closes: flush any deferred segment records even when
        // `closed` is empty. The end record is written only after every closed range is durable.
        if !self.append_closed(rid, token, closed).await.unwrap_or(false) {
            return;
        }
        let blocked = self.view_job(rid, |job| !job.deferred_segments.is_empty() || job.corrupt).unwrap_or(true);
        if blocked {
            return;
        }
        let reason = if end_state == "interrupted" { "interrupted" } else { "stopped" };
        let generation = self.view_job(rid, |job| job.generation).unwrap_or(0);
        let log = self.view_job(rid, |job| job.log.clone()).flatten();
        let Some(log) = log else { return };
        let document = json!({"k": "end", "generation": generation, "end_sample": target, "reason": reason});
        let result = self.call(Guard::Guarded, Some(token), move || log.append(document)).await;
        match result {
            Ok(_) => {}
            Err(error) if error.is_not_found() || matches!(error, CallError::StaleJob) => {
                self.cancel_job(rid, token);
                return;
            }
            Err(_) => {
                // A raw OSError or fsync failure must not escape or lose the finish.
                self.lock_job(rid, |job| {
                    job.log_failures += 1;
                    if job.log_failures >= 3 {
                        job.state = "failed".into();
                        job.reason = Some("storage".into());
                        job.terminal = true;
                    }
                });
                return;
            }
        }
        self.lock_job(rid, |job| {
            job.log_failures = 0;
            job.finish_target = None;
            job.segment_finished = true;
            job.finished_durable = Some(target);
            job.checkpoint_dirty = true;
            job.cursor_exhausted = false;
            job.audio_fault = false;
        });
    }

    /// Flush deferred and new closed ranges durably; independent of whether new ranges arrived.
    async fn append_closed(
        self: &Arc<Self>,
        rid: &str,
        token: u64,
        closed: Vec<Segment>,
    ) -> Result<bool, RecorderError> {
        let (deferred_len, uncertain) =
            match self.view_job(rid, |job| (job.deferred_segments.len(), job.deferred_uncertain)) {
                Some(v) => v,
                None => return Ok(false),
            };
        if closed.is_empty() && deferred_len == 0 && !uncertain {
            return Ok(true);
        }
        let (has_transcript, has_log) = match self.view_job(rid, |job| (job.transcript.is_some(), job.log.is_some())) {
            Some(v) => v,
            None => return Ok(false),
        };
        if !has_transcript || !has_log {
            return Ok(false);
        }
        if uncertain && !self.reconcile_deferred(rid, token).await {
            return Ok(false);
        }
        let deferred_len = self.view_job(rid, |job| job.deferred_segments.len()).unwrap_or(0);
        if closed.is_empty() && deferred_len == 0 {
            return Ok(true);
        }
        let generation = self.view_job(rid, |job| job.generation).unwrap_or(0);
        let mut documents: Vec<Value> = Vec::new();
        let mut capacity_failed = false;
        for segment in &closed {
            if !self.ensure_capacity(rid, segment.segment_id) {
                capacity_failed = true;
                break;
            }
            let revision =
                match self.view_job(rid, |job| job.transcript.as_ref().map(|t| t.next_revision(segment.segment_id))) {
                    Some(Some(Ok(revision))) => revision,
                    _ => {
                        capacity_failed = true;
                        break;
                    }
                };
            documents.push(json!({
                "k": "seg",
                "generation": generation,
                "segment_id": segment.segment_id,
                "start": segment.start,
                "end": segment.end,
                "window_start": segment.window_start,
                "window_end": segment.window_end,
                "close_reason": segment.close_reason,
                "final_revision": revision,
            }));
        }
        if capacity_failed {
            let remaining: Vec<Value> =
                closed[documents.len()..].iter().map(|segment| self.segment_document(rid, segment)).collect();
            let added = documents.len() + remaining.len();
            let too_many = self
                .lock_job(rid, |job| {
                    if job.deferred_segments.len() + added > DEFERRED_MAX {
                        job.state = "failed".into();
                        job.reason = Some("storage".into());
                        job.terminal = true;
                        true
                    } else {
                        job.deferred_segments.extend(documents.into_iter().chain(remaining));
                        false
                    }
                })
                .unwrap_or(true);
            let _ = too_many;
            return Ok(false);
        }
        let deferred: Vec<Value> =
            self.view_job(rid, |job| job.deferred_segments.iter().cloned().collect()).unwrap_or_default();
        let batch: Vec<Value> = deferred.into_iter().chain(documents).collect();
        if batch.len() > DEFERRED_MAX {
            self.lock_job(rid, |job| {
                job.state = "failed".into();
                job.reason = Some("storage".into());
                job.terminal = true;
            });
            return Ok(false);
        }
        let log = self.view_job(rid, |job| job.log.clone()).flatten();
        let Some(log) = log else { return Ok(false) };
        let payload = Value::Array(batch.clone());
        let result = self.call(Guard::Guarded, Some(token), move || log.append(payload)).await;
        match result {
            Ok(_) => {}
            Err(error) if error.is_not_found() || matches!(error, CallError::StaleJob) => {
                self.cancel_job(rid, token);
                return Ok(false);
            }
            Err(error) if error.is_corrupt() => {
                self.lock_job(rid, |job| {
                    job.state = "failed".into();
                    job.reason = Some("transcript_corrupt".into());
                    job.corrupt = true;
                    job.terminal = true;
                });
                return Ok(false);
            }
            Err(_) => {
                self.restore_deferred(rid, batch);
                self.lock_job(rid, |job| {
                    job.deferred_uncertain = true;
                    job.log_failures += 1;
                    if job.log_failures >= 3 {
                        job.state = "failed".into();
                        job.reason = Some("storage".into());
                        job.terminal = true;
                    }
                });
                return Ok(false);
            }
        }
        let mut closed_ids: Vec<i64> = Vec::new();
        for document in &batch {
            if let Some(id) = document.get("segment_id").and_then(Value::as_i64) {
                closed_ids.push(id);
            }
        }
        self.lock_job(rid, |job| {
            job.deferred_segments.clear();
            job.deferred_uncertain = false;
            job.log_failures = 0;
            job.checkpoint_dirty = true;
            job.cursor_exhausted = false;
            if job.cursor_next_start.is_none()
                && let Some(start) = batch.first().and_then(|d| d.get("start")).and_then(Value::as_u64)
            {
                job.cursor_next_start = Some(start);
            }
            job.counts.pending += batch.len() as u64;
            for document in &batch {
                let end = document.get("end").and_then(Value::as_u64).unwrap_or(0);
                job.resume_sample = job.resume_sample.max(end);
            }
            if let Some(preview) = &job.preview_work
                && closed_ids.contains(&(preview.segment_id as i64))
            {
                job.preview_work = None;
                if let Some(task) = job.preview_task.take() {
                    task.abort();
                }
            }
        });
        Ok(true)
    }

    /// Put an attempted batch back, preserving every record for a later durable retry.
    fn restore_deferred(self: &Arc<Self>, rid: &str, batch: Vec<Value>) {
        self.lock_job(rid, |job| {
            if batch.len() > DEFERRED_MAX {
                job.state = "failed".into();
                job.reason = Some("storage".into());
                job.terminal = true;
                return;
            }
            job.deferred_segments.clear();
            job.deferred_segments.extend(batch);
        });
    }

    /// After an ambiguous append failure, learn which segment records actually landed.
    ///
    /// A write may succeed and its fsync raise, so retrying the same batch blindly could double-count
    /// pending segments. Replaying the authoritative log lets us drop the landed prefix, keep the rest
    /// for retry and restore counts/revisions to the log's state.
    async fn reconcile_deferred(self: &Arc<Self>, rid: &str, token: u64) -> bool {
        let Some(log) = self.view_job(rid, |job| job.log.clone()).flatten() else {
            return false;
        };
        let replayed = self
            .call(Guard::Guarded, Some(token), {
                let log = log.clone();
                move || log.replay(Hint::Stored)
            })
            .await;
        let (mut transcript, cursors) = match replayed {
            Ok(pair) => pair,
            Err(CallError::StaleJob) => {
                self.cancel_job(rid, token);
                return false;
            }
            Err(error) if error.is_not_found() => {
                self.cancel_job(rid, token);
                return false;
            }
            Err(_) => {
                // Replay is the recovery; a failure keeps deferred state.
                self.lock_job(rid, |job| {
                    job.log_failures += 1;
                    if job.log_failures >= 3 {
                        job.state = "failed".into();
                        job.reason = Some("storage".into());
                        job.terminal = true;
                    }
                });
                return false;
            }
        };
        let last_end = match self.last_seg_end(token, log).await {
            Ok(last) => last,
            Err(error) if error.is_not_found() || matches!(error, CallError::StaleJob) => {
                self.cancel_job(rid, token);
                return false;
            }
            Err(_) => {
                self.lock_job(rid, |job| {
                    job.log_failures += 1;
                    if job.log_failures >= 3 {
                        job.state = "failed".into();
                        job.reason = Some("storage".into());
                        job.terminal = true;
                    }
                });
                return false;
            }
        };
        let generation = self.view_job(rid, |job| job.generation).unwrap_or(0);
        if cursors.end_offset == 0 && cursors.final_cursor.is_none() {
            // An empty log has no generation yet; adopt the recording generation before any apply.
            transcript.generation = generation;
        }
        let transcript = Arc::new(transcript);
        let next_segment = cursors.segmentation.next_segment_id;
        let mut failed = false;
        self.lock_job(rid, |job| {
            job.transcript = Some(transcript);
            job.counts = cursors.counts;
            job.transcript_revision = cursors.transcript_revision;
            job.resume_sample = job.resume_sample.max(last_end);
            let kept: Vec<Value> = job
                .deferred_segments
                .iter()
                .filter(|d| d.get("segment_id").and_then(Value::as_u64).unwrap_or(0) >= next_segment)
                .cloned()
                .collect();
            if kept.len() > DEFERRED_MAX {
                job.state = "failed".into();
                job.reason = Some("storage".into());
                job.terminal = true;
                failed = true;
                return;
            }
            job.deferred_segments = kept.into();
            job.deferred_uncertain = false;
            job.log_failures = 0;
            // A tail checkpoint boundary from before the failure need not be trusted now.
            job.log_offset = 0;
            job.checkpoint_log_offset = 0;
            if let Some(task) = job.preview_task.take() {
                task.abort();
                job.preview_work = None;
            }
            if job.outstanding.is_empty() {
                match cursors.final_cursor {
                    Some(cursor) => {
                        job.cursor_offset = cursor.log_offset;
                        job.cursor_exhausted = false;
                    }
                    None => {
                        job.cursor_offset = cursors.end_offset;
                        job.cursor_exhausted = true;
                    }
                }
            }
        });
        !failed
    }

    fn segment_document(self: &Arc<Self>, rid: &str, segment: &Segment) -> Value {
        let generation = self.view_job(rid, |job| job.generation).unwrap_or(0);
        let revision = self
            .view_job(rid, |job| job.transcript.as_ref().and_then(|t| t.next_revision(segment.segment_id).ok()))
            .flatten()
            .unwrap_or(1);
        json!({
            "k": "seg",
            "generation": generation,
            "segment_id": segment.segment_id,
            "start": segment.start,
            "end": segment.end,
            "window_start": segment.window_start,
            "window_end": segment.window_end,
            "close_reason": segment.close_reason,
            "final_revision": revision,
        })
    }

    async fn preview(self: &Arc<Self>, rid: &str) {
        let (state, ended, preview_busy, has_segmenter, has_transcript, audio_fault, probe_code, durable) = match self
            .view_job(rid, |job| {
                (
                    job.state.clone(),
                    job.ended,
                    job.preview_task.is_some() || job.preview_work.is_some(),
                    job.segmenter.is_some(),
                    job.transcript.is_some(),
                    job.audio_fault,
                    job.probe_code.clone(),
                    job.durable,
                )
            }) {
            Some(v) => v,
            None => return,
        };
        if state == "unavailable" || ended || preview_busy || !has_segmenter || !has_transcript || audio_fault {
            return;
        }
        if probe_code.is_some() {
            return;
        }
        let window: PreviewWindow =
            match self.lock_job(rid, |job| job.segmenter.as_mut().map(|segmenter| segmenter.preview(Some(durable)))) {
                Some(Some(Ok(Some(window)))) => window,
                _ => return,
            };
        let multiplier = self.cadence_multiplier(rid);
        let cadence = self.config.preview_cadence_samples() * multiplier;
        let last_preview_end = self.view_job(rid, |job| job.last_preview_end).unwrap_or(-1);
        if (window.end as i128) - (last_preview_end as i128) < cadence as i128 {
            return;
        }
        if !self.ensure_capacity(rid, window.segment_id) {
            return;
        }
        let revision =
            match self.view_job(rid, |job| job.transcript.as_ref().map(|t| t.next_revision(window.segment_id))) {
                Some(Some(Ok(revision))) => revision,
                _ => return,
            };
        let work = PreviewWork {
            segment_id: window.segment_id,
            revision,
            start: window.start,
            end: window.end,
            window_start: window.window_start,
            window_end: window.window_end,
        };
        let generation = self.view_job(rid, |job| job.generation).unwrap_or(0);
        let token = self.job_token(rid);
        let Some(token) = token else { return };
        let task = self.spawn(rid, token, WorkKind::Preview, Work::Preview(work.clone()), generation);
        self.lock_job(rid, |job| {
            job.last_preview_end = window.end as i64;
            job.preview_work = Some(work);
            job.preview_task = Some(task);
        });
    }

    fn cadence_multiplier(self: &Arc<Self>, rid: &str) -> u64 {
        let lag = self.view_job(rid, |job| job.lag()).unwrap_or(0);
        if lag >= samples(LAG_DEGRADED_SECONDS) {
            4
        } else if lag >= samples(LAG_CATCHUP_SECONDS) {
            2
        } else {
            1
        }
    }

    fn spawn(self: &Arc<Self>, rid: &str, token: u64, kind: WorkKind, work: Work, generation: u64) -> JoinHandle<()> {
        let shared = self.clone();
        let voice = self.voice.clone();
        let rid = rid.to_owned();
        let rid_for_task = rid.clone();
        let loader_work = work.clone();
        let loader_shared = self.clone();
        let loader: WindowLoader = Box::new(move || {
            let shared = loader_shared.clone();
            let work = loader_work.clone();
            let rid = rid.clone();
            Box::pin(async move {
                let mut end = work.window_end();
                let mut pad_to = None;
                if work.end().saturating_sub(work.start()) < samples(MIN_INFERENCE_SECONDS) {
                    end = end.max(work.window_start() + samples(MIN_INFERENCE_SECONDS));
                    pad_to = Some(end - work.window_start());
                }
                let window_start = work.window_start();
                let store = shared.store.clone();
                let store = store.clone();
                let id = rid.clone();
                let bytes = shared
                    .call(Guard::Guarded, Some(token), move || store.read_window_wav(&id, window_start, end, pad_to))
                    .await
                    .map_err(|error| -> BoxError { Box::new(std::io::Error::other(error.log_code())) })?;
                Ok(bytes)
            })
        });
        let window_kind = match kind {
            WorkKind::Preview => WindowKind::Preview,
            WorkKind::Final => WindowKind::Final,
        };
        tokio::spawn(async move {
            let value = voice.transcribe_window(loader, window_kind, generation).await;
            std_lock(&shared.results).push_back(QueuedResult { rid: rid_for_task, token, kind, work, value });
            shared.notify();
        })
    }

    async fn finals(self: &Arc<Self>, rid: &str, now: f64) {
        let (state, probe_code, audio_fault, has_log) = match self
            .view_job(rid, |job| (job.state.clone(), job.probe_code.clone(), job.audio_fault, job.log.is_some()))
        {
            Some(v) => v,
            None => return,
        };
        if state == "unavailable" || probe_code.is_some() || audio_fault || !has_log {
            return;
        }
        loop {
            if self.is_closed() {
                return;
            }
            let (outstanding, token) = match self.view_job(rid, |job| (job.outstanding.len(), job.token)) {
                Some(v) => v,
                None => return,
            };
            if outstanding >= self.limits.max_outstanding_finals {
                return;
            }
            if self.voice.recorder_final_backlog() >= self.voice.max_recorder_finals() {
                self.lock_job(rid, |job| job.final_wait_until = now + self.limits.retry_soon);
                return;
            }
            self.lock_job(rid, |job| job.final_wait_until = 0.0);
            let Some(work) = self.take_work(rid, now).await else { return };
            if work.isolated.is_none() && !self.ensure_capacity(rid, work.segment_id) {
                self.requeue(rid, &work, now, self.limits.retry_soon);
                return;
            }
            let target = match self.view_job(rid, |job| work.isolated.clone().or_else(|| job.transcript.clone())) {
                Some(Some(target)) => target,
                _ => return,
            };
            let mut work = work;
            let existing = target.segment(work.segment_id).ok().flatten();
            let revision_result = if let Some(existing) = &existing {
                if existing.status == "final" {
                    target.reserve_through(work.segment_id, work.revision)
                } else {
                    target.next_revision(work.segment_id)
                }
            } else {
                target.next_revision(work.segment_id)
            };
            match revision_result {
                Ok(revision) => work.revision = revision,
                Err(_) => {
                    self.requeue(rid, &work, now, self.limits.retry_soon);
                    return;
                }
            }
            if work.end - work.start < self.config.frame_samples() {
                let _ = self.skip_segment(rid, token, &work, target).await;
                continue;
            }
            let generation = self.view_job(rid, |job| job.generation).unwrap_or(0);
            let work_for_task = work.clone();
            self.lock_job(rid, |job| {
                job.final_work.push(work_for_task);
            });
            let task = self.spawn(rid, token, WorkKind::Final, Work::Final(work.clone()), generation);
            let inserted = self
                .lock_job(rid, |job| {
                    job.outstanding.push((work.segment_id, task));
                    true
                })
                .unwrap_or(false);
            if !inserted {
                return;
            }
        }
    }

    async fn skip_segment(
        self: &Arc<Self>,
        rid: &str,
        token: u64,
        work: &FinalWork,
        target: Arc<Transcript>,
    ) -> Result<bool, RecorderError> {
        let generation = self.view_job(rid, |job| job.generation).unwrap_or(0);
        let segment = TranscriptSegment {
            segment_id: work.segment_id,
            revision: work.revision,
            start: work.start,
            end: work.end,
            status: "skipped".into(),
            raw_text: String::new(),
            text: String::new(),
            attempt: 1,
            generation,
            window_start: Some(work.window_start),
            uncertain_join: false,
            join: "none".into(),
            retranscription_token: work.retranscription_token.clone(),
        };
        self.commit_segment(rid, token, work, segment, target, true).await
    }

    async fn take_work(self: &Arc<Self>, rid: &str, now: f64) -> Option<FinalWork> {
        let from_cursor = {
            let mut driver = std_lock(&self.driver);
            let job = driver.jobs.get_mut(rid)?;
            let due: Vec<usize> =
                job.retry_heap.iter().enumerate().filter(|(_, w)| w.due <= now).map(|(i, _)| i).collect();
            if !due.is_empty() {
                let best = due
                    .into_iter()
                    .min_by(|a, b| {
                        let wa = &job.retry_heap[*a];
                        let wb = &job.retry_heap[*b];
                        wa.due.total_cmp(&wb.due).then(wa.segment_id.cmp(&wb.segment_id))
                    })
                    .unwrap_or(0);
                return Some(job.retry_heap.remove(best));
            }
            if !job.retry_heap.is_empty() && job.retry_heap.len() + job.outstanding.len() >= self.limits.max_retry_heap
            {
                // Never grow the heap or outstanding work without bound: pause the cursor while retries wait.
                return None;
            }
            if let Some(work) = job.retry_targets.pop_front() {
                return Some(work);
            }
            if job.cursor_exhausted {
                return None;
            }
            false
        };
        if from_cursor {
            return None;
        }
        self.next_cursor_work(rid).await
    }

    /// Read the next durable seg record. Returns None when the cursor is exhausted.
    async fn next_cursor_work(self: &Arc<Self>, rid: &str) -> Option<FinalWork> {
        let Some(Some((token, offset, log))) =
            self.view_job(rid, |job| job.log.as_ref().map(|log| (job.token, job.cursor_offset, log.clone())))
        else {
            return None;
        };
        loop {
            let log_for_call = log.clone();
            let result = self.call(Guard::Guarded, Some(token), move || next_seg(&log_for_call, offset)).await;
            let record = match result {
                Ok(Some(record)) => record,
                Ok(None) => {
                    self.lock_job(rid, |job| {
                        job.cursor_exhausted = true;
                        job.cursor_next_start = None;
                    });
                    return None;
                }
                Err(error) if error.is_not_found() || matches!(error, CallError::StaleJob) => {
                    self.cancel_job(rid, token);
                    return None;
                }
                Err(_) => {
                    self.lock_job(rid, |job| {
                        job.state = "failed".into();
                        job.reason = Some("storage".into());
                    });
                    return None;
                }
            };
            let (record_offset, record_end, document) = record;
            let segment_id = document.get("segment_id").and_then(Value::as_u64).unwrap_or(0);
            let mut skip = false;
            self.lock_job(rid, |job| {
                job.cursor_offset = record_end;
                if let Some(transcript) = &job.transcript {
                    if segment_id as i128 <= transcript.paged_through().unwrap_or(-1) as i128 {
                        skip = true;
                        return;
                    }
                    if let Ok(Some(existing)) = transcript.segment(segment_id)
                        && Transcript::terminal(&existing)
                    {
                        skip = true;
                        return;
                    }
                }
                job.cursor_next_start = document.get("start").and_then(Value::as_u64);
            });
            if skip {
                continue;
            }
            let start = document.get("start").and_then(Value::as_u64).unwrap_or(0);
            return Some(FinalWork {
                segment_id,
                revision: document.get("final_revision").and_then(Value::as_u64).unwrap_or(0),
                attempt: 1,
                start,
                end: document.get("end").and_then(Value::as_u64).unwrap_or(0),
                window_start: document.get("window_start").and_then(Value::as_u64).unwrap_or(0),
                window_end: document.get("window_end").and_then(Value::as_u64).unwrap_or(0),
                close_reason: document.get("close_reason").and_then(Value::as_str).unwrap_or("silence").to_owned(),
                offset: record_offset,
                retranscription_token: None,
                isolated: None,
                previous_status: Some("pending".into()),
                due: 0.0,
            });
        }
    }

    fn requeue(self: &Arc<Self>, rid: &str, work: &FinalWork, now: f64, delay: f64) {
        let max = self.limits.max_retry_heap;
        self.lock_job(rid, |job| {
            if work.retranscription_token.is_some() && job.retry_pass {
                let mut work = work.clone();
                work.due = now + delay;
                if job.retry_targets.len() < MAX_RETRY_TARGETS {
                    job.retry_targets.push_back(work);
                }
                return;
            }
            // A work item taken from the cursor is requeued at its own offset so it is not lost.
            if work.offset != 0 && job.cursor_offset >= work.offset {
                job.cursor_offset = work.offset;
                job.cursor_exhausted = false;
                job.cursor_next_start = Some(work.start);
                return;
            }
            let mut work = work.clone();
            work.due = now + delay;
            if job.retry_heap.len() < max {
                job.retry_heap.push(work);
            }
        });
    }
}

/// (record offset, end offset, document).
fn next_seg(log: &TranscriptLog, offset: u64) -> crate::Result<Option<(u64, u64, Value)>> {
    match log.iter_seg(offset)?.next() {
        Some(record) => {
            let record: LogRecord = record?;
            Ok(Some((record.offset, record.end_offset, Value::Object(record.document))))
        }
        None => Ok(None),
    }
}

fn transcribe_log_code(error: &TranscribeError) -> &'static str {
    match error {
        TranscribeError::Voice { .. } => "voice_error",
        TranscribeError::Load(_) => "load_error",
        TranscribeError::Other(_) => "other_error",
    }
}

fn bounded_text(value: &str) -> String {
    value.chars().take(MAX_TEXT_CHARS).collect()
}

fn logical_status(segment: &TranscriptSegment) -> String {
    // Aggregate status used by checkpoints: a retryable error is still pending, not terminal.
    if segment.status == "error" && segment.attempt < MAX_ATTEMPTS { "pending".into() } else { segment.status.clone() }
}

impl Shared {
    fn drop_error(&self, error: &TranscribeError) -> bool {
        match error {
            TranscribeError::Voice { code, .. } => is_drop_code(code),
            _ => false,
        }
    }

    fn ensure_capacity(self: &Arc<Self>, rid: &str, segment_id: u64) -> bool {
        let transcript = match self.view_job(rid, |job| job.transcript.clone()) {
            Some(Some(transcript)) => transcript,
            _ => return false,
        };
        let active = transcript.active_segment_ids().ok();
        let paged = transcript.paged_through().ok();
        let len = transcript.active_segment_ids().map(|v| v.len()).unwrap_or(0);
        let max = transcript.max_active_segments;
        match (active, paged) {
            (Some(active), Some(paged)) => {
                if active.contains(&segment_id) {
                    return true;
                }
                if (segment_id as i128) <= paged as i128 {
                    return false;
                }
                if len < max {
                    return true;
                }
            }
            _ => return false,
        }
        self.page(rid, true);
        let transcript = match self.view_job(rid, |job| job.transcript.clone()) {
            Some(Some(transcript)) => transcript,
            _ => return false,
        };
        let max = transcript.max_active_segments;
        transcript.active_segment_ids().is_ok_and(|ids| ids.len() < max)
    }

    fn maybe_page(self: &Arc<Self>, rid: &str) {
        self.page(rid, false);
    }

    fn page(self: &Arc<Self>, rid: &str, aggressive: bool) {
        let keep = if aggressive { 0 } else { self.limits.active_keep };
        let mut driver = std_lock(&self.driver);
        let Some(job) = driver.jobs.get_mut(rid) else { return };
        if !job.ready {
            return;
        }
        let Some(transcript) = job.transcript.clone() else { return };
        let Ok(ids) = transcript.active_segment_ids() else { return };
        if ids.is_empty() {
            return;
        }
        let mut protected: BTreeSet<u64> = BTreeSet::new();
        protected.extend(job.outstanding.iter().map(|(id, _)| *id));
        protected.extend(job.retry_heap.iter().map(|w| w.segment_id));
        if let Some(preview) = &job.preview_work {
            protected.insert(preview.segment_id);
        }
        if let Some(segmenter) = &job.segmenter
            && segmenter.active_start().is_some()
        {
            protected.insert(segmenter.next_segment_id());
        }
        let mut terminal = Vec::new();
        for segment_id in ids {
            if protected.contains(&segment_id) {
                break;
            }
            let segment = transcript.segment(segment_id).ok().flatten();
            let Some(segment) = segment else { break };
            if !Transcript::terminal(&segment) {
                break;
            }
            terminal.push(segment_id);
        }
        if terminal.len() <= keep {
            return;
        }
        let target = terminal[terminal.len() - keep - 1];
        if transcript.page_out_through(target).is_err() {
            return;
        }
        job.checkpoint_dirty = true;
        // The current totals no longer describe the old prefix boundary, and the log exposes no
        // per-record offset from a live append. A full-replay checkpoint is correct and bounded.
        job.log_offset = 0;
        job.checkpoint_log_offset = 0;
    }

    fn update_state(self: &Arc<Self>, rid: &str) {
        let mut driver = std_lock(&self.driver);
        let Some(job) = driver.jobs.get_mut(rid) else { return };
        if job.state == "unavailable" || job.probe_code.is_some() {
            return;
        }
        if job.state == "failed" && (job.corrupt || job.audio_fault || job.terminal) {
            return;
        }
        if job.terminal {
            return;
        }
        if job.retry_pass {
            let pending_retry = job.final_work.iter().any(|w| w.retranscription_token.is_some());
            if !job.retry_targets.is_empty() || pending_retry {
                job.state = "catching_up".into();
                return;
            }
            job.retry_pass = false;
        }
        let lag = job.lag();
        if job.ended {
            if all_done(self, job) {
                let errors = job.counts.error;
                job.state = if errors > 0 { "failed" } else { "complete" }.into();
                job.reason = if errors > 0 { Some("transcript_failed".into()) } else { None };
                job.terminal = true;
            } else {
                job.state = "catching_up".into();
            }
            return;
        }
        if !job.first_success {
            job.state = "preparing".into();
            job.reason = None;
            return;
        }
        if lag >= samples(LAG_CATCHUP_SECONDS) {
            job.state = "catching_up".into();
        } else {
            let _ = samples(LAG_LIVE_SECONDS);
            job.state = "live".into();
        }
    }

    async fn publish_progress(self: &Arc<Self>, rid: &str, force: bool) {
        let (token, state, progress) = {
            let mut driver = std_lock(&self.driver);
            let Some(job) = driver.jobs.get_mut(rid) else { return };
            if job.progress_running() {
                // A progress publish is in flight; the next tick tries again.
                return;
            }
            if job.progress_task.is_some() {
                job.progress_task = None;
            }
            let now = self.now();
            if !force && now - job.last_progress_at < self.limits.progress_interval {
                return;
            }
            job.last_progress_at = now;
            let mut progress = serde_json::Map::new();
            progress.insert("processed_through".into(), Value::from(job.processed_through()));
            progress.insert("lag_samples".into(), Value::from(job.lag()));
            progress.insert("preview_through".into(), Value::from(job.preview_through));
            progress.insert("pending_finals".into(), Value::from(job.counts.pending));
            progress.insert("failed".into(), Value::from(job.counts.error));
            progress.insert("transcript_revision".into(), Value::from(job.transcript_revision));
            if let Some(reason) = &job.reason {
                progress.insert("reason".into(), Value::from(reason.clone()));
            }
            (job.token, job.state.clone(), Value::Object(progress))
        };
        let service = self.service.clone();
        let id = rid.to_owned();
        let done = Arc::new(AtomicBool::new(false));
        let done_task = done.clone();
        let shared = self.clone();
        let shared_call = self.clone();
        let rid_owned = rid.to_owned();
        let task = tokio::spawn(async move {
            let _ = shared_call
                .call(Guard::Guarded, Some(token), move || service.set_transcription_progress(&id, &state, &progress))
                .await;
            done_task.store(true, Ordering::SeqCst);
            shared.lock_job(&rid_owned, |job| {
                if job.progress_task.as_ref().is_some_and(|(_, flag)| Arc::ptr_eq(flag, &done_task)) {
                    job.progress_task = None;
                }
            });
            shared.notify();
        });
        self.lock_job(rid, |job| job.progress_task = Some((task, done)));
    }

    async fn maybe_checkpoint(self: &Arc<Self>, rid: &str, now: f64) {
        let (token, log) = {
            let mut driver = std_lock(&self.driver);
            let Some(job) = driver.jobs.get_mut(rid) else { return };
            if !job.checkpoint_dirty || job.checkpoint_task.is_some() || job.log.is_none() {
                return;
            }
            if job.checkpoint_task.as_ref().is_some_and(|(_, done)| done.load(Ordering::SeqCst)) {
                job.checkpoint_task = None;
            } else if job.checkpoint_task.is_some() {
                return;
            }
            if now - job.last_checkpoint_at < self.limits.checkpoint_interval {
                return;
            }
            job.checkpoint_dirty = false;
            job.last_checkpoint_at = now;
            let checkpoint = self.checkpoint_job(job);
            let Some(checkpoint) = checkpoint else { return };
            let Some(log) = job.log.clone() else { return };
            (job.token, (log, checkpoint))
        };
        let (log, checkpoint) = log;
        let service_log = log;
        let done = Arc::new(AtomicBool::new(false));
        let done_task = done.clone();
        let shared = self.clone();
        let shared_call = self.clone();
        let rid_owned = rid.to_owned();
        let task = tokio::spawn(async move {
            let _ =
                shared_call.call(Guard::Guarded, Some(token), move || service_log.write_checkpoint(&checkpoint)).await;
            done_task.store(true, Ordering::SeqCst);
            shared.lock_job(&rid_owned, |job| {
                if job.checkpoint_task.as_ref().is_some_and(|(_, flag)| Arc::ptr_eq(flag, &done_task)) {
                    job.checkpoint_task = None;
                }
            });
            shared.notify();
        });
        self.lock_job(rid, |job| job.checkpoint_task = Some((task, done)));
    }

    fn checkpoint_job(&self, job: &RecordingJob) -> Option<Checkpoint> {
        let transcript = job.transcript.as_ref()?;
        let segmenter = job.segmenter.as_ref()?;
        let tail_boundary = job.checkpoint_log_offset > 0;
        let counts = if tail_boundary { job.prefix_counts } else { job.counts };
        let revision = if tail_boundary { job.prefix_transcript_revision } else { job.transcript_revision };
        let transcript_checkpoint: TranscriptCheckpoint = transcript.checkpoint().ok()?;
        Some(Checkpoint {
            generation: job.generation,
            transcript: transcript_checkpoint,
            log_offset: job.checkpoint_log_offset,
            final_cursor: None,
            segmentation: Segmentation {
                next_segment_id: segmenter.next_segment_id(),
                resume_sample: job.resume_sample,
                ended_at: if job.segment_finished { job.finished_durable } else { None },
            },
            transcript_revision: revision,
            counts,
            state: job.state.clone(),
            reason: job.reason.clone(),
            body_sha256: None,
            prefix_sha256: None,
        })
    }

    async fn final_checkpoints(self: &Arc<Self>) {
        let host = std_lock(&self.host).clone();
        let Some(host) = host else { return };
        let items: Vec<(Arc<TranscriptLog>, Checkpoint)> = {
            let driver = std_lock(&self.driver);
            driver
                .jobs
                .values
                .values()
                .filter(|job| job.ready)
                .filter_map(|job| {
                    let log = job.log.clone()?;
                    let checkpoint = self.checkpoint_job(job)?;
                    Some((log, checkpoint))
                })
                .collect()
        };
        for (log, checkpoint) in items {
            let job = Box::new(move || {
                let _ = log.write_checkpoint(&checkpoint);
            });
            let _ = host.submit_background(job).await;
        }
    }

    fn drop_stale_preview(self: &Arc<Self>, rid: &str) {
        let mut driver = std_lock(&self.driver);
        let Some(job) = driver.jobs.get_mut(rid) else { return };
        let Some(preview) = &job.preview_work else { return };
        let Some(transcript) = &job.transcript else { return };
        let segment_id = preview.segment_id;
        let stale = transcript.segment(segment_id).ok().flatten().is_some_and(|segment| segment.status == "final");
        if stale {
            job.preview_work = None;
            if let Some(task) = job.preview_task.take() {
                task.abort();
            }
        }
    }

    fn cancel_job(self: &Arc<Self>, rid: &str, token: u64) {
        let job = std_lock(&self.driver).jobs.shift_remove(rid);
        if let Some(job) = job {
            for (_, task) in job.outstanding {
                task.abort();
            }
            if let Some(task) = job.preview_task {
                task.abort();
            }
            if let Some((task, _)) = job.progress_task {
                task.abort();
            }
            if let Some((task, _)) = job.checkpoint_task {
                task.abort();
            }
        }
        let mut signals = std_lock(&self.signals);
        signals.tokens.remove(&token);
        if let Some(signal) = signals.signals.get_mut(rid)
            && signal.token == Some(token)
        {
            signal.cancelled = true;
        }
    }

    fn trim_jobs(self: &Arc<Self>) {
        let max = self.limits.max_jobs;
        loop {
            let victim = {
                let driver = std_lock(&self.driver);
                if driver.jobs.len() <= max {
                    return;
                }
                driver
                    .jobs
                    .keys()
                    .into_iter()
                    .find(|rid| driver.jobs.get(rid).is_some_and(|job| !job.pumping && job.terminal))
                    .map(|rid| {
                        let token = driver.jobs.get(&rid).map(|job| job.token).unwrap_or(0);
                        (rid, token)
                    })
            };
            let Some((rid, token)) = victim else { return };
            let job = std_lock(&self.driver).jobs.shift_remove(&rid);
            if let Some(job) = job {
                let mut signals = std_lock(&self.signals);
                signals.tokens.remove(&job.token);
                if signals.signals.get(&rid).is_some_and(|signal| signal.token == Some(job.token)) {
                    signals.signals.remove(&rid);
                }
            }
            let _ = (rid, token);
        }
    }

    // -- reconciliation and queues -----------------------------------------------------------------------------

    async fn maybe_reconcile(self: &Arc<Self>, now: f64) {
        {
            let mut driver = std_lock(&self.driver);
            if now - driver.last_reconcile_at < self.limits.reconcile_interval {
                return;
            }
            driver.last_reconcile_at = now;
        }
        let service = self.service.clone();
        let items = match self.call(Guard::Unguarded, None, move || service.list(50)).await {
            Ok(items) => items,
            Err(_) => return,
        };
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for item in &items {
            let Some(rid) = item.get("id").and_then(Value::as_str).map(str::to_owned) else {
                continue;
            };
            seen.insert(rid.clone());
            if std_lock(&self.signals).cancelled.contains(&rid) {
                continue;
            }
            let (needs_job, durable, ended, recovered) = {
                let mut signals = std_lock(&self.signals);
                let signal = signals.signals.entry(rid.clone()).or_default();
                merge_state_locked(signal, item);
                let token_free = signal.token.is_none();
                let not_cancelled = !signal.cancelled;
                ((token_free, not_cancelled), signal.durable_offset, signal.ended, signal.recovered)
            };
            let (token_free, not_cancelled) = needs_job;
            let in_jobs = self.job_token(&rid).is_some();
            let in_queue = std_lock(&self.signals).queue.contains(&rid);
            let in_hints = std_lock(&self.signals).complete_hints.contains(&rid);
            let needs_job = token_free && not_cancelled && !in_jobs && !in_queue && !in_hints;
            if needs_job && (durable > 0 || ended || recovered) {
                let mut signals = std_lock(&self.signals);
                if !signals.queue.contains(&rid) {
                    signals.queue.push_back(rid);
                }
            }
        }
        // `service.list` is bounded to the newest recordings. An existing job outside that window still
        // needs the authoritative state, so reconcile each one directly and treat only a missing row as
        // a deletion (a transient read error never deletes a job).
        let job_ids: Vec<String> = std_lock(&self.driver).jobs.keys();
        for rid in job_ids {
            if seen.contains(&rid) {
                continue;
            }
            let service = self.service.clone();
            let id = rid.clone();
            match self.call(Guard::Unguarded, None, move || service.get(&id)).await {
                Ok(state) => {
                    let mut signals = std_lock(&self.signals);
                    if let Some(signal) = signals.signals.get_mut(&rid)
                        && !signal.cancelled
                    {
                        merge_state_locked(signal, &state);
                    }
                    seen.insert(rid);
                }
                Err(error) if error.is_not_found() => {
                    let scheduler = self.cancel_handle();
                    if let Some(scheduler) = scheduler {
                        scheduler.cancel(&rid);
                    } else {
                        self.cancel_internal(&rid);
                    }
                }
                Err(_) => continue,
            }
        }
        self.enqueue_enumerated().await;
        if items.len() < 50 {
            // The list was exhaustive: a job for a recording that is no longer present was deleted.
            let job_ids: Vec<String> = std_lock(&self.driver).jobs.keys();
            for rid in job_ids {
                if !seen.contains(&rid) && !std_lock(&self.signals).cancelled.contains(&rid) {
                    self.cancel_internal(&rid);
                }
            }
        }
    }

    fn cancel_handle(self: &Arc<Self>) -> Option<Arc<RecorderScheduler>> {
        None
    }

    fn cancel_internal(self: &Arc<Self>, recording_id: &str) {
        {
            let mut state = std_lock(&self.signals);
            let limit = self.limits.max_cancelled;
            state.cancelled.insert(recording_id.to_owned(), ());
            state.cancelled.move_to_end(recording_id);
            while state.cancelled.len() > limit {
                state.cancelled.pop_oldest();
            }
            if let Some(signal) = state.signals.get_mut(recording_id) {
                signal.cancelled = true;
            }
            state.tokens.retain(|_, owner| owner != recording_id);
            state.queue.retain(|rid| rid != recording_id);
            state.complete_hints.shift_remove(recording_id);
        }
        let token = self.job_token(recording_id).unwrap_or(0);
        self.cancel_job(recording_id, token);
        self.notify();
    }

    /// Queue recordings found by the host's bounded cursor enumeration.
    async fn enqueue_enumerated(self: &Arc<Self>) {
        for _ in 0..MAX_ENUM_PAGES_PER_CYCLE {
            let after = std_lock(&self.driver).enum_after.clone();
            let service = self.service.clone();
            let after_arg = after.clone();
            let page = self
                .call(Guard::Unguarded, None, move || {
                    service.enumerate_recordings(after_arg.as_deref(), ENUM_PAGE_LIMIT)
                })
                .await;
            let Ok(page) = page else { return };
            let recordings = match page.get("recordings").and_then(Value::as_array) {
                Some(recordings) => recordings.clone(),
                None => return,
            };
            let mut room = true;
            let job_ids: BTreeSet<String> = std_lock(&self.driver).jobs.keys().into_iter().collect();
            {
                let mut signals = std_lock(&self.signals);
                if self.is_closed() {
                    return;
                }
                let mut queued: BTreeSet<String> = signals.queue.iter().cloned().collect();
                for item in &recordings {
                    let Some(object) = item.as_object() else { continue };
                    if object.contains_key("error") {
                        continue;
                    }
                    let Some(rid) = object.get("id").and_then(Value::as_str).map(str::to_owned) else {
                        continue;
                    };
                    if signals.cancelled.contains(&rid) || queued.contains(&rid) {
                        continue;
                    }
                    if job_ids.contains(&rid) {
                        continue;
                    }
                    if signals.complete_hints.contains(&rid) {
                        continue;
                    }
                    if signals.queue.len() >= self.limits.max_queued {
                        room = false;
                        break;
                    }
                    signals.queue.push_back(rid.clone());
                    queued.insert(rid);
                }
            }
            if !room {
                // Keep the cursor at this page; the next reconcile fills the freed queue slots.
                return;
            }
            let next_after = page.get("next_after").and_then(Value::as_str).map(str::to_owned);
            if next_after.as_ref().is_none_or(|n| n.is_empty() || Some(n) == after.as_ref())
                || recordings.len() < ENUM_PAGE_LIMIT
            {
                std_lock(&self.driver).enum_after = None;
                return;
            }
            std_lock(&self.driver).enum_after = next_after;
        }
    }

    // -- explicit retry targets --------------------------------------------------------------------------------

    async fn retry_targets(self: &Arc<Self>, rid: &str, token: u64, scope: &RetryScope) -> Vec<FinalWork> {
        let Some((log, transcript, generation)) = self
            .view_job(rid, |job| job.log.clone().zip(job.transcript.clone()).map(|(l, t)| (l, t, job.generation)))
            .flatten()
        else {
            return Vec::new();
        };
        let explicit = matches!(scope, RetryScope::Explicit(_));
        let requested: Vec<u64> = match scope {
            RetryScope::Explicit(ids) => ids.iter().copied().take(MAX_RETRY_TARGETS).collect(),
            _ => Vec::new(),
        };
        let items = self.call(Guard::Guarded, Some(token), move || page_all(&log)).await.unwrap_or_default();
        let mut by_id: HashMap<u64, Value> = HashMap::new();
        for item in items {
            if let Some(id) = item.get("segment_id").and_then(Value::as_u64) {
                by_id.insert(id, item);
            }
        }
        let ids: Vec<u64> = if explicit {
            // An explicit list, including [], is authoritative: it never falls back to failed/all.
            requested
        } else {
            let mut sorted: Vec<u64> = by_id.keys().copied().collect();
            sorted.sort_unstable();
            sorted
                .into_iter()
                .filter(|id| match scope {
                    RetryScope::All => true,
                    _ => by_id.get(id).and_then(|d| d.get("status")).and_then(Value::as_str) == Some("error"),
                })
                .take(MAX_RETRY_TARGETS)
                .collect()
        };
        let mut work = Vec::new();
        for segment_id in ids.into_iter().take(MAX_RETRY_TARGETS) {
            let Some(document) = by_id.get(&segment_id) else { continue };
            let status = document.get("status").and_then(Value::as_str);
            if status == Some("pending") {
                continue;
            }
            let active = transcript.segment(segment_id).ok().flatten();
            let (isolated, token_value, revision) = if active.is_none() {
                let config = TranscriptConfig { generation, ..TranscriptConfig::default() };
                let Ok(isolated) = Transcript::from_documents([document.clone()], config, None) else {
                    continue;
                };
                let Ok(token_value) = isolated.begin_retranscription(segment_id) else { continue };
                let Ok(revision) = isolated.next_revision(segment_id) else { continue };
                (Some(Arc::new(isolated)), token_value, revision)
            } else {
                let Ok(token_value) = transcript.begin_retranscription(segment_id) else { continue };
                let Ok(revision) = transcript.next_revision(segment_id) else { continue };
                (None, token_value, revision)
            };
            let start = document.get("start").and_then(Value::as_u64).unwrap_or(0);
            let end = document.get("end").and_then(Value::as_u64).unwrap_or(0);
            let window_start = document.get("window_start").and_then(Value::as_u64).unwrap_or(start);
            work.push(FinalWork {
                segment_id,
                revision,
                attempt: 1,
                start,
                end,
                window_start,
                window_end: end,
                close_reason: "retry".into(),
                offset: 0,
                retranscription_token: Some(token_value),
                isolated,
                previous_status: match status {
                    Some("final" | "error" | "skipped") => status.map(str::to_owned),
                    _ => None,
                },
                due: 0.0,
            });
        }
        work
    }
}

fn all_done(shared: &Arc<Shared>, job: &RecordingJob) -> bool {
    let pending_results = std_lock(&shared.results).iter().any(|r| r.rid == job.rid);
    job.ended
        && job.segment_finished
        && job.outstanding.is_empty()
        && job.retry_heap.is_empty()
        && job.retry_targets.is_empty()
        && !pending_results
        && job.cursor_exhausted
        && job.deferred_segments.is_empty()
        && !job.deferred_uncertain
        && !job.retry_pass
        && job.counts.pending == 0
        && !(job.finished_durable.is_some_and(|f| job.durable > f))
}

fn page_all(log: &TranscriptLog) -> crate::Result<Vec<Value>> {
    let mut items: Vec<Value> = Vec::new();
    let mut after: i64 = -1;
    loop {
        let page: Page = log.read_page(after, 200)?;
        if page.segments.is_empty() {
            items.truncate(MAX_RETRY_TARGETS);
            return Ok(items);
        }
        items.extend(page.segments);
        match page.next_after {
            Some(next) if (next as i128) > after as i128 => {
                after = next as i64;
            }
            _ => {
                items.truncate(MAX_RETRY_TARGETS);
                return Ok(items);
            }
        }
        if items.len() >= MAX_RETRY_TARGETS {
            items.truncate(MAX_RETRY_TARGETS);
            return Ok(items);
        }
    }
}

fn merge_state_locked(signal: &mut Signal, state: &Value) {
    if let Some(generation) = state.get("generation").and_then(Value::as_u64) {
        signal.generation = generation;
        signal.generation_known = true;
    }
    if let Some(durable) = state.get("durable_offset").and_then(Value::as_u64) {
        signal.durable_offset = signal.durable_offset.max(durable);
    }
    let active = state.get("active").and_then(Value::as_bool).unwrap_or(false);
    let sealed = state.get("sealed").and_then(Value::as_bool).unwrap_or(false);
    let capture_state = state.get("capture_state").and_then(Value::as_str);
    let final_sample = state.get("final_sample_count").and_then(Value::as_u64);
    if !active && (sealed || matches!(capture_state, Some("stopped" | "interrupted"))) {
        signal.ended = true;
        let target = final_sample.unwrap_or(signal.durable_offset);
        signal.end_offset = signal.end_offset.max(target);
        signal.end_state = Some(capture_state.unwrap_or("interrupted").to_owned());
    } else if active {
        signal.ended = false;
        signal.end_state = Some("recording".into());
    }
    // Reconciliation is not a hook delivery: it must not revive a terminal job every interval.
}

impl crate::service::SchedulerHooks for RecorderScheduler {
    fn audio_committed(&self, recording_id: &str, generation: u64, durable_offset: u64) {
        RecorderScheduler::audio_committed(self, recording_id, generation, durable_offset);
    }
    fn capture_ended(&self, recording_id: &str, generation: u64, end_offset: u64, state: &str) {
        RecorderScheduler::capture_ended(self, recording_id, generation, end_offset, state);
    }
    fn recovered(&self, recording_ids: Vec<String>) {
        RecorderScheduler::recovered(self, recording_ids);
    }
    fn cancel(&self, recording_id: &str) {
        RecorderScheduler::cancel(self, recording_id);
    }
}

impl SchedulerService for crate::service::RecorderService {
    fn get(&self, recording_id: &str) -> crate::Result<Value> {
        crate::service::RecorderService::get(self, recording_id)
    }
    fn list(&self, limit: usize) -> crate::Result<Vec<Value>> {
        crate::service::RecorderService::list(self, limit)
    }
    fn enumerate_recordings(&self, after: Option<&str>, limit: usize) -> crate::Result<Value> {
        crate::service::RecorderService::enumerate_recordings(self, after, limit)
    }
    fn publish_segment(&self, recording_id: &str, segment: &PublishedSegment) -> crate::Result<()> {
        crate::service::RecorderService::publish_segment(
            self,
            recording_id,
            Some(segment.segment_id),
            Some(segment.revision),
            Some(segment.start),
            Some(segment.end),
            &segment.status,
            &segment.text,
            Some(segment.generation),
        )
        .map(|_| ())
    }
    fn set_transcription_progress(&self, recording_id: &str, state: &str, progress: &Value) -> crate::Result<()> {
        crate::service::RecorderService::set_transcription_progress(self, recording_id, state, Some(progress))
            .map(|_| ())
    }
}

impl crate::host::HostScheduler for RecorderScheduler {
    fn attach(self: Arc<Self>, host: Arc<crate::host::RecorderHost>) -> crate::Result<()> {
        RecorderScheduler::attach(&self, host)
    }
    fn close(&self) -> futures::future::BoxFuture<'_, ()> {
        Box::pin(async move { RecorderScheduler::close(self).await })
    }
}

#[cfg(test)]
#[path = "scheduler_tests.rs"]
mod tests;
