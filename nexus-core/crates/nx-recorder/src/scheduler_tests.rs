use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures::stream::{self, BoxStream};
use nx_types::{
    CoreError, EventSink, Publish, TranscribeError, WindowKind, WindowLoader, WindowResult, WindowTranscriber,
};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::*;
use crate::host::{HostLimits, HostScheduler, RecorderHost};
use crate::segmenter::SegmenterConfig;
use crate::service::{ClientStreams, RecorderService, SchedulerHooks, ViewLookup};
use crate::store::RecorderStore;

const RATE: f64 = 16_000.0;

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn speech(samples: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples * 2);
    for index in 0..samples {
        let amplitude = if (index / 320) % 2 == 0 { 9_000.0 } else { 4_000.0 };
        let value = (amplitude * (index as f64 * 0.17).sin()) as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

fn silence(samples: usize) -> Vec<u8> {
    vec![0u8; samples * 2]
}

fn speech_seed(samples: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    let mut out = Vec::with_capacity(samples * 2);
    for index in 0..samples {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let jitter = ((state >> 33) as f64 / u32::MAX as f64) * 0.1;
        let amplitude = if (index / 320) % 2 == 0 { 9_000.0 } else { 4_000.0 };
        let value = (amplitude * (index as f64 * 0.17 + jitter).sin()) as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

fn small_config() -> SegmenterConfig {
    SegmenterConfig {
        frame_s: 0.02,
        silence_s: 0.1,
        window_s: 0.5,
        overlap_s: 0.1,
        preview_cadence_s: 0.1,
        noise_window_s: 0.2,
        calibration_s: 0.1,
        min_rms: 0.003,
        noise_ratio: 1.8,
    }
}

#[derive(Default)]
struct FakeClock(Mutex<f64>);

impl FakeClock {
    fn now(&self) -> f64 {
        *self.0.lock().unwrap()
    }
    fn advance(&self, seconds: f64) {
        *self.0.lock().unwrap() += seconds;
    }
}

/// Deterministic STT engine with optional gates and injected failures.
struct FakeVoice {
    calls: Mutex<Vec<f64>>,
    kinds: Mutex<Vec<WindowKind>>,
    mode: Mutex<String>,
    fail_remaining: AtomicUsize,
    readiness: Mutex<Option<String>>,
    downloading: Mutex<bool>,
    download_state: Mutex<Option<String>>,
    gate: Mutex<Option<Arc<Semaphore>>>,
    started: AtomicUsize,
}

impl FakeVoice {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::default(),
            kinds: Mutex::default(),
            mode: Mutex::new("ok".into()),
            fail_remaining: AtomicUsize::new(0),
            readiness: Mutex::new(None),
            downloading: Mutex::new(false),
            download_state: Mutex::new(None),
            gate: Mutex::default(),
            started: AtomicUsize::new(0),
        })
    }
    fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
    fn final_calls(&self) -> usize {
        self.kinds.lock().unwrap().iter().filter(|k| **k == WindowKind::Final).count()
    }
    fn hold(&self) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        *self.gate.lock().unwrap() = Some(gate.clone());
        gate
    }
    fn set_readiness(&self, code: Option<&str>) {
        *self.readiness.lock().unwrap() = code.map(str::to_owned);
    }
    fn set_downloading(&self, downloading: bool) {
        *self.downloading.lock().unwrap() = downloading;
    }
    fn set_fail(&self, count: usize, mode: &str) {
        *self.mode.lock().unwrap() = mode.into();
        self.fail_remaining.store(count, Ordering::SeqCst);
    }
}

fn number(value: f64) -> String {
    let text = format!("{value}");
    text
}

#[async_trait::async_trait]
impl WindowTranscriber for FakeVoice {
    async fn readiness(&self) -> Option<String> {
        self.readiness.lock().unwrap().clone()
    }
    fn download_state(&self) -> Option<String> {
        self.download_state.lock().unwrap().clone()
    }
    fn downloading(&self) -> bool {
        *self.downloading.lock().unwrap()
    }
    fn recorder_final_backlog(&self) -> usize {
        0
    }
    fn max_recorder_finals(&self) -> usize {
        8
    }
    async fn transcribe_window(
        &self,
        loader: WindowLoader,
        kind: WindowKind,
        generation: u64,
    ) -> Result<WindowResult, TranscribeError> {
        let audio = loader().await.map_err(TranscribeError::Load)?;
        let duration = (((audio.len().saturating_sub(44)) / 2) as f64 / RATE * 1000.0).round() / 1000.0;
        self.calls.lock().unwrap().push(duration);
        self.kinds.lock().unwrap().push(kind);
        self.started.fetch_add(1, Ordering::SeqCst);
        let gate = self.gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            let _ = gate.acquire().await;
        }
        if kind == WindowKind::Final && self.fail_remaining.load(Ordering::SeqCst) > 0 {
            self.fail_remaining.fetch_sub(1, Ordering::SeqCst);
            let mode = self.mode.lock().unwrap().clone();
            if mode == "backpressure" {
                return Err(TranscribeError::voice("recorder_backlog_full", "full"));
            }
            return Err(TranscribeError::voice("voice_failed", "injected engine failure"));
        }
        Ok(WindowResult {
            text: format!("text {}", number(duration)),
            duration_s: duration,
            elapsed_s: 0.0,
            generation,
            kind,
        })
    }
}

#[derive(Default)]
struct FakeStreams;

impl ClientStreams for FakeStreams {
    fn has_stream(&self, _stream_id: &str) -> bool {
        true
    }
    fn view_for(&self, _stream_id: &str) -> ViewLookup {
        ViewLookup::Client("tui".into())
    }
}

/// Stores published events for assertions.
#[derive(Default)]
struct FakeBus {
    events: Mutex<Vec<(String, Value, bool)>>,
}

impl EventSink for FakeBus {
    fn publish(&self, kind: &str, data: Value, to: Publish) -> Result<Value, CoreError> {
        self.events.lock().unwrap().push((kind.to_owned(), data, to.durable));
        Ok(json!({}))
    }
    fn deliver_stored(&self, _event: Value) {}
    fn subscribe(&self) -> BoxStream<'static, Value> {
        futures::StreamExt::boxed(stream::empty::<Value>())
    }
    fn observe(&self, _observer: nx_types::Observer) {}
}

impl FakeBus {
    fn of(&self, kind: &str) -> Vec<Value> {
        self.events.lock().unwrap().iter().filter(|(k, _, _)| k == kind).map(|(_, data, _)| data.clone()).collect()
    }
}

struct HookSlot(OnceLock<Arc<RecorderScheduler>>);

impl SchedulerHooks for HookSlot {
    fn audio_committed(&self, recording_id: &str, generation: u64, durable_offset: u64) {
        if let Some(scheduler) = self.0.get() {
            scheduler.audio_committed(recording_id, generation, durable_offset);
        }
    }
    fn capture_ended(&self, recording_id: &str, generation: u64, end_offset: u64, state: &str) {
        if let Some(scheduler) = self.0.get() {
            scheduler.capture_ended(recording_id, generation, end_offset, state);
        }
    }
    fn recovered(&self, recording_ids: Vec<String>) {
        if let Some(scheduler) = self.0.get() {
            scheduler.recovered(recording_ids);
        }
    }
    fn cancel(&self, recording_id: &str) {
        if let Some(scheduler) = self.0.get() {
            scheduler.cancel(recording_id);
        }
    }
}

struct Harness {
    _root: tempfile::TempDir,
    store: Arc<RecorderStore>,
    service: Arc<RecorderService>,
    scheduler: Arc<RecorderScheduler>,
    host: Arc<RecorderHost>,
    clock: Arc<FakeClock>,
    bus: Arc<FakeBus>,
    id: String,
    lease: String,
}

impl Harness {
    async fn start(voice: Arc<FakeVoice>, clock: Arc<FakeClock>, config: SegmenterConfig) -> Self {
        Self::start_with(voice, clock, config, None).await
    }

    async fn start_with(
        voice: Arc<FakeVoice>,
        clock: Arc<FakeClock>,
        config: SegmenterConfig,
        limits: Option<SchedulerLimits>,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(RecorderStore::new(root.path().join("recordings")));
        let bus = Arc::new(FakeBus::default());
        let slots = Arc::new(HookSlot(OnceLock::new()));
        let clock_fn: crate::scheduler::Clock = {
            let clock = clock.clone();
            Arc::new(move || clock.now())
        };
        let service = RecorderService::with_clocks(
            store.clone(),
            Some(bus.clone()),
            Some(Arc::new(FakeStreams)),
            Some(slots.clone()),
            clock_fn.clone(),
            Some(clock_fn.clone()),
        );
        let scheduler = RecorderScheduler::new(
            voice.clone(),
            service.clone(),
            store.clone(),
            Some(config),
            Some(clock_fn.clone()),
            limits,
        )
        .unwrap();
        slots.0.set(scheduler.clone()).ok();
        let host = RecorderHost::new(
            service.clone(),
            Some(scheduler.clone() as Arc<dyn HostScheduler>),
            HostLimits { sweep_interval: Duration::from_secs(60), ..HostLimits::default() },
        )
        .unwrap();
        host.start().unwrap();
        let recovery = "r".repeat(43);
        let created = host
            .call({
                let service = service.clone();
                let recovery = recovery.clone();
                move || service.create("s1", "tui", Some("key-1"), None, &recovery)
            })
            .await
            .unwrap()
            .unwrap();
        let id = created["id"].as_str().unwrap().to_owned();
        let lease = created["lease_token"].as_str().unwrap().to_owned();
        let harness = Self { _root: root, store, service, scheduler, host, clock, bus, id, lease };
        harness.settle().await;
        harness
    }

    async fn upload(&self, data: &[u8]) -> u64 {
        let mut offset = 0u64;
        for (sequence, chunk) in data.chunks(64_000).enumerate() {
            let sequence = sequence as u64;
            let digest = sha256_hex(chunk);
            self.host
                .call({
                    let service = self.service.clone();
                    let id = self.id.clone();
                    let lease = self.lease.clone();
                    let chunk = chunk.to_vec();
                    move || service.put_chunk(&id, Some(sequence), Some(offset), &chunk, &digest, &lease, None, None)
                })
                .await
                .unwrap()
                .unwrap();
            offset += (chunk.len() / 2) as u64;
        }
        offset
    }

    async fn stop(&self, final_samples: Option<u64>) {
        self.host
            .call({
                let service = self.service.clone();
                let id = self.id.clone();
                let lease = self.lease.clone();
                move || service.stop(&id, &lease, final_samples, None, None)
            })
            .await
            .unwrap()
            .unwrap();
    }

    async fn delete(&self) {
        self.host
            .call({
                let service = self.service.clone();
                let id = self.id.clone();
                move || service.delete(&id)
            })
            .await
            .unwrap()
            .unwrap();
    }

    async fn settle(&self) {
        for _ in 0..20 {
            self.scheduler.wake();
            tokio::task::yield_now().await;
        }
    }

    async fn wait(&self, predicate: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if predicate() {
                return;
            }
            self.scheduler.wake();
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("condition did not settle; snapshot={:?}", self.snapshot());
    }

    async fn wait_state(&self, state: &str) -> Value {
        self.wait(|| self.snapshot().and_then(|s| s["state"].as_str().map(|v| v == state)).unwrap_or(false)).await;
        self.snapshot().unwrap()
    }

    fn snapshot(&self) -> Option<Value> {
        self.scheduler.snapshot(&self.id)
    }

    fn log(&self) -> Arc<TranscriptLog> {
        let id = self.id.clone();
        let store = self.store.clone();
        Arc::new(TranscriptLog::with_provider(move || store.transcript_dir(&id), None))
    }

    fn segments(&self) -> Vec<Value> {
        let log = self.log();
        let mut items = Vec::new();
        let mut after: i64 = -1;
        loop {
            let page = log.read_page(after, 200).unwrap();
            if page.segments.is_empty() {
                break;
            }
            items.extend(page.segments);
            match page.next_after {
                Some(next) if next as i64 > after => after = next as i64,
                _ => break,
            }
        }
        items
    }

    async fn close(self) {
        self.host.close().await;
        self.scheduler.close().await;
    }
}

fn clock() -> Arc<FakeClock> {
    Arc::new(FakeClock(Mutex::new(1_000.0)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_segment_is_durable_then_final_and_stop_completes() {
    let voice = FakeVoice::new();
    let gate = voice.hold();
    let harness = Harness::start(voice.clone(), clock(), small_config()).await;
    let mut data = speech(9_600);
    data.extend(silence(3_200));
    data.extend(speech_seed(9_600, 8));
    data.extend(silence(3_200));
    harness.upload(&data).await;
    harness.stop(Some(data.len() as u64 / 2)).await;
    // Stop has returned. A closed segment is pending on disk.
    harness.wait(|| harness.snapshot().and_then(|s| s["pending_finals"].as_u64()).unwrap_or(0) > 0).await;
    let pending: Vec<Value> = harness.segments().into_iter().filter(|s| s["status"] == "pending").collect();
    assert!(!pending.is_empty());
    gate.add_permits(100);
    harness.wait_state("complete").await;
    let items = harness.segments();
    assert!(!items.is_empty());
    assert!(items.iter().all(|i| i["status"] == "final" || i["status"] == "skipped"));
    let raw = std::fs::read_to_string(harness.store.transcript_dir(&harness.id).unwrap().join("log.jsonl")).unwrap();
    // Provisional text never reached disk; final text did.
    assert!(!raw.contains("\"provisional\""));
    assert!(raw.contains("\"status\":\"final\""));
    let events = harness.bus.of("recorder.segment");
    assert!(!events.is_empty());
    assert!(harness.bus.events.lock().unwrap().iter().all(|(k, _, durable)| k != "recorder.segment" || !durable));
    // A valid stop retry re-signals capture_ended and must not duplicate durable records.
    let before = harness.segments();
    harness.stop(Some(data.len() as u64 / 2)).await;
    harness.settle().await;
    // The retry is worked through again, so the state may pass `catching_up` first.
    harness.wait_state("complete").await;
    assert_eq!(harness.segments(), before);
    harness.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engine_retry_backoff_and_terminal_failure_keep_paging() {
    // An always-failing engine retries with backoff and ends as a terminal error, keeping paging alive.
    let voice = FakeVoice::new();
    voice.set_fail(100, "fail");
    let limits = SchedulerLimits { backoff: vec![0.0, 0.0, 0.0], ..SchedulerLimits::default() };
    let harness = Harness::start_with(voice.clone(), clock(), small_config(), Some(limits)).await;
    harness.upload(&speech(9_600)).await;
    harness.stop(Some(9_600)).await;
    let snapshot = harness.wait_state("failed").await;
    assert_eq!(snapshot["reason"], "transcript_failed");
    let segments = harness.segments();
    assert!(!segments.is_empty());
    assert_eq!(snapshot["counts"]["error"], segments.len() as u64);
    assert_eq!(snapshot["counts"]["final"], 0);
    assert_eq!(voice.final_calls(), MAX_ATTEMPTS as usize * segments.len());
    assert!(segments.iter().all(|s| s["status"] == "error" && s["attempt"] == MAX_ATTEMPTS));
    harness.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engine_retry_backoff_keeps_paging() {
    // One failed final becomes an error revision and is retried to a final.
    let voice = FakeVoice::new();
    voice.set_fail(1, "fail");
    let limits = SchedulerLimits { backoff: vec![0.0, 0.0, 0.0], ..SchedulerLimits::default() };
    let harness = Harness::start_with(voice.clone(), clock(), small_config(), Some(limits)).await;
    harness.upload(&speech(9_600)).await;
    harness.stop(Some(9_600)).await;
    let snapshot = harness.wait_state("complete").await;
    assert_eq!(snapshot["counts"]["error"], 0);
    let history = harness.log().replay(Hint::Full).unwrap().0.history_documents().unwrap();
    let statuses: Vec<&str> = history.iter().filter_map(|d| d["status"].as_str()).collect();
    assert_eq!(statuses[0], "error");
    assert_eq!(history[0]["attempt"], 1);
    assert_eq!(*statuses.last().unwrap(), "final");
    harness.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backpressure_does_not_consume_an_attempt() {
    let voice = FakeVoice::new();
    voice.set_fail(2, "backpressure");
    let limits = SchedulerLimits { retry_soon: 0.0, ..SchedulerLimits::default() };
    let harness = Harness::start_with(voice.clone(), clock(), small_config(), Some(limits)).await;
    harness.upload(&speech(9_600)).await;
    harness.stop(Some(9_600)).await;
    let snapshot = harness.wait_state("complete").await;
    assert!(snapshot["counts"]["final"].as_u64().unwrap() >= 1);
    let segments = harness.segments();
    assert!(segments.iter().all(|s| s["attempt"] == 1 && s["status"] == "final"));
    harness.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unavailable_model_never_downloads_and_drains_after_recovery() {
    let voice = FakeVoice::new();
    voice.set_readiness(Some("voice_model_not_cached"));
    let harness = Harness::start(voice.clone(), clock(), small_config()).await;
    harness.upload(&speech(9_600)).await;
    let snapshot = harness.wait_state("unavailable").await;
    assert_eq!(snapshot["reason"], "model_not_cached");
    assert_eq!(voice.calls(), 0);
    harness.stop(Some(9_600)).await;
    voice.set_readiness(None);
    harness.clock.advance(31.0);
    harness.settle().await;
    harness.wait_state("complete").await;
    assert!(voice.final_calls() >= 1);
    harness.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_download_parks_without_inference_then_recovers() {
    let voice = FakeVoice::new();
    voice.set_downloading(true);
    let harness = Harness::start(voice.clone(), clock(), small_config()).await;
    harness.upload(&speech(9_600)).await;
    let snapshot = harness.wait_state("preparing").await;
    assert_eq!(snapshot["state"], "preparing");
    assert_eq!(voice.calls(), 0);
    voice.set_downloading(false);
    harness.stop(Some(9_600)).await;
    harness.wait_state("complete").await;
    assert!(voice.calls() > 0);
    harness.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_during_final_never_recreates_or_publishes() {
    let voice = FakeVoice::new();
    let gate = voice.hold();
    let harness = Harness::start(voice.clone(), clock(), small_config()).await;
    harness.upload(&speech(9_600)).await;
    harness.stop(Some(9_600)).await;
    harness.wait(|| harness.snapshot().and_then(|s| s["outstanding_finals"].as_u64()).unwrap_or(0) > 0).await;
    harness.delete().await;
    gate.add_permits(10);
    harness.settle().await;
    harness.settle().await;
    let dir = harness.store.transcript_dir(&harness.id);
    assert!(dir.is_err(), "deleted recording must not be recreated");
    let finals: Vec<_> =
        harness.bus.of("recorder.segment").into_iter().filter(|e| e["data"]["status"] == "final").collect();
    assert!(finals.is_empty());
    harness.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_resumes_from_log_without_duplicates() {
    let voice = FakeVoice::new();
    let clock = clock();
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(RecorderStore::new(root.path().join("recordings")));
    let slots = Arc::new(HookSlot(OnceLock::new()));
    let clock_fn: crate::scheduler::Clock = {
        let clock = clock.clone();
        Arc::new(move || clock.now())
    };
    let service = RecorderService::with_clocks(
        store.clone(),
        None,
        Some(Arc::new(FakeStreams)),
        Some(slots.clone()),
        clock_fn.clone(),
        Some(clock_fn.clone()),
    );
    let scheduler = RecorderScheduler::new(
        voice.clone(),
        service.clone(),
        store.clone(),
        Some(small_config()),
        Some(clock_fn.clone()),
        None,
    )
    .unwrap();
    slots.0.set(scheduler.clone()).ok();
    let host = RecorderHost::new(
        service.clone(),
        Some(scheduler.clone() as Arc<dyn HostScheduler>),
        HostLimits { sweep_interval: Duration::from_secs(60), ..HostLimits::default() },
    )
    .unwrap();
    host.start().unwrap();
    let recovery = "r".repeat(43);
    let created = host
        .call({
            let service = service.clone();
            let recovery = recovery.clone();
            move || service.create("s1", "tui", Some("key"), None, &recovery)
        })
        .await
        .unwrap()
        .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let lease = created["lease_token"].as_str().unwrap().to_owned();
    let data = speech(9_600);
    let digest = sha256_hex(&data);
    host.call({
        let service = service.clone();
        let id = id.clone();
        let lease = lease.clone();
        let data = data.clone();
        move || service.put_chunk(&id, Some(0), Some(0), &data, &digest, &lease, None, None)
    })
    .await
    .unwrap()
    .unwrap();
    host.call({
        let service = service.clone();
        let id = id.clone();
        let lease = lease.clone();
        move || service.stop(&id, &lease, Some(9_600), None, None)
    })
    .await
    .unwrap()
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !scheduler.snapshot(&id).and_then(|s| s["state"].as_str().map(|v| v == "complete")).unwrap_or(false) {
        assert!(Instant::now() < deadline, "first run did not complete");
        scheduler.wake();
        tokio::task::yield_now().await;
    }
    scheduler.close().await;
    host.close().await;
    let log = TranscriptLog::with_provider(
        {
            let store = store.clone();
            let id = id.clone();
            move || store.transcript_dir(&id)
        },
        None,
    );
    let before = log.read_page(-1, 200).unwrap().segments;
    assert!(!before.is_empty());
    // A second scheduler over the same store reads the durable log and adds nothing.
    let slots = Arc::new(HookSlot(OnceLock::new()));
    let clock_fn: crate::scheduler::Clock = {
        let clock = clock.clone();
        Arc::new(move || clock.now())
    };
    let service = RecorderService::with_clocks(
        store.clone(),
        None,
        Some(Arc::new(FakeStreams)),
        Some(slots.clone()),
        clock_fn.clone(),
        Some(clock_fn.clone()),
    );
    let scheduler2 = RecorderScheduler::new(
        voice.clone(),
        service.clone(),
        store.clone(),
        Some(small_config()),
        Some(clock_fn.clone()),
        None,
    )
    .unwrap();
    slots.0.set(scheduler2.clone()).ok();
    let host2 = RecorderHost::new(
        service.clone(),
        Some(scheduler2.clone() as Arc<dyn HostScheduler>),
        HostLimits { sweep_interval: Duration::from_secs(60), ..HostLimits::default() },
    )
    .unwrap();
    host2.start().unwrap();
    for _ in 0..60 {
        scheduler2.wake();
        tokio::task::yield_now().await;
    }
    scheduler2.recovered([id.clone()]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !scheduler2.snapshot(&id).and_then(|s| s["state"].as_str().map(|v| v == "complete")).unwrap_or(false) {
        assert!(Instant::now() < deadline, "second run did not settle");
        scheduler2.wake();
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let page = log.read_page(-1, 200).unwrap();
    assert_eq!(page.segments, before);
    assert!(page.segments.iter().all(|s| s["status"] == "final" || s["status"] == "skipped"));
    scheduler2.close().await;
    host2.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_retry_creates_a_new_revision_and_empty_scope_accepts_zero() {
    let voice = FakeVoice::new();
    voice.set_fail(100, "fail");
    let limits = SchedulerLimits { backoff: vec![0.0, 0.0, 0.0], ..SchedulerLimits::default() };
    let harness = Harness::start_with(voice.clone(), clock(), small_config(), Some(limits)).await;
    harness.upload(&speech(9_600)).await;
    harness.stop(Some(9_600)).await;
    harness.wait_state("failed").await;
    let before = harness.segments()[0]["revision"].as_u64().unwrap();
    let accepted = harness.scheduler.retry(&harness.id, RetryScope::Explicit(vec![])).await.unwrap();
    assert_eq!(accepted["accepted"], 0);
    assert_eq!(harness.snapshot().unwrap()["retry_pass"], false);
    voice.set_fail(0, "ok");
    let accepted = harness.scheduler.retry(&harness.id, RetryScope::Failed).await.unwrap();
    assert!(accepted["accepted"].as_u64().unwrap() >= 1);
    harness.wait_state("complete").await;
    let segment = &harness.segments()[0];
    assert!(segment["revision"].as_u64().unwrap() > before);
    assert_eq!(segment["status"], "final");
    harness.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_refused_while_capture_is_active() {
    let voice = FakeVoice::new();
    let harness = Harness::start(voice, clock(), small_config()).await;
    harness.upload(&speech(4_800)).await;
    harness.settle().await;
    let error = harness.scheduler.retry(&harness.id, RetryScope::Failed).await.unwrap_err();
    assert_eq!(error.code, "retry_while_active");
    harness.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_generation_is_ignored() {
    let voice = FakeVoice::new();
    let harness = Harness::start(voice, clock(), small_config()).await;
    harness.upload(&speech(4_800)).await;
    harness.wait_state("preparing").await;
    let offset = || harness.snapshot().and_then(|snapshot| snapshot["durable_offset"].as_u64());
    harness.wait(|| offset() == Some(4_800)).await; // the upload's own offset may still be on its way
    let before = 4_800;
    assert_eq!(offset(), Some(before));
    harness.scheduler.audio_committed(&harness.id, 99, before + 999_999);
    harness.settle().await;
    let snapshot = harness.snapshot().unwrap();
    assert_eq!(snapshot["durable_offset"].as_u64().unwrap(), before);
    assert_eq!(snapshot["generation"], 1);
    harness.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn active_set_and_snapshot_are_bounded() {
    let voice = FakeVoice::new();
    let harness = Harness::start(voice, clock(), small_config()).await;
    let mut data = speech(9_600);
    data.extend(silence(3_200));
    data.extend(speech(9_600));
    data.extend(silence(3_200));
    harness.upload(&data).await;
    harness.stop(Some(data.len() as u64 / 2)).await;
    harness.wait_state("complete").await;
    let snapshot = harness.snapshot().unwrap();
    assert!(snapshot["active_segments"].as_u64().unwrap() <= 512);
    let keys: Vec<&String> = snapshot.as_object().unwrap().keys().collect();
    assert_eq!(keys.first().map(|k| k.as_str()), Some("id"));
    harness.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scheduler_close_leaves_no_jobs_or_writes() {
    let voice = FakeVoice::new();
    let harness = Harness::start(voice, clock(), small_config()).await;
    harness.scheduler.close().await;
    assert!(harness.scheduler.snapshot(&harness.id).is_none());
    assert!(harness.scheduler.retry(&harness.id, RetryScope::Failed).await.is_err());
    harness.host.close().await;
}
