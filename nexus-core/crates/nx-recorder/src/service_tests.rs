use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
struct FakeBus {
    events: Mutex<Vec<(String, Value, bool)>>,
    fail: AtomicBool,
}
impl EventSink for FakeBus {
    fn publish(&self, kind: &str, data: Value, to: Publish) -> std::result::Result<Value, nx_types::CoreError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(nx_types::CoreError::Internal("the bus is down".into()));
        }
        self.events.lock().unwrap().push((kind.to_owned(), data, to.durable));
        Ok(json!({"seq": self.events.lock().unwrap().len()}))
    }
    fn deliver_stored(&self, _event: Value) {}
    fn subscribe(&self) -> futures::stream::BoxStream<'static, Value> {
        Box::pin(futures::stream::empty())
    }
    fn observe(&self, _observer: nx_types::Observer) {}
}

struct FakeStreams {
    connected: Mutex<HashSet<String>>,
    views: Mutex<HashMap<String, Option<String>>>,
    detach: Mutex<Option<DetachObserver>>,
}
type DetachObserver = Arc<dyn Fn(&str) -> bool + Send + Sync>;

impl FakeStreams {
    fn new() -> Arc<Self> {
        Arc::new(Self { connected: Mutex::default(), views: Mutex::default(), detach: Mutex::default() })
    }
    fn connect(&self, id: &str, client: Option<&str>) {
        self.connected.lock().unwrap().insert(id.to_owned());
        self.views.lock().unwrap().insert(id.to_owned(), client.map(str::to_owned));
    }
}
impl ClientStreams for FakeStreams {
    fn has_stream(&self, stream_id: &str) -> bool {
        self.connected.lock().unwrap().contains(stream_id)
    }
    fn view_for(&self, stream_id: &str) -> ViewLookup {
        match self.views.lock().unwrap().get(stream_id) {
            None => ViewLookup::Missing,
            Some(None) => ViewLookup::Missing,
            Some(Some(client)) => ViewLookup::Client(client.clone()),
        }
    }
    fn on_detach(&self, observer: Arc<dyn Fn(&str) -> bool + Send + Sync>) {
        *self.detach.lock().unwrap() = Some(observer);
    }
}

#[derive(Default)]
struct FakeScheduler {
    calls: Mutex<Vec<String>>,
    fail: AtomicBool,
}
impl SchedulerHooks for FakeScheduler {
    fn audio_committed(&self, id: &str, generation: u64, offset: u64) {
        if self.fail.load(Ordering::SeqCst) {
            panic!("scheduler hook failed");
        }
        self.calls.lock().unwrap().push(format!("audio:{id}:{generation}:{offset}"));
    }
    fn capture_ended(&self, id: &str, generation: u64, end: u64, state: &str) {
        if self.fail.load(Ordering::SeqCst) {
            panic!("scheduler hook failed");
        }
        self.calls.lock().unwrap().push(format!("ended:{id}:{generation}:{end}:{state}"));
    }
    fn recovered(&self, ids: Vec<String>) {
        if self.fail.load(Ordering::SeqCst) {
            panic!("scheduler hook failed");
        }
        self.calls.lock().unwrap().push(format!("recovered:{ids:?}"));
    }
    fn cancel(&self, id: &str) {
        if self.fail.load(Ordering::SeqCst) {
            panic!("scheduler hook failed");
        }
        self.calls.lock().unwrap().push(format!("cancel:{id}"));
    }
}

type ClockCell = Arc<Mutex<f64>>;

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    _clock: ClockCell,
    mono: ClockCell,
    bus: Arc<FakeBus>,
    streams: Arc<FakeStreams>,
    scheduler: Arc<FakeScheduler>,
    service: Arc<RecorderService>,
}

fn fixture() -> Fixture {
    fixture_with_stream(true)
}
fn fixture_with_stream(with_stream: bool) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("recordings");
    let clock: ClockCell = Arc::new(Mutex::new(1_700_000_000.0));
    let mono: ClockCell = Arc::new(Mutex::new(100.0));
    let bus = Arc::new(FakeBus::default());
    let streams = FakeStreams::new();
    if with_stream {
        streams.connect("stream-1", Some("client-a"));
        streams.connect("stream-2", Some("client-b"));
    }
    let scheduler = Arc::new(FakeScheduler::default());
    let c = clock.clone();
    let m = mono.clone();
    let service = RecorderService::with_clocks(
        Arc::new(RecorderStore::new(&root)),
        Some(bus.clone()),
        Some(streams.clone()),
        Some(scheduler.clone()),
        Arc::new(move || *c.lock().unwrap()),
        Some(Arc::new(move || *m.lock().unwrap())),
    );
    Fixture { _tmp: tmp, root, _clock: clock, mono, bus, streams, scheduler, service }
}

const TOKEN: &str = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG"; // 43 printable characters

impl Fixture {
    fn create(&self, key: &str) -> Value {
        self.service.create("stream-1", "client-a", Some(key), Some("T"), TOKEN).unwrap()
    }
    fn advance(&self, seconds: f64) {
        *self.mono.lock().unwrap() += seconds;
    }
}

#[test]
fn create_is_single_active_idempotent_and_hides_secrets() {
    let f = fixture();
    let created = f.create("key-1");
    assert_eq!(created["capture_state"], "recording");
    assert_eq!(created["active"], true);
    assert_eq!(created["recovery"], "client");
    assert_eq!(created["recovery_token"], Value::Null);
    assert_eq!(created["idempotent"], false);
    assert!(created["lease_token"].is_string());
    assert_eq!(created["owner"], json!({"client_id": "client-a"}));
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["replay_state"], "active");
    let replayed = f.create("key-1");
    assert_eq!(replayed["id"], id);
    assert_eq!(replayed["idempotent"], true);
    assert_eq!(replayed["tokens_reissued"], true);
    assert_eq!(replayed["lease_token"], created["lease_token"]);

    let err = f.service.create("stream-2", "client-b", Some("key-2"), None, TOKEN).unwrap_err();
    assert_eq!((err.code.as_str(), err.status), (RECORDER_BUSY, Some(409)));
    assert_eq!(
        f.service.create("stream-1", "client-a", Some("key-1"), Some("other"), TOKEN).unwrap_err().code,
        IDEMPOTENCY_CONFLICT
    );
    assert_eq!(
        f.service.create("stream-1", "client-a", Some("key-1"), Some("T"), "x").unwrap_err().code,
        RECOVERY_REQUIRED
    );
    // The state event holds no token or stream id.
    let events = f.bus.events.lock().unwrap();
    let (kind, data, durable) = events.last().unwrap();
    assert_eq!((kind.as_str(), *durable), ("recorder.state", true));
    let text = data.to_string();
    assert!(!text.contains(&created["lease_token"].as_str().unwrap().to_owned()));
    assert!(!text.contains("stream-1"));
    assert!(!text.contains(TOKEN));
    drop(events);
    // Sidecar holds hashes only.
    let raw = std::fs::read_to_string(f.root.join(&id).join("lease.json")).unwrap();
    assert!(!raw.contains("stream-1"));
    assert!(!raw.contains(TOKEN));
}

#[test]
fn stop_heartbeat_chunks_and_race_are_owner_and_lease_checked() {
    let f = fixture();
    let created = f.create("k");
    let id = created["id"].as_str().unwrap().to_owned();
    let lease = created["lease_token"].as_str().unwrap().to_owned();
    let body: Vec<u8> = vec![1, 2, 3, 4];
    let sha = fsx::sha256_hex(&body);
    let err = f
        .service
        .put_chunk(&id, Some(0), Some(0), &body, &sha, "wrong-lease-wrong-lease", Some("stream-1"), Some("client-a"))
        .unwrap_err();
    assert_eq!((err.code.as_str(), err.status), (INVALID_LEASE, Some(403)));
    let chunk =
        f.service.put_chunk(&id, Some(0), Some(0), &body, &sha, &lease, Some("stream-1"), Some("client-a")).unwrap();
    assert_eq!(chunk["chunk"]["durable_offset"], 2);
    assert_eq!(chunk["recording"]["durable_offset"], 2);
    assert_eq!(f.scheduler.calls.lock().unwrap().last().unwrap(), &format!("audio:{id}:1:2"));
    assert_eq!(f.service.heartbeat(&id, &lease, Some("stream-1"), Some("client-a")).unwrap()["active"], true);
    let stopped = f.service.stop(&id, &lease, Some(10), Some("stream-1"), Some("client-a")).unwrap();
    assert_eq!(stopped["capture_state"], "stopped");
    assert_eq!(stopped["sealed"], true);
    // Idempotent stop with the same lease and count; conflicting count rejected.
    assert_eq!(f.service.stop(&id, &lease, Some(10), None, None).unwrap()["sealed"], true);
    assert_eq!(f.service.stop(&id, &lease, Some(12), None, None).unwrap_err().code, "final_count_conflict");
    assert_eq!(f.service.stop(&id, "another-lease-0123456789", None, None, None).unwrap_err().code, INVALID_LEASE);
    // A committed retry after stop still answers idempotently; new audio is sealed.
    assert_eq!(
        f.service.put_chunk(&id, Some(0), Some(0), &body, &sha, &lease, None, None).unwrap()["chunk"]["duplicate"],
        true
    );
    let more: Vec<u8> = vec![5, 6];
    assert_eq!(
        f.service
            .put_chunk(&id, Some(1), Some(2), &more, &fsx::sha256_hex(&more), &lease, None, None)
            .unwrap_err()
            .code,
        "recording_sealed"
    );
    assert!(f.scheduler.calls.lock().unwrap().iter().any(|c| c.starts_with(&format!("ended:{id}:1:10:stopped"))));
}

#[test]
fn lease_expiry_detach_grace_rebind_and_recovery() {
    let f = fixture();
    let created = f.create("k");
    let id = created["id"].as_str().unwrap().to_owned();
    let lease = created["lease_token"].as_str().unwrap().to_owned();
    // Detach: active stream gets a grace period.
    let streams = f.streams.clone();
    let observer = streams.detach.lock().unwrap().clone().unwrap();
    assert!(observer("stream-1"));
    assert_eq!(f.service.heartbeat(&id, &lease, None, None).unwrap_err().code, STREAM_DETACHED);
    f.advance(10.0);
    f.streams.connect("stream-3", Some("client-a"));
    let rebound = f.service.rebind(&id, &lease, "stream-3", "client-a").unwrap();
    assert_eq!(rebound["active"], true);
    assert_eq!(rebound["stream_detached"], false);
    // Without a rebind the grace period expires.
    assert!(observer("stream-3"));
    f.advance(21.0);
    let expired = f.service.get(&id).unwrap();
    assert_eq!(expired["capture_state"], "interrupted");
    assert_eq!(expired["active"], false);
    assert_eq!(f.service.heartbeat(&id, &lease, None, None).unwrap_err().code, LEASE_EXPIRED);
    let err =
        f.service.put_chunk(&id, Some(0), Some(0), &[1, 2], &fsx::sha256_hex(&[1, 2]), &lease, None, None).unwrap_err();
    assert_eq!(err.code, LEASE_EXPIRED);
    // Recovery needs the client capability and a seal first.
    assert_eq!(
        f.service
            .recover_upload(&id, Some(0), Some(0), &[1, 2], &fsx::sha256_hex(&[1, 2]), TOKEN, "client-a", None)
            .unwrap_err()
            .code,
        RECOVERY_NOT_SEALED
    );
    assert_eq!(
        f.service
            .recover_upload(
                &id,
                Some(0),
                Some(0),
                &[1, 2],
                &fsx::sha256_hex(&[1, 2]),
                "wrong-token-wrong-token",
                "client-a",
                None
            )
            .unwrap_err()
            .code,
        INVALID_LEASE
    );
    let sealed = f.service.recover_stop(&id, TOKEN, "client-a", Some(1), None).unwrap();
    assert_eq!(sealed["sealed"], true);
    let uploaded = f
        .service
        .recover_upload(&id, Some(0), Some(0), &[1, 2], &fsx::sha256_hex(&[1, 2]), TOKEN, "client-a", None)
        .unwrap();
    assert_eq!(uploaded["chunk"]["durable_offset"], 1);
    assert_eq!(uploaded["recording"]["complete"], true);
    assert_eq!(f.service.recover_stop(&id, TOKEN, "client-b", None, None).unwrap_err().code, NOT_OWNER);
}

#[test]
fn create_replay_after_stop_and_restart_without_sidecar() {
    let f = fixture();
    let created = f.create("k");
    let id = created["id"].as_str().unwrap().to_owned();
    let lease = created["lease_token"].as_str().unwrap().to_owned();
    f.service.stop(&id, &lease, None, None, None).unwrap();
    let replay = f.service.resume("client-a", "k", TOKEN, Some("T")).unwrap();
    assert_eq!(replay["id"], id);
    assert_eq!(replay["lease_token"], Value::Null);
    assert_eq!(replay["recovery_token"], Value::Null);
    assert_eq!(replay["idempotent"], true);
    assert_eq!(replay["tokens_reissued"], false);
    assert_eq!(replay["recoverable"], false);
    // A different recovery capability is refused.
    assert_eq!(
        f.service
            .resume("client-a", "k", "another-capability-0123456789012345678901234567890", Some("T"))
            .unwrap_err()
            .code,
        IDEMPOTENCY_CONFLICT
    );

    // Simulate a crash after store.create before the sidecar was written: drop sidecar file.
    let g = fixture();
    let sidecar = g.root.join(&id).join("lease.json");
    let created2 = g.create("k2");
    let id2 = created2["id"].as_str().unwrap().to_owned();
    std::fs::remove_file(g.root.join(&id2).join("lease.json")).ok();
    let _ = sidecar;
    // A new service instance sees the interrupted recording and resumes by key.
    let service2 = RecorderService::with_clocks(
        Arc::new(RecorderStore::new(&g.root)),
        None,
        None,
        None,
        Arc::new(|| 0.0),
        Some(Arc::new(|| 0.0)),
    );
    let resumed = service2.resume("client-a", "k2", TOKEN, Some("T")).unwrap();
    assert_eq!(resumed["id"], id2);
    assert_eq!(resumed["capture_state"], "interrupted");
    assert_eq!(resumed["recoverable"], true);
    assert!(service2.startup().is_ok());
}

#[test]
fn resume_never_creates_and_withdraws_bounded_unknown_keys() {
    let f = fixture();
    let err = f.service.resume("client-a", "unknown", TOKEN, None).unwrap_err();
    assert_eq!((err.code.as_str(), err.status), (CREATE_NOT_FOUND, Some(404)));
    let err = f.service.create("stream-1", "client-a", Some("unknown"), None, TOKEN).unwrap_err();
    assert_eq!((err.code.as_str(), err.status), (CREATE_WITHDRAWN, Some(409)));
    assert!(f.service.list(50).unwrap().is_empty());
}

#[test]
fn bus_failure_keeps_mutations_and_retries_the_outbox() {
    let f = fixture();
    f.bus.fail.store(true, Ordering::SeqCst);
    let created = f.create("k");
    let id = created["id"].as_str().unwrap().to_owned();
    let lease = created["lease_token"].as_str().unwrap().to_owned();
    assert_eq!(created["active"], true);
    let sidecar: Value =
        serde_json::from_str(&std::fs::read_to_string(f.root.join(&id).join("lease.json")).unwrap()).unwrap();
    assert!(sidecar["pending_event"].is_object());
    f.bus.fail.store(false, Ordering::SeqCst);
    f.advance(1.0);
    f.service.sweep().unwrap();
    let events = f.bus.events.lock().unwrap();
    assert!(events.iter().any(|(k, d, _)| k == "recorder.state" && d["id"] == id && d["reason"] == "created"));
    drop(events);
    let sidecar: Value =
        serde_json::from_str(&std::fs::read_to_string(f.root.join(&id).join("lease.json")).unwrap()).unwrap();
    assert!(sidecar["pending_event"].is_null());
    // Delete is not failed by a bus outage and publishes after retry.
    f.service.stop(&id, &lease, None, None, None).unwrap();
    f.bus.fail.store(true, Ordering::SeqCst);
    assert!(f.service.delete(&id).unwrap());
    assert!(f.root.join(".outbox").join(format!("{id}.json")).exists());
    f.bus.fail.store(false, Ordering::SeqCst);
    f.service.sweep().unwrap();
    let events = f.bus.events.lock().unwrap();
    assert!(events.iter().any(|(k, d, _)| k == "recorder.deleted" && d["id"] == id));
    assert!(!f.root.join(".outbox").join(format!("{id}.json")).exists());
}

#[test]
fn stop_intent_survives_a_crash_before_seal_and_blocks_unauthenticated_stop() {
    let f = fixture();
    let created = f.create("k");
    let id = created["id"].as_str().unwrap().to_owned();
    let lease = created["lease_token"].as_str().unwrap().to_owned();
    // A second service sharing the directory simulates a restart after the stop intent was written.
    let service2 = RecorderService::with_clocks(
        Arc::new(RecorderStore::new(&f.root)),
        None,
        None,
        None,
        Arc::new(|| 0.0),
        Some(Arc::new(|| 0.0)),
    );
    // Record the intent as if a crash happened right after the sidecar write.
    let mut record = Lease::new(&id, 1, "client-a", None);
    record.stop_sha256 = Some(hash_token(&lease));
    record.stop_final_sample_count = Some(0);
    record.recovery_hash = Some(hash_token(TOKEN));
    f.service.write_sidecar(&record).unwrap();
    let stopped = service2.stop(&id, &lease, Some(0), None, None).unwrap();
    assert_eq!(stopped["sealed"], true);
    assert_eq!(stopped["capture_state"], "stopped");
    assert_eq!(service2.stop(&id, &lease, Some(5), None, None).unwrap_err().code, "final_count_conflict");
}

#[test]
fn state_events_are_coalesced_and_pending_flush_later() {
    let f = fixture();
    let created = f.create("k");
    let id = created["id"].as_str().unwrap().to_owned();
    let lease = created["lease_token"].as_str().unwrap().to_owned();
    let before = f.bus.events.lock().unwrap().len();
    f.service.set_transcription_state(&id, "live").unwrap();
    let after_forced = f.bus.events.lock().unwrap().len();
    assert_eq!(after_forced, before + 1);
    // A chunk inside the 0.5 s window coalesces its state event.
    let body = [1, 2];
    f.service.put_chunk(&id, Some(0), Some(0), &body, &fsx::sha256_hex(&body), &lease, None, None).unwrap();
    assert_eq!(f.bus.events.lock().unwrap().len(), after_forced);
    f.advance(0.6);
    f.service.sweep().unwrap();
    let events = f.bus.events.lock().unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.1["reason"], "chunk");
    assert_eq!(last.1["transcription_state"], "live");
    drop(events);
    // Public progress is bounded and text-free.
    assert_eq!(
        f.service
            .set_transcription_progress(&id, "live", Some(&json!({"processed_through": 5, "reason": "ok"})))
            .unwrap()["transcription_progress"]["processed_through"],
        5
    );
    assert_eq!(
        f.service.set_transcription_progress(&id, "live", Some(&json!({"text": "secret"}))).unwrap_err().code,
        BAD_REQUEST
    );
    assert_eq!(f.service.set_transcription_state(&id, "bogus").unwrap_err().code, BAD_REQUEST);
}

#[test]
fn segment_events_are_revisioned_and_always_live_only() {
    let f = fixture();
    let created = f.create("k");
    let id = created["id"].as_str().unwrap().to_owned();
    let out = f
        .service
        .publish_segment(&id, Some(0), Some(1), Some(0), Some(100), "final", "hello", Some(1))
        .unwrap()
        .unwrap();
    assert_eq!(out["text"], "hello");
    assert!(
        f.service.publish_segment(&id, Some(0), Some(1), Some(0), Some(100), "final", "x", Some(9)).unwrap().is_none()
    );
    let events = f.bus.events.lock().unwrap();
    let (kind, data, durable) = events.last().unwrap();
    assert_eq!((kind.as_str(), *durable), ("recorder.segment", false));
    assert_eq!(data["text"], "hello");
    assert_eq!(
        f.service.publish_segment(&id, Some(0), Some(1), Some(100), Some(50), "final", "x", None).unwrap_err().code,
        BAD_REQUEST
    );
}

#[test]
fn scheduler_hooks_fire_only_after_commits_and_raising_never_fails() {
    let f = fixture();
    let created = f.create("k");
    let id = created["id"].as_str().unwrap().to_owned();
    let lease = created["lease_token"].as_str().unwrap().to_owned();
    f.scheduler.calls.lock().unwrap().clear();
    f.scheduler.fail.store(true, Ordering::SeqCst);
    let body = [1, 2];
    let out = f.service.put_chunk(&id, Some(0), Some(0), &body, &fsx::sha256_hex(&body), &lease, None, None).unwrap();
    assert_eq!(out["chunk"]["durable_offset"], 1);
    let stopped = f.service.stop(&id, &lease, None, None, None).unwrap();
    assert_eq!(stopped["sealed"], true);
    f.scheduler.fail.store(false, Ordering::SeqCst);
    assert_eq!(*f.scheduler.calls.lock().unwrap(), Vec::<String>::new());
}

#[test]
fn validate_ids_lists_enumerate_and_delete() {
    let f = fixture();
    assert_eq!(f.service.list(0).unwrap_err().code, BAD_REQUEST);
    assert_eq!(f.service.create("bad id", "client-a", None, None, TOKEN).unwrap_err().code, BAD_REQUEST);
    assert_eq!(f.service.enumerate_recordings(Some("nope"), 10).unwrap_err().code, BAD_REQUEST);
    let created = f.create("k");
    let id = created["id"].as_str().unwrap().to_owned();
    let page = f.service.enumerate_recordings(None, 10).unwrap();
    assert_eq!(page["recordings"][0]["id"], id);
    assert_eq!(page["next_after"], Value::Null);
    // Active capture cannot be deleted.
    assert_eq!(f.service.delete(&id).unwrap_err().code, RECORDING_ACTIVE);
    assert!(
        f.service
            .publish_segment(&id, Some(0), Some(1), Some(0), Some(100), "final", &"x".repeat(16_001), None)
            .unwrap_err()
            .code
            == BAD_REQUEST
    );
    let status = f.service.get("ffffffffffffffffffffffffffffffff").unwrap_err();
    assert_eq!(status.code, "recording_not_found");
}

#[test]
fn registry_identity_and_streams_are_authoritative() {
    let f = fixture_with_stream(false);
    let err = f.service.create("stream-1", "client-a", None, None, TOKEN).unwrap_err();
    assert_eq!(err.code, STREAM_CLOSED);
    f.streams.connect("stream-1", None);
    let err = f.service.create("stream-1", "client-a", None, None, TOKEN).unwrap_err();
    assert_eq!(err.code, STREAM_UNBOUND);
    f.streams.connect("stream-1", Some("client-a"));
    let err = f.service.create("stream-1", "client-b", None, None, TOKEN).unwrap_err();
    assert_eq!(err.code, CLIENT_MISMATCH);
    assert!(f.service.create("stream-1", "client-a", None, None, TOKEN).is_ok());
}

#[test]
fn withdraw_guard_is_bounded_and_fails_closed() {
    let f = fixture();
    for i in 0..MAX_WITHDRAWN_KEYS {
        let key = format!("missing-{i}");
        assert_eq!(f.service.resume("client-a", &key, TOKEN, None).unwrap_err().code, CREATE_NOT_FOUND);
    }
    let err = f.service.resume("client-a", "one-more", TOKEN, None).unwrap_err();
    assert_eq!((err.code.as_str(), err.status), (CREATE_GUARD_FULL, Some(503)));
    let err = f.service.create("stream-1", "client-a", Some("brand-new"), None, TOKEN).unwrap_err();
    assert_eq!(err.code, CREATE_GUARD_FULL);
}

fn transcription_events(bus: &FakeBus) -> Vec<Value> {
    let events = bus.events.lock().unwrap();
    events.iter().filter(|(_, d, _)| d["reason"] == "transcription").map(|(_, d, _)| d.clone()).collect()
}

fn stopped(f: &Fixture) -> String {
    let created = f.create("k");
    let id = created["id"].as_str().unwrap().to_owned();
    f.service.stop(&id, created["lease_token"].as_str().unwrap(), None, None, None).unwrap();
    id
}

#[test]
fn unchanged_transcription_progress_is_published_once() {
    let f = fixture();
    let id = stopped(&f);
    let progress = json!({"reason": "dependency_missing"});
    let report = |state: &str, progress: &Value| {
        f.advance(5.0);
        f.service.set_transcription_progress(&id, state, Some(progress)).unwrap()
    };
    let first = report("unavailable", &progress);
    let sidecar = f.root.join(&id).join("lease.json");
    std::fs::remove_file(&sidecar).unwrap();
    let second = report("unavailable", &progress);
    assert_eq!(second["revision"], first["revision"]);
    assert!(!sidecar.exists(), "an unchanged report writes nothing");
    assert_eq!(transcription_events(&f.bus).len(), 1);

    report("unavailable", &json!({"reason": "other"}));
    report("preparing", &json!({"reason": "other"}));
    assert_eq!(transcription_events(&f.bus).len(), 3);

    // A restarted service does not hold the progress, so its first report publishes again.
    let bus = Arc::new(FakeBus::default());
    let restarted = RecorderService::with_clocks(
        Arc::new(RecorderStore::new(&f.root)),
        Some(bus.clone()),
        Some(f.streams.clone()),
        None,
        Arc::new(|| 1_700_000_000.0),
        Some(Arc::new(|| 100.0)),
    );
    for _ in 0..2 {
        restarted.set_transcription_progress(&id, "preparing", Some(&json!({"reason": "other"}))).unwrap();
    }
    assert_eq!(transcription_events(&bus).len(), 1);
}

#[test]
fn undelivered_transcription_event_is_retried_by_an_identical_report() {
    let f = fixture();
    let id = stopped(&f);
    f.bus.fail.store(true, Ordering::SeqCst);
    f.service.set_transcription_progress(&id, "preparing", None).unwrap();
    assert!(transcription_events(&f.bus).is_empty());
    f.bus.fail.store(false, Ordering::SeqCst);
    f.service.set_transcription_progress(&id, "preparing", None).unwrap();
    let events = transcription_events(&f.bus);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["transcription_state"], "preparing");
}

#[test]
fn transcription_progress_and_public_state_shape() {
    let f = fixture();
    let created = f.create("k");
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["transcription_state"], "unavailable");
    assert_eq!(created["complete"], false);
    assert_eq!(created["missing_samples"], Value::Null);
    assert_eq!(created["lease_expires_in"], 20.0);
    f.advance(1.5);
    let public = f.service.get(&id).unwrap();
    assert_eq!(public["lease_expires_in"], 18.5);
    assert!(public.get("stream_id").is_none());
    assert!(public.get("free_seconds").is_none());
}
