//! Single-active-capture orchestration above the durable recorder store (plan 54, B2).
//!
//! The service owns *who may append audio*: one recording at a time holds a capture lease (an opaque bearer
//! token plus a `stream_id`/`client_id` binding). Chunk commits, heartbeats and stops are serialized here,
//! then delegated to [`RecorderStore`], so a stop/upload race cannot interleave inside a chunk commit.
//!
//! Security properties:
//!
//! * A lease token is generated with `token_urlsafe(32)`, compared in constant time and never published in
//!   an event or snapshot. Core stores only the sha256 of the client's recovery capability in `meta.json`;
//!   raw capabilities and idempotency keys are never written to disk. `create` never generates, stores or
//!   returns a recovery token.
//! * `stream_id` is a client bearer capability, so public states never contain it. `owner` is reduced to
//!   `client_id`. When the registry reports views, that label is authoritative.
//! * Lease deadlines and state coalescing use an injected monotonic clock, never wall time. A lost stream
//!   gets a grace period to re-bind with the same lease. Expiry marks the capture `interrupted`, clears the
//!   lease and publishes a small durable `recorder.state` event.
//! * A stop writes its intent (lease hash and final sample count) to the sidecar before sealing, so a crash
//!   between those steps leaves a retryable stop.
//! * State-event failures are persisted in the sidecar as a one-event outbox and retried by
//!   `sweep`/startup. Deletions write a bounded tombstone before removing the recording; the tombstone is
//!   removed only after `recorder.deleted` is published. Event delivery is at-least-once.
//! * A lookup-only `resume` never creates; an unknown key is withdrawn in a bounded in-memory set for the
//!   rest of the process, so a create still in flight for it is refused (`create_withdrawn`).
//!
//! No PCM, transcript text, lease token, recovery token or stream id is ever placed in a durable event or
//! in a public snapshot. Events are global: `recorder.state`, `recorder.segment` (live-only, `durable=False`)
//! and `recorder.deleted`.
//!
//! Every method blocks (it may fsync); call it from a blocking thread.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::OpenOptions;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use nx_types::{EventSink, Publish};
use serde_json::{Map, Value, json};

use crate::error::{ErrorKind, RecorderError, Result};
use crate::fsx;
use crate::store::{CreateRecording, MAX_CHUNK_BYTES, MAX_ENUM_PAGE, MAX_SEQUENCE, RecorderStore};

pub const LEASE_TTL_SECONDS: f64 = 20.0;
pub const DETACH_GRACE_SECONDS: f64 = 20.0;
pub const HEARTBEAT_SECONDS: f64 = 5.0;
/// `recorder.state` is coalesced to at most 2/s.
pub const STATE_MIN_INTERVAL_SECONDS: f64 = 0.5;
pub const MAX_PENDING_STATES: usize = 50;
pub const MAX_DELETED_TOMBSTONES: usize = 256;
pub const MAX_CLIENT_ID: usize = 128;
pub const MAX_STREAM_ID: usize = 128;
pub const MAX_IDEMPOTENCY_KEY: usize = 256;
pub const MAX_TITLE: usize = 500;
pub const MAX_TOKEN_LENGTH: usize = 512;
/// 32 CSPRNG bytes as unpadded base64url.
pub const MIN_RECOVERY_LENGTH: usize = 43;
pub const MAX_SEGMENT_ID: u64 = (1 << 31) - 1;
pub const MAX_SEGMENT_TEXT: usize = 16_000;
pub const MAX_TRANSCRIPTION_PROGRESS: u64 = 1 << 40;
pub const MAX_WITHDRAWN_KEYS: usize = 1024;
pub const SIDECAR_VERSION: u64 = 1;
pub const MAX_SIDECAR_BYTES: usize = 64 * 1024;
pub const SIDECAR_NAME: &str = "lease.json";
pub const OUTBOX_DIR: &str = ".outbox";
pub const TOMBSTONE_VERSION: u64 = 1;
pub const MAX_TOMBSTONE_BYTES: usize = 4096;

pub const TRANSCRIPTION_STATES: [&str; 6] = ["preparing", "live", "catching_up", "failed", "complete", "unavailable"];
pub const SEGMENT_STATUSES: [&str; 4] = ["provisional", "final", "error", "skipped"];
pub const TRANSCRIPTION_PROGRESS_FIELDS: [&str; 6] =
    ["processed_through", "lag_samples", "preview_through", "pending_finals", "failed", "transcript_revision"];

// Codes returned by this layer. Storage errors keep the store's code and are not rewritten here.
pub const RECORDER_BUSY: &str = "recorder_busy";
pub const IDEMPOTENCY_CONFLICT: &str = "idempotency_conflict";
pub const STREAM_CLOSED: &str = "stream_closed";
pub const STREAM_DETACHED: &str = "stream_detached";
pub const STREAM_UNBOUND: &str = "stream_unbound";
pub const CLIENT_MISMATCH: &str = "client_mismatch";
pub const STOP_NOT_DURABLE: &str = "stop_not_durable";
pub const DELETE_NOT_DURABLE: &str = "delete_not_durable";
pub const STARTUP_FAILED: &str = "recorder_startup_failed";
pub const INVALID_LEASE: &str = "invalid_lease";
pub const NOT_OWNER: &str = "not_owner";
pub const LEASE_EXPIRED: &str = "lease_expired";
pub const NOT_ACTIVE: &str = "not_active";
pub const RECORDING_ACTIVE: &str = "recording_active";
pub const RECOVERY_UNAVAILABLE: &str = "recovery_unavailable";
pub const RECOVERY_NOT_SEALED: &str = "recovery_not_sealed";
pub const RECOVERY_REQUIRED: &str = "recovery_required";
pub const CREATE_NOT_FOUND: &str = "create_not_found";
pub const CREATE_WITHDRAWN: &str = "create_withdrawn";
pub const CREATE_GUARD_FULL: &str = "create_guard_full";
pub const BAD_REQUEST: &str = "bad_request";
pub const CHUNK_TOO_LARGE: &str = "chunk_too_large";

pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// What the service asks of the client stream registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewLookup {
    /// The registry has no `view_for`: only connectivity can be checked.
    Unsupported,
    /// The stream has no reported client label.
    Missing,
    Client(String),
}

pub trait ClientStreams: Send + Sync {
    fn has_stream(&self, stream_id: &str) -> bool;
    fn view_for(&self, _stream_id: &str) -> ViewLookup {
        ViewLookup::Unsupported
    }
    /// Register the detach observer (called with the detached stream id).
    fn on_detach(&self, observer: Arc<dyn Fn(&str) -> bool + Send + Sync>) {
        let _ = observer;
    }
}

/// Synchronous, non-blocking scheduler hooks. They run on the recorder thread while the service lock is
/// held, must not call back into the service, and every failure (a panic here) is logged and swallowed.
pub trait SchedulerHooks: Send + Sync {
    fn audio_committed(&self, recording_id: &str, generation: u64, durable_offset: u64);
    fn capture_ended(&self, recording_id: &str, generation: u64, end_offset: u64, state: &str);
    fn recovered(&self, recording_ids: Vec<String>);
    fn cancel(&self, recording_id: &str);
}

fn fail(code: &str, message: &str, status: u16) -> RecorderError {
    RecorderError::service(code, message, status)
}

fn hash_token(token: &str) -> String {
    fsx::sha256_hex(token.as_bytes())
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn matches(token: &str, digest: Option<&str>) -> bool {
    digest.is_some_and(|digest| fsx::is_hex(digest, 64) && constant_time_eq(&hash_token(token), digest))
}

fn printable_ascii(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.len()) && value.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

fn identifier(value: &str, name: &str) -> Result<String> {
    if !printable_ascii(value, 1, 128) {
        return Err(fail(BAD_REQUEST, &format!("{name} must be 1-128 printable ASCII characters"), 400));
    }
    Ok(value.to_owned())
}

fn token(value: &str) -> Result<&str> {
    if !printable_ascii(value, 16, MAX_TOKEN_LENGTH) {
        return Err(fail(INVALID_LEASE, "the capture lease is missing or invalid", 403));
    }
    Ok(value)
}

/// The client-owned recovery capability: 32 CSPRNG bytes as printable base64url.
fn recovery_capability(value: &str) -> Result<&str> {
    if !printable_ascii(value, MIN_RECOVERY_LENGTH, MAX_TOKEN_LENGTH) {
        return Err(fail(
            RECOVERY_REQUIRED,
            &format!("a client recovery capability of at least {MIN_RECOVERY_LENGTH} printable characters is required"),
            400,
        ));
    }
    Ok(value)
}

fn optional_text(value: Option<&str>, name: &str, limit: usize) -> Result<Option<String>> {
    let Some(value) = value else { return Ok(None) };
    if value.chars().count() > limit {
        return Err(fail(BAD_REQUEST, &format!("{name} must be a string of at most {limit} characters"), 400));
    }
    if value.chars().any(|c| (c as u32) < 0x20) {
        return Err(fail(BAD_REQUEST, &format!("{name} must not contain control characters"), 400));
    }
    Ok(Some(value.to_owned()))
}

fn integer(value: Option<u64>, name: &str, minimum: u64, maximum: Option<u64>) -> Result<u64> {
    match value {
        Some(v) if v >= minimum && maximum.is_none_or(|m| v <= m) => Ok(v),
        _ => {
            let suffix = match maximum {
                Some(maximum) => format!(" between {minimum} and {maximum}"),
                None => format!(" >= {minimum}"),
            };
            Err(fail(BAD_REQUEST, &format!("{name} must be an integer{suffix}"), 400))
        }
    }
}

fn chunk_body(data: &[u8]) -> Result<()> {
    if data.is_empty() || !data.len().is_multiple_of(2) {
        return Err(fail(BAD_REQUEST, "chunk body must be non-empty 16-bit PCM", 400));
    }
    if data.len() > MAX_CHUNK_BYTES {
        return Err(fail(CHUNK_TOO_LARGE, &format!("chunk body exceeds {MAX_CHUNK_BYTES} bytes"), 413));
    }
    Ok(())
}

fn digest(value: &str) -> Result<String> {
    let valid = value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit());
    if !valid {
        return Err(fail(BAD_REQUEST, "chunk sha256 must be 64 hex characters", 400));
    }
    Ok(value.to_ascii_lowercase())
}

fn transcription_progress(value: Option<&Value>) -> Result<Map<String, Value>> {
    let mut progress = Map::new();
    let Some(value) = value else { return Ok(progress) };
    let Some(input) = value.as_object() else {
        return Err(fail(BAD_REQUEST, "transcription progress must be an object", 400));
    };
    for (key, item) in input {
        if key == "reason" {
            let valid = item.as_str().is_some_and(|s| {
                (1..=128).contains(&s.len())
                    && s.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
            });
            if !valid {
                return Err(fail(BAD_REQUEST, "transcription reason must be a short lowercase code", 400));
            }
            progress.insert(key.clone(), item.clone());
        } else if TRANSCRIPTION_PROGRESS_FIELDS.contains(&key.as_str()) {
            let valid = item.as_u64().is_some_and(|v| v <= MAX_TRANSCRIPTION_PROGRESS);
            if !valid {
                return Err(fail(
                    BAD_REQUEST,
                    "transcription progress values must be bounded non-negative integers",
                    400,
                ));
            }
            progress.insert(key.clone(), item.clone());
        } else {
            return Err(fail(BAD_REQUEST, "unknown transcription progress field", 400));
        }
    }
    Ok(progress)
}

fn u64_of(document: &Value, key: &str, default: u64) -> u64 {
    document.get(key).and_then(Value::as_u64).unwrap_or(default)
}

fn bool_of(document: &Value, key: &str) -> bool {
    document.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn text_of(document: &Value, key: &str, default: &str) -> String {
    document.get(key).and_then(Value::as_str).unwrap_or(default).to_owned()
}

fn complete(document: &Value) -> bool {
    let Some(last) = document.get("final_sample_count").and_then(Value::as_u64) else { return false };
    bool_of(document, "sealed")
        && u64_of(document, "durable_offset", 0) >= last
        && !document.get("holes").is_some_and(|h| h.as_array().is_some_and(|a| !a.is_empty()))
}

/// `time.monotonic()`: seconds on the system monotonic clock.
fn monotonic_seconds() -> f64 {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `now` is a valid out parameter and CLOCK_MONOTONIC is always supported.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) } != 0 {
        return 0.0;
    }
    now.tv_sec as f64 + now.tv_nsec as f64 / 1_000_000_000.0
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round_ties_even() / 1000.0
}

fn token_urlsafe32() -> Result<String> {
    // 32 bytes as unpadded base64url, the shape of Python's secrets.token_urlsafe(32).
    use base64::Engine;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| RecorderError::base("recorder_error", format!("random source unavailable: {e}")))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

type IdempotencyEntry = (String, String, Option<String>, String);

#[derive(Clone)]
struct Lease {
    recording_id: String,
    generation: u64,
    client_id: String,
    stream_id: Option<String>,
    lease_hash: Option<String>,
    lease_token: Option<String>,
    recovery_hash: Option<String>,
    created_at: f64,
    last_heartbeat: f64,
    expires_at: f64,
    detached_at: Option<f64>,
    stop_sha256: Option<String>,
    stop_final_sample_count: Option<u64>,
    idempotency_hash: Option<String>,
    revision: u64,
    last_state_at: Option<f64>,
    state_pending: bool,
    pending_reason: Option<String>,
    pending_event: Option<Value>,
    transcription_state: String,
    transcription_progress: Map<String, Value>,
    capture_override: Option<String>,
    last_document: Option<Value>,
}

impl Lease {
    fn new(recording_id: &str, generation: u64, client_id: &str, stream_id: Option<String>) -> Self {
        Self {
            recording_id: recording_id.to_owned(),
            generation,
            client_id: client_id.to_owned(),
            stream_id,
            lease_hash: None,
            lease_token: None,
            recovery_hash: None,
            created_at: 0.0,
            last_heartbeat: 0.0,
            expires_at: 0.0,
            detached_at: None,
            stop_sha256: None,
            stop_final_sample_count: None,
            idempotency_hash: None,
            revision: 0,
            last_state_at: None,
            state_pending: false,
            pending_reason: None,
            pending_event: None,
            transcription_state: "unavailable".into(),
            transcription_progress: Map::new(),
            capture_override: None,
            last_document: None,
        }
    }
    fn active(&self) -> bool {
        self.lease_hash.is_some()
    }
    fn deadline(&self) -> f64 {
        match self.detached_at {
            Some(detached) => detached + DETACH_GRACE_SECONDS,
            None => self.expires_at,
        }
    }
}

#[derive(Default)]
struct ServiceState {
    records: HashMap<String, Lease>,
    /// key hash -> (recording_id, client_id, title, recovery_sha256)
    idempotent: HashMap<String, IdempotencyEntry>,
    withdrawn: HashSet<String>,
    withdrawn_full: bool,
    pending_states: BTreeSet<String>,
    active: Option<String>,
    started: bool,
}

/// One active capture per Core, above a [`RecorderStore`].
pub struct RecorderService {
    store: Arc<RecorderStore>,
    bus: Option<Arc<dyn EventSink>>,
    streams: Option<Arc<dyn ClientStreams>>,
    scheduler: Option<Arc<dyn SchedulerHooks>>,
    clock: Clock,
    monotonic: Clock,
    state: Mutex<ServiceState>,
}

impl RecorderService {
    /// The default clocks are wall time and monotonic time.
    pub fn new(
        store: Arc<RecorderStore>,
        bus: Option<Arc<dyn EventSink>>,
        streams: Option<Arc<dyn ClientStreams>>,
        scheduler: Option<Arc<dyn SchedulerHooks>>,
    ) -> Arc<Self> {
        let clock: Clock = Arc::new(nx_base::time::now);
        let monotonic: Clock = Arc::new(monotonic_seconds);
        Self::with_clocks(store, bus, streams, scheduler, clock, Some(monotonic))
    }

    /// Injected clocks: a test seam for lease expiry and state coalescing.
    pub fn with_clocks(
        store: Arc<RecorderStore>,
        bus: Option<Arc<dyn EventSink>>,
        streams: Option<Arc<dyn ClientStreams>>,
        scheduler: Option<Arc<dyn SchedulerHooks>>,
        clock: Clock,
        monotonic: Option<Clock>,
    ) -> Arc<Self> {
        let service = Arc::new(Self {
            store,
            bus,
            streams: streams.clone(),
            scheduler,
            clock,
            monotonic: monotonic.unwrap_or_else(|| Arc::new(monotonic_seconds)),
            state: Mutex::new(ServiceState::default()),
        });
        if let Some(streams) = streams {
            let weak = Arc::downgrade(&service);
            streams.on_detach(Arc::new(move |stream_id| {
                weak.upgrade().is_some_and(|service| service.on_stream_detached(stream_id))
            }));
        }
        service
    }

    fn lock(&self) -> MutexGuard<'_, ServiceState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now(&self) -> f64 {
        (self.clock)()
    }

    fn monotonic_now(&self) -> f64 {
        (self.monotonic)()
    }

    // -- public lifecycle ------------------------------------------------------------------------------------

    /// Reconcile recordings left by a previous process and announce recovered interruptions.
    pub fn startup(&self) -> Result<Vec<Value>> {
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)
    }

    /// Create the one active capture and return its state plus a lease token.
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        &self,
        stream_id: &str,
        client_id: &str,
        idempotency_key: Option<&str>,
        title: Option<&str>,
        recovery: &str,
    ) -> Result<Value> {
        let stream_id = identifier(stream_id, "stream_id")?;
        let mut client_id = identifier(client_id, "client_id")?;
        let recovery = recovery_capability(recovery)?;
        let key_hash = match idempotency_key {
            Some(key) if !key.is_empty() => {
                if !printable_ascii(key, 1, MAX_IDEMPOTENCY_KEY) {
                    return Err(fail(BAD_REQUEST, "idempotency_key must be 1-256 printable ASCII characters", 400));
                }
                Some(hash_token(key))
            }
            _ => None,
        };
        let recovery_hash = hash_token(recovery);
        let title = optional_text(title, "title", MAX_TITLE)?;
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        if let Some(registry_client) = self.registry_client(stream_id.as_str())? {
            if registry_client != client_id {
                return Err(fail(CLIENT_MISMATCH, "the event stream reports a different client label", 409));
            }
            client_id = registry_client;
        }
        let now = self.now();
        let mono = self.monotonic_now();
        self.sweep_locked(&mut st, mono)?;

        if let Some(key_hash) = &key_hash {
            if let Some((recording_id, previous_client, previous_title, previous_recovery)) =
                st.idempotent.get(key_hash).cloned()
            {
                if previous_client != client_id || previous_title != title {
                    return Err(fail(
                        IDEMPOTENCY_CONFLICT,
                        "this idempotency key was already used with a different client or title",
                        409,
                    ));
                }
                if !constant_time_eq(&previous_recovery, &recovery_hash) {
                    return Err(fail(
                        IDEMPOTENCY_CONFLICT,
                        "this idempotency key belongs to a different recovery capability",
                        409,
                    ));
                }
                match self.store.get(&recording_id) {
                    Err(e) if e.code == "recording_not_found" => {
                        st.idempotent.remove(key_hash);
                    }
                    Err(e) => return Err(e),
                    Ok(state) => {
                        let document = state.document();
                        let record = self.record_for(&mut st, &recording_id, &document)?;
                        if record.active() && record.lease_token.is_some() {
                            return Ok(self.create_response(&record, &state.document(), true, None));
                        }
                        return Ok(self.replay_response(&record, &state.document()));
                    }
                }
            }
            self.require_create_guard_locked(&st, key_hash)?;
        }

        if let Some(active) = st.active.clone() {
            if st.records.get(&active).is_some_and(Lease::active) {
                return Err(fail(
                    RECORDER_BUSY,
                    "another client is already recording; stop it before starting a new recording",
                    409,
                ));
            }
            st.active = None;
        }

        let lease_token = token_urlsafe32()?;
        let created = self.store.create(CreateRecording {
            owner_stream_id: Some(stream_id.clone()),
            owner_client_id: Some(client_id.clone()),
            recording_id: None,
            title: title.clone(),
            now: Some(now),
            idempotency_sha256: key_hash.clone(),
            recovery_sha256: Some(recovery_hash.clone()),
        })?;
        let recording_id = text_of(&created, "id", "");
        let mut record = Lease::new(&recording_id, u64_of(&created, "generation", 1), &client_id, Some(stream_id));
        record.lease_hash = Some(hash_token(&lease_token));
        record.lease_token = Some(lease_token);
        record.recovery_hash = Some(recovery_hash.clone());
        record.idempotency_hash = key_hash.clone();
        record.created_at = now;
        record.last_heartbeat = mono;
        record.expires_at = mono + LEASE_TTL_SECONDS;
        // Register the key before the sidecar so a failed rollback cannot let an immediate same-process
        // retry create a second recording.
        if let Some(key_hash) = &key_hash {
            st.idempotent.insert(key_hash.clone(), (recording_id.clone(), client_id.clone(), title, recovery_hash));
        }
        if let Err(error) = self.write_sidecar(&record) {
            if let Err(cause) = self.store.delete(&recording_id) {
                tracing::warn!("recorder create rollback failed for {recording_id}: {cause}");
            } else if let Some(key_hash) = &key_hash {
                st.idempotent.remove(key_hash);
            }
            return Err(error);
        }
        st.records.insert(recording_id.clone(), record.clone());
        st.active = Some(recording_id.clone());
        self.observe(&mut record, &created);
        self.publish_state_locked(&mut st, &mut record, &created, true, Some("created"))?;
        st.records.insert(recording_id, record.clone());
        let free_seconds = created.get("free_seconds").cloned();
        Ok(self.create_response(&record, &created, false, free_seconds))
    }

    /// Look up a create by idempotency key without ever creating a recording.
    pub fn resume(&self, client_id: &str, idempotency_key: &str, recovery: &str, title: Option<&str>) -> Result<Value> {
        let client_id = identifier(client_id, "client_id")?;
        if !printable_ascii(idempotency_key, 1, MAX_IDEMPOTENCY_KEY) {
            return Err(fail(BAD_REQUEST, "idempotency_key must be 1-256 printable ASCII characters", 400));
        }
        let recovery_hash = hash_token(recovery_capability(recovery)?);
        let title = optional_text(title, "title", MAX_TITLE)?;
        let key_hash = hash_token(idempotency_key);
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        let mono = self.monotonic_now();
        self.sweep_locked(&mut st, mono)?;
        let entry = match st.idempotent.get(&key_hash) {
            Some(entry) => Some(entry.clone()),
            None => self.load_idempotency_entry_locked(&mut st, &key_hash)?,
        };
        let Some((recording_id, previous_client, previous_title, previous_recovery)) = entry else {
            if !self.withdraw_locked(&mut st, &key_hash) {
                return Err(fail(
                    CREATE_GUARD_FULL,
                    "the recorder cannot safely record this lookup; lookup guard is full until Core restarts",
                    503,
                ));
            }
            return Err(fail(CREATE_NOT_FOUND, "no recording was created for this idempotency key", 404));
        };
        if !constant_time_eq(&previous_recovery, &recovery_hash) {
            return Err(fail(
                IDEMPOTENCY_CONFLICT,
                "this idempotency key belongs to a different recovery capability",
                409,
            ));
        }
        if previous_client != client_id || previous_title != title {
            return Err(fail(
                IDEMPOTENCY_CONFLICT,
                "this idempotency key was already used with a different client or title",
                409,
            ));
        }
        let state = match self.store.get(&recording_id) {
            Err(e) if e.code == "recording_not_found" => {
                st.idempotent.remove(&key_hash);
                if !self.withdraw_locked(&mut st, &key_hash) {
                    return Err(fail(
                        CREATE_GUARD_FULL,
                        "the recorder cannot safely record this lookup; lookup guard is full until Core restarts",
                        503,
                    ));
                }
                return Err(fail(CREATE_NOT_FOUND, "no recording exists for this idempotency key", 404));
            }
            other => other?,
        };
        let document = state.document();
        let record = self.record_for(&mut st, &recording_id, &document)?;
        if record.active() && record.lease_token.is_some() {
            return Ok(self.create_response(&record, &document, true, None));
        }
        Ok(self.replay_response(&record, &document))
    }

    /// Authoritative public state without PCM or secrets.
    pub fn get(&self, recording_id: &str) -> Result<Value> {
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        self.sweep_locked(&mut st, self.monotonic_now())?;
        let state = self.store.get(recording_id)?.document();
        let record = self.record_for(&mut st, recording_id, &state)?;
        let mut record = record;
        let public = self.public(&mut record, &state);
        st.records.insert(recording_id.to_owned(), record);
        Ok(public)
    }

    /// Set a title and announce the new state; generated titles only fill an empty title.
    pub fn set_title(&self, recording_id: &str, title: &str, only_if_empty: bool) -> Result<Value> {
        let title = optional_text(Some(title), "title", MAX_TITLE)?.unwrap_or_default();
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        let state = self.store.set_title(recording_id, &title, only_if_empty)?.document();
        let mut record = self.record_for(&mut st, recording_id, &state)?;
        self.publish_state_locked(&mut st, &mut record, &state, true, Some("titled"))?;
        let public = self.public(&mut record, &state);
        st.records.insert(recording_id.to_owned(), record);
        Ok(public)
    }

    /// A bounded recent-recording list, newest first, with public states only.
    pub fn list(&self, limit: usize) -> Result<Vec<Value>> {
        if limit == 0 {
            return Err(fail(BAD_REQUEST, "limit must be a positive integer", 400));
        }
        let limit = limit.min(50);
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        self.sweep_locked(&mut st, self.monotonic_now())?;
        let mut out = Vec::new();
        for item in self.store.list(limit)? {
            let id = text_of(&item, "id", "");
            let mut record = self.record_for(&mut st, &id, &item)?;
            out.push(self.public(&mut record, &item));
            st.records.insert(id, record);
        }
        Ok(out)
    }

    /// One bounded, cursor-paged recording enumeration for the scheduler/backfill scan.
    pub fn enumerate_recordings(&self, after: Option<&str>, limit: usize) -> Result<Value> {
        if let Some(after) = after
            && !fsx::is_hex(after, 32)
        {
            return Err(fail(BAD_REQUEST, "after must be a 32-character lowercase recording id", 400));
        }
        if limit == 0 {
            return Err(fail(BAD_REQUEST, "limit must be a positive integer", 400));
        }
        let limit = limit.min(MAX_ENUM_PAGE);
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        let (ids, next_after) = self.store.recording_ids_page(after, limit)?;
        let mut recordings = Vec::new();
        for recording_id in ids {
            let state = match self.store.get(&recording_id) {
                Err(e) if e.code == "recording_not_found" => continue,
                Err(e) if e.kind == ErrorKind::Io => continue,
                Err(e) => {
                    recordings.push(json!({"id": recording_id, "error": e.code}));
                    continue;
                }
                Ok(state) => state.document(),
            };
            recordings.push(json!({
                "id": recording_id,
                "created_at": state.get("created_at").cloned().unwrap_or(Value::Null),
                "generation": u64_of(&state, "generation", 1),
                "capture_state": state.get("capture_state").cloned().unwrap_or(Value::Null),
                "sealed": bool_of(&state, "sealed"),
                "final_sample_count": state.get("final_sample_count").cloned().unwrap_or(Value::Null),
                "durable_offset": u64_of(&state, "durable_offset", 0),
                "durable_bytes": u64_of(&state, "durable_bytes", 0),
                "chunks": u64_of(&state, "chunks", 0),
                "holes": state.get("holes").and_then(Value::as_array).map_or(0, Vec::len),
                "complete": complete(&state),
                "revision": u64_of(&state, "revision", 1),
            }));
        }
        Ok(json!({"recordings": recordings, "next_after": next_after}))
    }

    /// Commit one bounded PCM16 chunk and return the durable checkpoint.
    #[allow(clippy::too_many_arguments)]
    pub fn put_chunk(
        &self,
        recording_id: &str,
        sequence: Option<u64>,
        start: Option<u64>,
        body: &[u8],
        sha256: &str,
        lease: &str,
        stream_id: Option<&str>,
        client_id: Option<&str>,
    ) -> Result<Value> {
        token(lease)?;
        let sequence = integer(sequence, "sequence", 0, Some(MAX_SEQUENCE))?;
        let start = integer(start, "start", 0, None)?;
        chunk_body(body)?;
        let sha256 = digest(sha256)?;
        let stream_id = stream_id.map(|v| identifier(v, "stream_id")).transpose()?;
        let client_id = client_id.map(|v| identifier(v, "client_id")).transpose()?;
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        self.sweep_locked(&mut st, self.monotonic_now())?;
        let state = self.store.get(recording_id)?.document();
        let mut record = self.record_for(&mut st, recording_id, &state)?;
        if record.active() {
            self.require_active(&record, lease, stream_id.as_deref(), client_id.as_deref())?;
            if record.detached_at.is_some() {
                return Err(fail(
                    STREAM_DETACHED,
                    "the capture stream detached; re-bind with the lease before uploading",
                    409,
                ));
            }
        } else if bool_of(&state, "sealed") && matches(lease, record.stop_sha256.as_deref()) {
            // The stop won a race with an upload that was already committed. Let the store answer the
            // duplicate; it still rejects any new sealed audio.
            if client_id.as_ref().is_some_and(|c| !record.client_id.is_empty() && *c != record.client_id) {
                return Err(fail(NOT_OWNER, "this client does not own the recording", 403));
            }
            if let Some(stream_id) = &stream_id
                && let Some(registry_client) = self.registry_client(stream_id)?
                && registry_client != record.client_id
            {
                return Err(fail(NOT_OWNER, "the event stream reports a different client label", 403));
            }
        } else if text_of(&state, "capture_state", "") == "interrupted" {
            return Err(fail(LEASE_EXPIRED, "the capture lease expired; only recovery uploads are accepted", 409));
        } else {
            return Err(fail(NOT_ACTIVE, "this recording has no active capture", 409));
        }
        let receipt = self.store.put_chunk(recording_id, sequence, start, body, &sha256, false)?;
        let state = self.store.get(recording_id)?.document();
        self.scheduler_hook(|s| {
            s.audio_committed(recording_id, u64_of(&state, "generation", record.generation), receipt.durable_offset)
        });
        self.publish_state_locked(&mut st, &mut record, &state, false, Some("chunk"))?;
        let public = self.public(&mut record, &state);
        st.records.insert(recording_id.to_owned(), record);
        Ok(json!({"recording": public, "chunk": receipt.document()}))
    }

    /// Renew the capture lease (nominally every 5 s; expiry is 20 s).
    pub fn heartbeat(
        &self,
        recording_id: &str,
        lease: &str,
        stream_id: Option<&str>,
        client_id: Option<&str>,
    ) -> Result<Value> {
        token(lease)?;
        let stream_id = stream_id.map(|v| identifier(v, "stream_id")).transpose()?;
        let client_id = client_id.map(|v| identifier(v, "client_id")).transpose()?;
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        let now = self.monotonic_now();
        self.sweep_locked(&mut st, now)?;
        let state = self.store.get(recording_id)?.document();
        let mut record = self.record_for(&mut st, recording_id, &state)?;
        if !record.active() {
            if bool_of(&state, "sealed") {
                return Err(fail(NOT_ACTIVE, "this recording has already stopped", 409));
            }
            return Err(fail(LEASE_EXPIRED, "the capture lease expired; only recovery is possible", 409));
        }
        self.require_active(&record, lease, stream_id.as_deref(), client_id.as_deref())?;
        if record.detached_at.is_some() {
            return Err(fail(
                STREAM_DETACHED,
                "the capture stream detached; re-bind with the lease and a new stream",
                409,
            ));
        }
        record.last_heartbeat = now;
        record.expires_at = now + LEASE_TTL_SECONDS;
        let public = self.public(&mut record, &state);
        st.records.insert(recording_id.to_owned(), record);
        Ok(public)
    }

    /// Reconnect the same owner to a new event stream using its still-valid lease.
    pub fn rebind(&self, recording_id: &str, lease: &str, stream_id: &str, client_id: &str) -> Result<Value> {
        token(lease)?;
        let stream_id = identifier(stream_id, "stream_id")?;
        let mut client_id = identifier(client_id, "client_id")?;
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        let now = self.monotonic_now();
        self.sweep_locked(&mut st, now)?;
        let state = self.store.get(recording_id)?.document();
        let mut record = self.record_for(&mut st, recording_id, &state)?;
        if !record.active() {
            return Err(fail(LEASE_EXPIRED, "the capture lease expired; reconnecting cannot renew capture", 409));
        }
        self.require_lease(&record, lease, Some(&client_id))?;
        if let Some(registry_client) = self.registry_client(&stream_id)? {
            if registry_client != record.client_id {
                return Err(fail(NOT_OWNER, "the new event stream reports a different client label", 403));
            }
            client_id = registry_client;
        }
        record.stream_id = Some(stream_id);
        record.client_id = client_id;
        record.detached_at = None;
        record.last_heartbeat = now;
        record.expires_at = now + LEASE_TTL_SECONDS;
        self.publish_state_locked(&mut st, &mut record, &state, true, Some("rebound"))?;
        let public = self.public(&mut record, &state);
        st.records.insert(recording_id.to_owned(), record);
        Ok(public)
    }

    /// Idempotently seal the capture at `final_sample_count` (default: the durable offset).
    pub fn stop(
        &self,
        recording_id: &str,
        lease: &str,
        final_sample_count: Option<u64>,
        stream_id: Option<&str>,
        client_id: Option<&str>,
    ) -> Result<Value> {
        token(lease)?;
        let final_sample_count = match final_sample_count {
            Some(v) => Some(integer(Some(v), "final_sample_count", 0, None)?),
            None => None,
        };
        let stream_id = stream_id.map(|v| identifier(v, "stream_id")).transpose()?;
        let client_id = client_id.map(|v| identifier(v, "client_id")).transpose()?;
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        self.sweep_locked(&mut st, self.monotonic_now())?;
        let state = self.store.get(recording_id)?.document();
        let mut record = self.record_for(&mut st, recording_id, &state)?;
        if bool_of(&state, "sealed") {
            if !matches(lease, record.stop_sha256.as_deref()) {
                return Err(fail(INVALID_LEASE, "this lease did not stop the recording", 403));
            }
            self.check_owner(&record, client_id.as_deref(), stream_id.as_deref())?;
            let sealed_count = state.get("final_sample_count").and_then(Value::as_u64);
            if final_sample_count.is_some() && final_sample_count != sealed_count {
                return Err(fail(
                    "final_count_conflict",
                    "recording was already sealed with a different final sample count",
                    409,
                )
                .with("final_sample_count", sealed_count));
            }
            let end_offset = sealed_count.unwrap_or_else(|| u64_of(&state, "durable_offset", 0));
            self.scheduler_hook(|s| {
                s.capture_ended(
                    recording_id,
                    u64_of(&state, "generation", record.generation),
                    end_offset,
                    &text_of(&state, "capture_state", "stopped"),
                )
            });
            let public = self.public(&mut record, &state);
            st.records.insert(recording_id.to_owned(), record);
            return Ok(public);
        }
        if !record.active() {
            // A stop intent is written before sealing, so a crash between those two points leaves a
            // retryable stop rather than a sealed recording with no way to authenticate the retry.
            if !matches(lease, record.stop_sha256.as_deref()) {
                return Err(fail(
                    LEASE_EXPIRED,
                    "the capture lease expired; use recovery to seal its final offset",
                    409,
                ));
            }
            self.check_owner(&record, client_id.as_deref(), stream_id.as_deref())?;
            let intended = record.stop_final_sample_count;
            if let (Some(requested), Some(intended)) = (final_sample_count, intended)
                && requested != intended
            {
                return Err(fail(
                    "final_count_conflict",
                    "this stop was already recorded with a different final sample count",
                    409,
                )
                .with("final_sample_count", intended));
            }
            let final_count =
                final_sample_count.unwrap_or_else(|| intended.unwrap_or_else(|| u64_of(&state, "durable_offset", 0)));
            let sealed = match self.store.seal(recording_id, Some(final_count)) {
                Err(e) if e.code == "final_count_before_durable" => {
                    record.stop_final_sample_count = None;
                    self.write_sidecar_best_effort(&record);
                    return Err(e);
                }
                other => other?,
            };
            let sealed = sealed.document();
            record.capture_override = None;
            self.release_active(&mut st, &mut record);
            self.write_sidecar_best_effort(&record);
            self.scheduler_hook(|s| {
                s.capture_ended(
                    recording_id,
                    sealed_generation(&sealed, record.generation),
                    sealed_end(&sealed),
                    &text_of(&sealed, "capture_state", "stopped"),
                )
            });
            self.publish_state_locked(&mut st, &mut record, &sealed, true, Some("stopped"))?;
            let public = self.public(&mut record, &sealed);
            st.records.insert(recording_id.to_owned(), record);
            return Ok(public);
        }
        self.require_active(&record, lease, stream_id.as_deref(), client_id.as_deref())?;
        if record.detached_at.is_some() {
            return Err(fail(STREAM_DETACHED, "the capture stream detached; re-bind before stopping", 409));
        }
        let final_count = final_sample_count.unwrap_or_else(|| u64_of(&state, "durable_offset", 0));
        let previous_hash = record.stop_sha256.clone();
        let previous_final = record.stop_final_sample_count;
        record.stop_sha256 = Some(hash_token(lease));
        record.stop_final_sample_count = Some(final_count);
        // The intent must be durable before the seal is acknowledged: otherwise a crash after `seal`
        // would leave a stopped recording whose lease can never be retried.
        if let Err(error) = self.write_sidecar(&record) {
            record.stop_sha256 = previous_hash;
            record.stop_final_sample_count = previous_final;
            st.records.insert(recording_id.to_owned(), record.clone());
            return Err(fail(STOP_NOT_DURABLE, "the stop intent could not be persisted; capture is still active", 503)
                .with("cause", error.message));
        }
        let sealed = match self.store.seal(recording_id, Some(final_count)) {
            Ok(sealed) => sealed.document(),
            Err(e) => {
                if e.code == "final_count_before_durable" {
                    record.stop_final_sample_count = None;
                    self.write_sidecar_best_effort(&record);
                }
                st.records.insert(recording_id.to_owned(), record);
                return Err(e);
            }
        };
        record.stop_final_sample_count = sealed.get("final_sample_count").and_then(Value::as_u64);
        self.release_active(&mut st, &mut record);
        self.write_sidecar_best_effort(&record);
        self.scheduler_hook(|s| {
            s.capture_ended(
                recording_id,
                sealed_generation(&sealed, record.generation),
                sealed_end(&sealed),
                &text_of(&sealed, "capture_state", "stopped"),
            )
        });
        self.publish_state_locked(&mut st, &mut record, &sealed, true, Some("stopped"))?;
        let public = self.public(&mut record, &sealed);
        st.records.insert(recording_id.to_owned(), record);
        Ok(public)
    }

    /// Seal an interrupted capture's final sample offset with its recovery token. This is not capture
    /// permission: it only declares how much locally spooled audio may be recovered.
    pub fn recover_stop(
        &self,
        recording_id: &str,
        recovery_token: &str,
        client_id: &str,
        final_sample_count: Option<u64>,
        stream_id: Option<&str>,
    ) -> Result<Value> {
        token(recovery_token)?;
        let client_id = identifier(client_id, "client_id")?;
        let stream_id = stream_id.map(|v| identifier(v, "stream_id")).transpose()?;
        let final_sample_count = match final_sample_count {
            Some(v) => Some(integer(Some(v), "final_sample_count", 0, None)?),
            None => None,
        };
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        self.sweep_locked(&mut st, self.monotonic_now())?;
        let state = self.store.get(recording_id)?.document();
        let mut record = self.record_for(&mut st, recording_id, &state)?;
        if record.active() {
            return Err(fail(RECORDING_ACTIVE, "the recording is still active; stop it with its lease", 409));
        }
        self.require_recovery(&record, recovery_token, &client_id, stream_id.as_deref())?;
        if bool_of(&state, "sealed") {
            let sealed_count = state.get("final_sample_count").and_then(Value::as_u64);
            if final_sample_count.is_some() && final_sample_count != sealed_count {
                return Err(fail(
                    "final_count_conflict",
                    "recording was already sealed with a different final sample count",
                    409,
                )
                .with("final_sample_count", sealed_count));
            }
            let end_offset = sealed_count.unwrap_or_else(|| u64_of(&state, "durable_offset", 0));
            self.scheduler_hook(|s| {
                s.capture_ended(
                    recording_id,
                    u64_of(&state, "generation", record.generation),
                    end_offset,
                    &text_of(&state, "capture_state", "stopped"),
                )
            });
            let public = self.public(&mut record, &state);
            st.records.insert(recording_id.to_owned(), record);
            return Ok(public);
        }
        let final_count = final_sample_count.unwrap_or_else(|| u64_of(&state, "durable_offset", 0));
        let sealed = self.store.seal(recording_id, Some(final_count))?.document();
        record.capture_override = None;
        record.detached_at = None;
        record.expires_at = 0.0;
        self.write_sidecar_best_effort(&record);
        self.scheduler_hook(|s| {
            s.capture_ended(
                recording_id,
                sealed_generation(&sealed, record.generation),
                sealed_end(&sealed),
                &text_of(&sealed, "capture_state", "stopped"),
            )
        });
        self.publish_state_locked(&mut st, &mut record, &sealed, true, Some("recovered"))?;
        let public = self.public(&mut record, &sealed);
        st.records.insert(recording_id.to_owned(), record);
        Ok(public)
    }

    /// Upload a pre-existing spooled chunk up to the sealed final offset (no capture permission).
    #[allow(clippy::too_many_arguments)]
    pub fn recover_upload(
        &self,
        recording_id: &str,
        sequence: Option<u64>,
        start: Option<u64>,
        body: &[u8],
        sha256: &str,
        recovery_token: &str,
        client_id: &str,
        stream_id: Option<&str>,
    ) -> Result<Value> {
        token(recovery_token)?;
        let client_id = identifier(client_id, "client_id")?;
        let stream_id = stream_id.map(|v| identifier(v, "stream_id")).transpose()?;
        let sequence = integer(sequence, "sequence", 0, Some(MAX_SEQUENCE))?;
        let start = integer(start, "start", 0, None)?;
        chunk_body(body)?;
        let sha256 = digest(sha256)?;
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        self.sweep_locked(&mut st, self.monotonic_now())?;
        let state = self.store.get(recording_id)?.document();
        let mut record = self.record_for(&mut st, recording_id, &state)?;
        if record.active() {
            return Err(fail(RECORDING_ACTIVE, "the recording is still active; use its lease", 409));
        }
        self.require_recovery(&record, recovery_token, &client_id, stream_id.as_deref())?;
        if !bool_of(&state, "sealed") || state.get("final_sample_count").and_then(Value::as_u64).is_none() {
            return Err(fail(
                RECOVERY_NOT_SEALED,
                "seal the interrupted capture's final offset before recovering spooled chunks",
                409,
            ));
        }
        let receipt = self.store.put_chunk(recording_id, sequence, start, body, &sha256, true)?;
        let state = self.store.get(recording_id)?.document();
        self.scheduler_hook(|s| {
            s.audio_committed(recording_id, u64_of(&state, "generation", record.generation), receipt.durable_offset)
        });
        self.publish_state_locked(&mut st, &mut record, &state, false, Some("recovered_chunk"))?;
        let public = self.public(&mut record, &state);
        st.records.insert(recording_id.to_owned(), record);
        Ok(json!({"recording": public, "chunk": receipt.document()}))
    }

    /// Delete a stopped/interrupted recording and its scheduled work; active capture is refused.
    pub fn delete(&self, recording_id: &str) -> Result<bool> {
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        self.sweep_locked(&mut st, self.monotonic_now())?;
        let document = match self.store.get(recording_id) {
            Err(e) if e.code == "recording_not_found" => {
                self.forget(&mut st, recording_id);
                return Ok(false);
            }
            Err(e) if e.kind == ErrorKind::Corrupt || e.kind == ErrorKind::Security || e.kind == ErrorKind::Io => {
                // A corrupt/unreadable recording is still the user's data and must be deletable.
                if st.records.get(recording_id).is_some_and(Lease::active) {
                    return Err(fail(RECORDING_ACTIVE, "stop the active recording before deleting it", 409));
                }
                match st.records.get(recording_id).and_then(|r| r.last_document.clone()) {
                    Some(document) => document,
                    None => json!({
                        "id": recording_id,
                        "generation": st.records.get(recording_id).map_or(1, |r| r.generation),
                    }),
                }
            }
            Err(e) => return Err(e),
            Ok(state) => {
                let document = state.document();
                let record = self.record_for(&mut st, recording_id, &document)?;
                if record.active() {
                    return Err(fail(RECORDING_ACTIVE, "stop the active recording before deleting it", 409));
                }
                document
            }
        };
        if self.bus.is_some()
            && let Err(error) = self.write_tombstone(recording_id, u64_of(&document, "generation", 1))
        {
            return Err(fail(
                DELETE_NOT_DURABLE,
                "the deletion tombstone could not be persisted; the recording was not deleted",
                503,
            )
            .with("cause", error.message));
        }
        self.scheduler_hook(|s| s.cancel(recording_id));
        let deleted = self.store.delete(recording_id)?;
        self.forget(&mut st, recording_id);
        if deleted {
            self.process_tombstones_locked(&mut st);
        } else {
            self.remove_tombstone_best_effort(recording_id);
        }
        Ok(deleted)
    }

    /// Expire due leases and flush coalesced state. Call periodically.
    pub fn sweep(&self) -> Result<Vec<Value>> {
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        self.sweep_locked(&mut st, self.monotonic_now())
    }

    /// Start the detach grace for the active owner stream. A reconnect re-binds with the lease.
    pub fn on_stream_detached(&self, stream_id: &str) -> bool {
        let mut st = self.lock();
        if self.ensure_started_locked(&mut st).is_err() {
            return false;
        }
        let Some(active) = st.active.clone() else { return false };
        let Some(record) = st.records.get_mut(&active) else { return false };
        if !record.active() || record.stream_id.as_deref() != Some(stream_id) {
            return false;
        }
        if record.detached_at.is_none() {
            record.detached_at = Some(self.monotonic_now());
        }
        true
    }

    // -- transcription/event seam (used by the scheduler; never stores PCM) ----------------------------------

    /// Set the transcription state only, preserving any previously reported progress.
    pub fn set_transcription_state(&self, recording_id: &str, state: &str) -> Result<Value> {
        if !TRANSCRIPTION_STATES.contains(&state) {
            return Err(fail(BAD_REQUEST, "unknown transcription state", 400));
        }
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        self.sweep_locked(&mut st, self.monotonic_now())?;
        let current = self.store.get(recording_id)?.document();
        let mut record = self.record_for(&mut st, recording_id, &current)?;
        record.transcription_state = state.to_owned();
        self.publish_state_locked(&mut st, &mut record, &current, true, Some("transcription"))?;
        let public = self.public(&mut record, &current);
        st.records.insert(recording_id.to_owned(), record);
        Ok(public)
    }

    /// Record bounded transcription state/progress (counts, offsets and a reason; never text).
    pub fn set_transcription_progress(
        &self,
        recording_id: &str,
        state: &str,
        progress: Option<&Value>,
    ) -> Result<Value> {
        if !TRANSCRIPTION_STATES.contains(&state) {
            return Err(fail(BAD_REQUEST, "unknown transcription state", 400));
        }
        let bounded = transcription_progress(progress)?;
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        self.sweep_locked(&mut st, self.monotonic_now())?;
        let current = self.store.get(recording_id)?.document();
        let mut record = self.record_for(&mut st, recording_id, &current)?;
        // The scheduler reports on every reconcile; an unchanged report must not become a durable event.
        if record.pending_event.is_none()
            && record.transcription_state == state
            && record.transcription_progress == bounded
        {
            let public = self.public(&mut record, &current);
            st.records.insert(recording_id.to_owned(), record);
            return Ok(public);
        }
        record.transcription_state = state.to_owned();
        record.transcription_progress = bounded;
        self.publish_state_locked(&mut st, &mut record, &current, true, Some("transcription"))?;
        let public = self.public(&mut record, &current);
        st.records.insert(recording_id.to_owned(), record);
        Ok(public)
    }

    /// Publish one revisioned transcript segment as a live-only event.
    ///
    /// Every status, including `final` and `error`, is delivered with `durable=False`: transcript text
    /// must not enter the global durable event log or survive recording deletion.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_segment(
        &self,
        recording_id: &str,
        segment_id: Option<u64>,
        revision: Option<u64>,
        start: Option<u64>,
        end: Option<u64>,
        status: &str,
        text: &str,
        generation: Option<u64>,
    ) -> Result<Option<Value>> {
        let segment_id = integer(segment_id, "segment_id", 0, Some(MAX_SEGMENT_ID))?;
        let revision = integer(revision, "revision", 0, None)?;
        let start = integer(start, "start", 0, None)?;
        let end = integer(end, "end", 0, None)?;
        if end < start {
            return Err(fail(BAD_REQUEST, "segment end must not precede its start", 400));
        }
        if !SEGMENT_STATUSES.contains(&status) {
            return Err(fail(BAD_REQUEST, "unknown segment status", 400));
        }
        if text.chars().count() > MAX_SEGMENT_TEXT {
            return Err(fail(
                BAD_REQUEST,
                &format!("segment text must be a string of at most {MAX_SEGMENT_TEXT} characters"),
                400,
            ));
        }
        let mut st = self.lock();
        self.ensure_started_locked(&mut st)?;
        let document = self.store.get(recording_id)?.document();
        let recording_generation = u64_of(&document, "generation", 1);
        if generation.is_some() && generation != Some(recording_generation) {
            return Ok(None);
        }
        let record = self.record_for(&mut st, recording_id, &document)?;
        let data = json!({
            "id": recording_id,
            "generation": recording_generation,
            "segment_id": segment_id,
            "revision": revision,
            "start": start,
            "end": end,
            "status": status,
            "text": text,
        });
        if let Some(bus) = &self.bus
            && let Err(error) = bus.publish(
                "recorder.segment",
                data.clone(),
                Publish { session_id: None, turn_id: None, durable: false },
            )
        {
            tracing::warn!("recorder segment publish failed for {recording_id}: {error}");
        }
        let mut out = data;
        if let Some(map) = out.as_object_mut() {
            map.insert("recording_revision".into(), record.revision.into());
        }
        Ok(Some(out))
    }

    // -- internals -------------------------------------------------------------------------------------------

    fn scheduler_hook(&self, call: impl FnOnce(&dyn SchedulerHooks)) {
        let Some(scheduler) = &self.scheduler else { return };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| call(scheduler.as_ref())));
    }

    fn ensure_started_locked(&self, st: &mut ServiceState) -> Result<Vec<Value>> {
        if st.started {
            return Ok(Vec::new());
        }
        let outcome = (|| -> Result<Vec<Value>> {
            let results = self.store.reconcile_all()?;
            let mut recovered = Vec::new();
            let mut recovered_ids = Vec::new();
            for item in &results {
                let Some(recording_id) = item.get("id").and_then(Value::as_str) else { continue };
                if item.get("error").is_some() {
                    tracing::warn!("recorder recovery for {recording_id} failed: {}", item["error"]);
                    continue;
                }
                recovered_ids.push(recording_id.to_owned());
                let Ok(state) = self.store.get(recording_id) else { continue };
                let document = state.document();
                if text_of(&document, "capture_state", "") != "interrupted" {
                    continue;
                }
                let mut record = self.record_for(st, recording_id, &document)?;
                // No lease survives a restart: a stale token can never append audio again.
                record.lease_hash = None;
                record.lease_token = None;
                record.stream_id = None;
                record.detached_at = None;
                record.expires_at = 0.0;
                record.capture_override = None;
                if let Err(error) = self.publish_state_locked(st, &mut record, &document, true, Some("recovered")) {
                    tracing::warn!("recorder recovery state event failed for {recording_id}: {error}");
                }
                let public = self.public(&mut record, &document);
                recovered.push(public);
                st.records.insert(recording_id.to_owned(), record);
            }
            self.load_idempotency_locked(st);
            self.flush_pending_locked(st, self.monotonic_now());
            self.process_tombstones_locked(st);
            self.scheduler_hook(|s| s.recovered(recovered_ids));
            Ok(recovered)
        })();
        match outcome {
            Ok(recovered) => {
                st.started = true;
                Ok(recovered)
            }
            Err(error) => Err(fail(
                STARTUP_FAILED,
                "recorder startup reconciliation failed; capture operations are unavailable until it succeeds",
                503,
            )
            .with("cause", error.message)),
        }
    }

    fn recording_ids(&self) -> Vec<String> {
        let entries = match std::fs::read_dir(&self.store.root) {
            Ok(entries) => entries,
            Err(_) => return Vec::new(),
        };
        let mut ids: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|entry| entry.file_name().to_str().filter(|n| fsx::is_hex(n, 32)).map(str::to_owned))
            .collect();
        ids.sort();
        ids
    }

    /// Register persisted create keys and pending state outbox entries.
    fn load_idempotency_locked(&self, st: &mut ServiceState) {
        for recording_id in self.recording_ids() {
            if st.records.contains_key(&recording_id) {
                continue;
            }
            let sidecar = self.read_sidecar(&recording_id);
            let creation = self.store.creation_hashes(&recording_id).unwrap_or((None, None));
            let has_sidecar_key =
                sidecar.as_ref().is_some_and(|s| s.get("idempotency_sha256").is_some_and(Value::is_string));
            let has_pending = sidecar.as_ref().is_some_and(|s| s.get("pending_event").is_some_and(Value::is_object));
            if creation.0.is_none() && !has_sidecar_key && !has_pending {
                continue;
            }
            let Ok(state) = self.store.get(&recording_id) else { continue };
            let document = state.document();
            let _ = self.record_for(st, &recording_id, &document);
        }
    }

    /// Find one persisted create by its key hash without creating anything.
    fn load_idempotency_entry_locked(&self, st: &mut ServiceState, key_hash: &str) -> Result<Option<IdempotencyEntry>> {
        for recording_id in self.recording_ids() {
            if let Some(record) = st.records.get(&recording_id) {
                if record.idempotency_hash.as_deref() == Some(key_hash) {
                    return match st.idempotent.get(key_hash).cloned() {
                        Some(entry) => Ok(Some(entry)),
                        None => Err(fail(
                            IDEMPOTENCY_CONFLICT,
                            "this idempotency key has no client recovery capability; it cannot be replayed",
                            409,
                        )),
                    };
                }
                continue;
            }
            let Ok((idempotency, recovery)) = self.store.creation_hashes(&recording_id) else { continue };
            if idempotency.as_deref() != Some(key_hash) {
                continue;
            }
            if recovery.is_none() {
                return Err(fail(
                    IDEMPOTENCY_CONFLICT,
                    "this idempotency key has no client recovery capability; it cannot be replayed",
                    409,
                ));
            }
            let Ok(state) = self.store.get(&recording_id) else { continue };
            let document = state.document();
            let _ = self.record_for(st, &recording_id, &document);
            if let Some(entry) = st.idempotent.get(key_hash) {
                return Ok(Some(entry.clone()));
            }
        }
        Ok(None)
    }

    /// Withdraw a lookup-only key for this process lifetime.
    fn withdraw_locked(&self, st: &mut ServiceState, key_hash: &str) -> bool {
        if st.withdrawn.contains(key_hash) {
            return true;
        }
        if st.withdrawn_full || st.withdrawn.len() >= MAX_WITHDRAWN_KEYS {
            // Keep every existing key and deny every new create for the rest of the process.
            st.withdrawn_full = true;
            return false;
        }
        st.withdrawn.insert(key_hash.to_owned());
        true
    }

    fn require_create_guard_locked(&self, st: &ServiceState, key_hash: &str) -> Result<()> {
        if st.withdrawn.contains(key_hash) {
            return Err(fail(
                CREATE_WITHDRAWN,
                "this idempotency key was withdrawn by a resume lookup; start with a new key",
                409,
            ));
        }
        if st.withdrawn_full {
            return Err(fail(
                CREATE_GUARD_FULL,
                "the recorder cannot safely distinguish this start from a resumed lookup; new starts are closed until Core restarts",
                503,
            ));
        }
        Ok(())
    }

    fn record_for(&self, st: &mut ServiceState, recording_id: &str, document: &Value) -> Result<Lease> {
        if let Some(record) = st.records.get(recording_id) {
            return Ok(record.clone());
        }
        let sidecar = self.read_sidecar(recording_id);
        let (creation_idempotency, creation_recovery) =
            self.store.creation_hashes(recording_id).unwrap_or((None, None));
        let owner_client = document.get("owner").and_then(|o| o.get("client_id")).and_then(Value::as_str);
        let generation = u64_of(document, "generation", 1);
        let mut client_id = String::new();
        let mut recovery_hash = creation_recovery.filter(|s| !s.is_empty());
        let mut idempotency_hash = creation_idempotency.filter(|s| !s.is_empty());
        let mut stop_sha256: Option<String> = None;
        let mut stop_final: Option<u64> = None;
        let mut revision = 0;
        let mut pending_event = None;
        let sidecar_matches = sidecar.as_ref().is_some_and(|s| u64_of(s, "generation", 0) == generation);
        if sidecar_matches {
            let sidecar = sidecar.as_ref();
            client_id = sidecar.and_then(|s| s.get("client_id")).and_then(Value::as_str).unwrap_or("").to_owned();
            recovery_hash = recovery_hash
                .or_else(|| sidecar.and_then(|s| s.get("recovery_sha256")).and_then(Value::as_str).map(str::to_owned));
            stop_sha256 = sidecar.and_then(|s| s.get("stop_sha256")).and_then(Value::as_str).map(str::to_owned);
            stop_final = sidecar.and_then(|s| s.get("stop_final_sample_count")).and_then(Value::as_u64);
            idempotency_hash = idempotency_hash.or_else(|| {
                sidecar.and_then(|s| s.get("idempotency_sha256")).and_then(Value::as_str).map(str::to_owned)
            });
            revision = sidecar.map_or(0, |s| u64_of(s, "revision", 0));
            pending_event = sidecar.and_then(|s| s.get("pending_event")).filter(|v| v.is_object()).cloned();
        } else if let Some(client) = owner_client {
            client_id = client.to_owned();
        }
        let mut record = Lease::new(recording_id, generation, &client_id, None);
        record.recovery_hash = recovery_hash;
        record.stop_sha256 = stop_sha256;
        record.stop_final_sample_count = stop_final;
        record.idempotency_hash = idempotency_hash;
        record.revision = revision;
        if let Some(event) = pending_event {
            record.pending_reason = event.get("reason").and_then(Value::as_str).map(str::to_owned);
            record.pending_event = Some(event);
            record.state_pending = true;
            st.pending_states.insert(recording_id.to_owned());
        }
        if let Some(idempotency) = record.idempotency_hash.clone() {
            let title = document.get("title").and_then(Value::as_str).map(str::to_owned);
            if let Some(recovery) = record.recovery_hash.clone() {
                st.idempotent
                    .entry(idempotency)
                    .or_insert_with(|| (recording_id.to_owned(), record.client_id.clone(), title, recovery));
            } else {
                // A persisted key without a client capability cannot be replayed or proven. Withdraw it
                // permanently for this process so a create can never duplicate its recording.
                self.withdraw_locked(st, &idempotency);
            }
        }
        st.records.insert(recording_id.to_owned(), record.clone());
        Ok(record)
    }

    /// The registry's self-reported client label for a stream, never a caller-supplied one.
    fn registry_client(&self, stream_id: &str) -> Result<Option<String>> {
        let Some(streams) = &self.streams else { return Ok(None) };
        if !streams.has_stream(stream_id) {
            return Err(fail(STREAM_CLOSED, "the event stream is not connected; reconnect first", 409));
        }
        match streams.view_for(stream_id) {
            ViewLookup::Unsupported => Ok(None),
            ViewLookup::Missing => Err(fail(
                STREAM_UNBOUND,
                "the event stream has no reported client label; report its view and retry",
                409,
            )),
            ViewLookup::Client(client_id) => {
                if !printable_ascii(&client_id, 1, 128) {
                    return Err(fail(STREAM_UNBOUND, "the event stream's client label is invalid", 409));
                }
                Ok(Some(client_id))
            }
        }
    }

    fn check_owner(&self, record: &Lease, client_id: Option<&str>, stream_id: Option<&str>) -> Result<()> {
        if client_id.is_some_and(|c| !record.client_id.is_empty() && c != record.client_id) {
            return Err(fail(NOT_OWNER, "this client does not own the recording", 403));
        }
        if let Some(stream_id) = stream_id
            && let Some(registry_client) = self.registry_client(stream_id)?
            && registry_client != record.client_id
        {
            return Err(fail(NOT_OWNER, "the event stream reports a different client label", 403));
        }
        Ok(())
    }

    fn require_lease(&self, record: &Lease, lease: &str, client_id: Option<&str>) -> Result<()> {
        if !record.active() {
            return Err(fail(LEASE_EXPIRED, "the capture lease is no longer valid", 409));
        }
        if !matches(lease, record.lease_hash.as_deref()) {
            return Err(fail(INVALID_LEASE, "the capture lease is invalid", 403));
        }
        if client_id.is_some_and(|c| !record.client_id.is_empty() && c != record.client_id) {
            return Err(fail(NOT_OWNER, "this client does not own the recording", 403));
        }
        Ok(())
    }

    fn require_active(
        &self,
        record: &Lease,
        lease: &str,
        stream_id: Option<&str>,
        client_id: Option<&str>,
    ) -> Result<()> {
        self.require_lease(record, lease, client_id)?;
        let mut bound_stream = record.stream_id.clone();
        if let Some(stream_id) = stream_id {
            if bound_stream.as_deref().is_some_and(|b| b != stream_id) {
                return Err(fail(NOT_OWNER, "this event stream is not the one bound to the capture", 403));
            }
            bound_stream = Some(stream_id.to_owned());
        }
        if record.detached_at.is_some() {
            // The caller reports the detach and the documented grace/rebind path; the registry no longer
            // has the old stream, so do not turn the expected detach into a generic stream_closed error.
            return Ok(());
        }
        if let Some(stream_id) = bound_stream
            && let Some(registry_client) = self.registry_client(&stream_id)?
            && registry_client != record.client_id
        {
            return Err(fail(NOT_OWNER, "the event stream reports a different client label", 403));
        }
        Ok(())
    }

    fn require_recovery(&self, record: &Lease, token: &str, client_id: &str, stream_id: Option<&str>) -> Result<()> {
        if record.recovery_hash.is_none() {
            return Err(fail(RECOVERY_UNAVAILABLE, "this recording has no recoverable spool capability", 403));
        }
        if !matches(token, record.recovery_hash.as_deref()) {
            return Err(fail(INVALID_LEASE, "the recovery token is invalid", 403));
        }
        if !record.client_id.is_empty() && client_id != record.client_id {
            return Err(fail(NOT_OWNER, "this client does not own the recording", 403));
        }
        if let Some(stream_id) = stream_id
            && let Some(registry_client) = self.registry_client(stream_id)?
            && registry_client != record.client_id
        {
            return Err(fail(NOT_OWNER, "the event stream reports a different client label", 403));
        }
        Ok(())
    }

    fn sweep_locked(&self, st: &mut ServiceState, now: f64) -> Result<Vec<Value>> {
        let expired = self.expire_due_locked(st, now);
        self.flush_pending_locked(st, now);
        self.process_tombstones_locked(st);
        Ok(expired)
    }

    fn expire_due_locked(&self, st: &mut ServiceState, now: f64) -> Vec<Value> {
        let Some(active) = st.active.clone() else { return Vec::new() };
        let Some(record) = st.records.get(&active).cloned() else {
            st.active = None;
            return Vec::new();
        };
        if !record.active() {
            st.active = None;
            return Vec::new();
        }
        if now < record.deadline() {
            return Vec::new();
        }
        let reason = if record.detached_at.is_some() { "stream_detached" } else { "lease_expired" };
        vec![self.expire_locked(st, &mut record.clone(), reason)]
    }

    fn expire_locked(&self, st: &mut ServiceState, record: &mut Lease, reason: &str) -> Value {
        let recording_id = record.recording_id.clone();
        record.lease_hash = None;
        record.lease_token = None;
        record.stream_id = None;
        record.detached_at = None;
        record.expires_at = 0.0;
        record.state_pending = false;
        record.pending_event = None;
        st.pending_states.remove(&recording_id);
        if st.active.as_deref() == Some(recording_id.as_str()) {
            st.active = None;
        }
        let state = match self.store.reconcile(&recording_id) {
            Ok(state) => state.document(),
            Err(error) => {
                tracing::warn!("recorder lease expiry reconciliation failed for {recording_id}: {error}");
                match self.store.get(&recording_id) {
                    Ok(state) => state.document(),
                    Err(_) => record.last_document.clone().unwrap_or_else(|| {
                        json!({
                            "id": recording_id,
                            "created_at": "",
                            "owner": {"client_id": record.client_id},
                            "generation": record.generation,
                            "format": {},
                            "capture_state": "interrupted",
                            "final_sample_count": null,
                            "sealed": false,
                            "title": null,
                            "revision": 0,
                            "durable_offset": 0,
                            "durable_bytes": 0,
                            "chunks": 0,
                            "next_sequence": 0,
                            "holes": [],
                            "problems": [],
                        })
                    }),
                }
            }
        };
        record.capture_override =
            if text_of(&state, "capture_state", "") == "recording" { Some("interrupted".into()) } else { None };
        if let Err(error) = self.publish_state_locked(st, record, &state, true, Some(reason)) {
            tracing::warn!("recorder expiry state event failed for {recording_id}: {error}");
        }
        let end_offset = state
            .get("final_sample_count")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| u64_of(&state, "durable_offset", 0));
        let capture_state =
            record.capture_override.clone().unwrap_or_else(|| text_of(&state, "capture_state", "interrupted"));
        self.scheduler_hook(|s| {
            s.capture_ended(&recording_id, u64_of(&state, "generation", record.generation), end_offset, &capture_state)
        });
        let public = self.public(record, &state);
        st.records.insert(recording_id, record.clone());
        public
    }

    fn flush_pending_locked(&self, st: &mut ServiceState, now: f64) {
        let Some(bus) = self.bus.clone() else { return };
        if st.pending_states.is_empty() {
            return;
        }
        let ids: Vec<String> = st.pending_states.iter().take(MAX_PENDING_STATES).cloned().collect();
        for recording_id in ids {
            let Some(mut record) = st.records.get(&recording_id).cloned() else {
                st.pending_states.remove(&recording_id);
                continue;
            };
            if !record.state_pending {
                st.pending_states.remove(&recording_id);
                continue;
            }
            if let Some(event) = record.pending_event.clone() {
                // Retry the event a failed bus publish left behind; do not replace it with a later state
                // until this one has been delivered or superseded by a forced transition.
                if let Err(error) =
                    bus.publish("recorder.state", event, Publish { session_id: None, turn_id: None, durable: true })
                {
                    tracing::warn!("recorder state publish still failing for {recording_id}: {error}");
                    continue;
                }
                record.pending_event = None;
                record.state_pending = false;
                record.pending_reason = None;
                st.pending_states.remove(&recording_id);
                self.write_sidecar_best_effort(&record);
                st.records.insert(recording_id, record);
                continue;
            }
            if record.last_state_at.is_some_and(|at| now - at < STATE_MIN_INTERVAL_SECONDS) {
                continue;
            }
            let state = match self.store.get(&recording_id) {
                Ok(state) => state.document(),
                Err(_) => {
                    st.pending_states.remove(&recording_id);
                    record.state_pending = false;
                    st.records.insert(recording_id, record);
                    continue;
                }
            };
            let reason = record.pending_reason.clone();
            let _ = self.publish_state_locked(st, &mut record, &state, false, reason.as_deref());
            st.records.insert(recording_id, record);
        }
    }

    /// Complete durable deletions and publish their events, then remove each tombstone.
    fn process_tombstones_locked(&self, st: &mut ServiceState) {
        let Some(bus) = self.bus.clone() else { return };
        for path in self.tombstone_paths().into_iter().take(MAX_DELETED_TOMBSTONES) {
            let Some((recording_id, generation)) = self.read_tombstone(&path) else {
                tracing::warn!("recorder deletion tombstone is unreadable: {}", path.display());
                continue;
            };
            if st.records.get(&recording_id).is_some_and(Lease::active) {
                // A deletion intent for an active capture is not completed implicitly.
                continue;
            }
            if let Err(error) = self.store.delete(&recording_id) {
                tracing::warn!("recorder tombstone deletion failed for {recording_id}: {error}");
                continue;
            }
            self.forget(st, &recording_id);
            // At-least-once: a crash after this publish and before unlink republishes the same
            // (id, generation); consumers must treat duplicate deletions as no-ops.
            let data = json!({"id": recording_id, "generation": generation});
            if let Err(error) =
                bus.publish("recorder.deleted", data, Publish { session_id: None, turn_id: None, durable: true })
            {
                tracing::warn!("recorder deleted event publish still failing for {recording_id}: {error}");
                return;
            }
            if let Some(parent) = path.parent()
                && path.exists()
                && (std::fs::remove_file(&path).is_err() || fsx::fsync_dir(parent).is_err())
            {
                tracing::warn!("recorder tombstone cleanup failed for {recording_id}");
            }
        }
    }

    fn publish_state_locked(
        &self,
        st: &mut ServiceState,
        record: &mut Lease,
        state: &Value,
        force: bool,
        reason: Option<&str>,
    ) -> Result<Option<Value>> {
        let now = self.monotonic_now();
        if !force
            && record.pending_event.is_none()
            && record.last_state_at.is_some_and(|at| now - at < STATE_MIN_INTERVAL_SECONDS)
        {
            record.state_pending = true;
            if let Some(reason) = reason {
                record.pending_reason = Some(reason.to_owned());
            }
            st.pending_states.insert(record.recording_id.clone());
            return Ok(None);
        }
        let document = self.observe(record, state);
        record.revision += 1;
        record.last_state_at = Some(now);
        let mut data = json!({
            "id": record.recording_id,
            "generation": u64_of(&document, "generation", record.generation),
            "revision": record.revision,
            "capture_state": document.get("capture_state").cloned().unwrap_or(json!("interrupted")),
            "transcription_state": record.transcription_state,
            "transcription": {
                "state": record.transcription_state,
                "progress": Value::Object(record.transcription_progress.clone()),
            },
            "transcription_progress": Value::Object(record.transcription_progress.clone()),
            "transcript_revision": record.transcription_progress.get("transcript_revision").cloned().unwrap_or(Value::Null),
            "active": record.active(),
            "durable_offset": u64_of(&document, "durable_offset", 0),
            "durable_bytes": u64_of(&document, "durable_bytes", 0),
            "chunks": u64_of(&document, "chunks", 0),
            "final_sample_count": document.get("final_sample_count").cloned().unwrap_or(Value::Null),
            "title": document.get("title").cloned().unwrap_or(Value::Null),
            "complete": complete(&document),
            "holes": document.get("holes").and_then(Value::as_array).map_or(0, Vec::len),
            "lag_seconds": null,
        });
        if let Some(reason) = reason
            && let Some(map) = data.as_object_mut()
        {
            map.insert("reason".into(), reason.into());
        }
        let Some(bus) = self.bus.clone() else {
            record.pending_event = None;
            record.state_pending = false;
            record.pending_reason = None;
            st.pending_states.remove(&record.recording_id);
            self.write_sidecar_best_effort(record);
            return Ok(None);
        };
        // Best-effort durable state outbox: persist the exact event before publishing.
        record.pending_event = Some(data.clone());
        record.state_pending = true;
        record.pending_reason = reason.map(str::to_owned);
        st.pending_states.insert(record.recording_id.clone());
        self.write_sidecar_best_effort(record);
        match bus.publish("recorder.state", data, Publish { session_id: None, turn_id: None, durable: true }) {
            Err(error) => {
                tracing::warn!("recorder state event publish failed for {}: {error}", record.recording_id);
                Ok(None)
            }
            Ok(event) => {
                record.pending_event = None;
                record.state_pending = false;
                record.pending_reason = None;
                st.pending_states.remove(&record.recording_id);
                self.write_sidecar_best_effort(record);
                Ok(Some(event))
            }
        }
    }

    fn observe(&self, record: &mut Lease, state: &Value) -> Value {
        let mut document = state.clone();
        if let Some(over) = &record.capture_override
            && let Some(map) = document.as_object_mut()
        {
            map.insert("capture_state".into(), over.as_str().into());
        }
        record.last_document = Some(document.clone());
        document
    }

    fn public(&self, record: &mut Lease, state: &Value) -> Value {
        let document = self.observe(record, state);
        let client_id =
            document.get("owner").and_then(|o| o.get("client_id")).and_then(Value::as_str).map(str::to_owned);
        let mut map = document.as_object().cloned().unwrap_or_default();
        map.insert(
            "owner".into(),
            match client_id {
                Some(client) => json!({"client_id": client}),
                None => json!({}),
            },
        );
        map.remove("free_seconds");
        let now = self.monotonic_now();
        let active = record.active();
        map.insert("active".into(), active.into());
        map.insert("stream_detached".into(), (active && record.detached_at.is_some()).into());
        map.insert(
            "lease_expires_in".into(),
            if active { json!(round3((record.deadline() - now).max(0.0))) } else { Value::Null },
        );
        map.insert("event_revision".into(), record.revision.into());
        map.insert("transcription_state".into(), record.transcription_state.clone().into());
        map.insert(
            "transcription".into(),
            json!({"state": record.transcription_state, "progress": Value::Object(record.transcription_progress.clone())}),
        );
        map.insert("transcription_progress".into(), Value::Object(record.transcription_progress.clone()));
        map.insert(
            "transcript_revision".into(),
            record.transcription_progress.get("transcript_revision").cloned().unwrap_or(Value::Null),
        );
        let is_complete = complete(&Value::Object(map.clone()));
        map.insert("complete".into(), is_complete.into());
        let final_count = map.get("final_sample_count").and_then(Value::as_u64);
        map.insert(
            "missing_samples".into(),
            match final_count {
                Some(last) => json!(last.saturating_sub(u64_of(&Value::Object(map.clone()), "durable_offset", 0))),
                None => Value::Null,
            },
        );
        Value::Object(map)
    }

    fn create_response(&self, record: &Lease, state: &Value, replayed: bool, free_seconds: Option<Value>) -> Value {
        let mut record = record.clone();
        let document = self.public(&mut record, state);
        let mut map = document.as_object().cloned().unwrap_or_default();
        let lease_token = if record.active() { record.lease_token.clone() } else { None };
        let active = record.active();
        let capture_state = map.get("capture_state").cloned().unwrap_or(json!("interrupted"));
        map.insert("lease_token".into(), lease_token.clone().map_or(Value::Null, Value::String));
        map.insert("lease".into(), lease_token.map_or(Value::Null, Value::String));
        // Core never holds the client capability, so it can never return it; the marker tells a stale
        // client that expected a Core-generated token to fail loudly instead of spooling nothing.
        map.insert("recovery_token".into(), Value::Null);
        map.insert("recovery".into(), json!("client"));
        map.insert("idempotent".into(), replayed.into());
        map.insert("replay_state".into(), if active { json!("active") } else { capture_state });
        map.insert("recoverable".into(), false.into());
        map.insert("tokens_reissued".into(), (replayed && active).into());
        let free = free_seconds.or_else(|| self.store.free_seconds().ok().map(|s| json!(s)));
        map.insert("free_seconds".into(), free.unwrap_or(Value::Null));
        Value::Object(map)
    }

    /// An idempotent create replay whose raw tokens are no longer safe to reissue.
    fn replay_response(&self, record: &Lease, state: &Value) -> Value {
        let mut record = record.clone();
        let document = self.public(&mut record, state);
        let mut map = document.as_object().cloned().unwrap_or_default();
        let capture_state = map.get("capture_state").cloned().unwrap_or(json!("interrupted"));
        let sealed = map.get("sealed").and_then(Value::as_bool).unwrap_or(false);
        let active = record.active();
        let complete = map.get("complete").and_then(Value::as_bool).unwrap_or(false);
        map.insert("lease_token".into(), Value::Null);
        map.insert("lease".into(), Value::Null);
        map.insert("recovery_token".into(), Value::Null);
        map.insert("recovery".into(), json!("client"));
        map.insert("idempotent".into(), true.into());
        map.insert("replay_state".into(), capture_state.clone());
        let recoverable = capture_state == "interrupted" || (!sealed && !active) || (sealed && !complete);
        map.insert("recoverable".into(), recoverable.into());
        map.insert("tokens_reissued".into(), false.into());
        map.insert("free_seconds".into(), self.store.free_seconds().ok().map_or(Value::Null, |s| json!(s)));
        Value::Object(map)
    }

    fn release_active(&self, st: &mut ServiceState, record: &mut Lease) {
        record.lease_hash = None;
        record.lease_token = None;
        record.stream_id = None;
        record.detached_at = None;
        record.expires_at = 0.0;
        record.state_pending = false;
        record.pending_reason = None;
        record.pending_event = None;
        st.pending_states.remove(&record.recording_id);
        if st.active.as_deref() == Some(record.recording_id.as_str()) {
            st.active = None;
        }
    }

    fn forget(&self, st: &mut ServiceState, recording_id: &str) {
        st.records.remove(recording_id);
        st.pending_states.remove(recording_id);
        if st.active.as_deref() == Some(recording_id) {
            st.active = None;
        }
        st.idempotent.retain(|_, entry| entry.0 != recording_id);
    }

    // -- private sidecar (hash only, never a raw token) -------------------------------------------------------

    fn sidecar_path(&self, recording_id: &str) -> PathBuf {
        self.store.root.join(recording_id).join(SIDECAR_NAME)
    }

    fn sidecar_document(&self, record: &Lease) -> Value {
        json!({
            "version": SIDECAR_VERSION,
            "id": record.recording_id,
            "generation": record.generation,
            "client_id": record.client_id,
            "recovery_sha256": record.recovery_hash,
            "stop_sha256": record.stop_sha256,
            "stop_final_sample_count": record.stop_final_sample_count,
            "idempotency_sha256": record.idempotency_hash,
            "pending_event": record.pending_event,
            "revision": record.revision,
        })
    }

    fn atomic_write_private(&self, path: &Path, payload: &[u8]) -> Result<()> {
        let parent = path.parent().unwrap_or(Path::new("."));
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
        let temporary = parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), nx_base::ids::token_hex(4)));
        let result = fsx::write_new(&temporary, payload)
            .and_then(|()| fsx::rename(&temporary, path))
            .and_then(|()| fsx::fsync_dir(parent));
        fsx::unlink_quietly(&temporary);
        result
    }

    fn write_sidecar(&self, record: &Lease) -> Result<()> {
        let payload = crate::store::canonical_line(&self.sidecar_document(record));
        self.atomic_write_private(&self.sidecar_path(&record.recording_id), &payload)
    }

    fn write_sidecar_best_effort(&self, record: &Lease) {
        if let Err(error) = self.write_sidecar(record) {
            // Capture and the durable audio range do not depend on the revision/capability hint; a later
            // create/stop writes it again.
            tracing::warn!("recorder lease sidecar write failed for {}: {error}", record.recording_id);
        }
    }

    fn private_directory(&self, path: &Path) -> Result<PathBuf> {
        fsx::private_directory(path, false)
    }

    fn outbox_dir(&self) -> Result<PathBuf> {
        let root = self.private_directory(&self.store.root)?;
        let path = root.join(OUTBOX_DIR);
        if fsx::lstat(&path)?.is_none() {
            std::fs::create_dir(&path)?;
            fsx::chmod(&path, fsx::PRIVATE_DIR_MODE)?;
            fsx::fsync_dir(&root)?;
        }
        self.private_directory(&path)
    }

    fn tombstone_paths(&self) -> Vec<PathBuf> {
        let directory = self.store.root.join(OUTBOX_DIR);
        if self.private_directory(&directory).is_err() {
            return Vec::new();
        }
        let Ok(entries) = std::fs::read_dir(&directory) else { return Vec::new() };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
            .filter(|entry| {
                let name = entry.file_name();
                name.to_str().and_then(|n| n.strip_suffix(".json")).is_some_and(|id| fsx::is_hex(id, 32))
            })
            .map(|entry| entry.path())
            .collect();
        paths.sort();
        paths
    }

    fn write_tombstone(&self, recording_id: &str, generation: u64) -> Result<()> {
        let directory = self.outbox_dir()?;
        let path = directory.join(format!("{recording_id}.json"));
        if !path.exists() && self.tombstone_paths().len() >= MAX_DELETED_TOMBSTONES {
            return Err(RecorderError::new(ErrorKind::Io, "recorder_error", "recorder deletion outbox is full"));
        }
        let payload = crate::store::canonical_line(&json!({
            "version": TOMBSTONE_VERSION,
            "id": recording_id,
            "generation": generation,
        }));
        self.atomic_write_private(&path, &payload)
    }

    fn read_tombstone(&self, path: &Path) -> Option<(String, u64)> {
        let recording_id = path.file_stem()?.to_str()?.to_owned();
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path).ok()?;
        let info = file.metadata().ok()?;
        if !info.is_file() || info.size() > MAX_TOMBSTONE_BYTES as u64 {
            return None;
        }
        if info.uid() != fsx::uid() || info.mode() & 0o7777 != 0o600 {
            return None;
        }
        let mut file = file;
        let raw = fsx::read_limited(&mut file, MAX_TOMBSTONE_BYTES).ok()??;
        let payload: Value = serde_json::from_slice(&raw).ok()?;
        if payload.get("version").and_then(Value::as_u64) != Some(TOMBSTONE_VERSION)
            || payload.get("id").and_then(Value::as_str) != Some(recording_id.as_str())
        {
            return None;
        }
        let generation = payload.get("generation").and_then(Value::as_u64)?;
        Some((recording_id, generation))
    }

    fn remove_tombstone_best_effort(&self, recording_id: &str) {
        let parent = self.store.root.join(OUTBOX_DIR);
        let path = parent.join(format!("{recording_id}.json"));
        if std::fs::remove_file(&path).is_ok()
            && let Err(error) = fsx::fsync_dir(&parent)
        {
            tracing::warn!("recorder tombstone cleanup failed for {recording_id}: {error}");
        }
    }

    fn read_sidecar(&self, recording_id: &str) -> Option<Value> {
        let path = self.sidecar_path(recording_id);
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&path).ok()?;
        let info = file.metadata().ok()?;
        if !info.is_file() || info.size() > MAX_SIDECAR_BYTES as u64 {
            return None;
        }
        let mut file = file;
        let raw = fsx::read_limited(&mut file, MAX_SIDECAR_BYTES).ok()??;
        let payload: Value = serde_json::from_slice(&raw).ok()?;
        let map = payload.as_object()?;
        if map.get("version").and_then(Value::as_u64) != Some(SIDECAR_VERSION) {
            return None;
        }
        if map.get("id").and_then(Value::as_str) != Some(recording_id) {
            return None;
        }
        if map.get("generation").and_then(Value::as_i64).is_none()
            || map.get("revision").and_then(Value::as_i64).is_none()
        {
            return None;
        }
        let client_id = map.get("client_id").and_then(Value::as_str)?;
        if client_id.chars().count() > MAX_CLIENT_ID {
            return None;
        }
        let hex_or_none = |key: &str| match map.get(key) {
            None | Some(Value::Null) => true,
            Some(v) => v.as_str().is_some_and(|s| fsx::is_hex(s, 64)),
        };
        if !hex_or_none("recovery_sha256") || !hex_or_none("stop_sha256") || !hex_or_none("idempotency_sha256") {
            return None;
        }
        match map.get("stop_final_sample_count") {
            None | Some(Value::Null) => {}
            Some(v) if v.as_u64().is_some() => {}
            Some(_) => return None,
        }
        match map.get("pending_event") {
            None | Some(Value::Null) => {}
            Some(v) if v.is_object() => {}
            Some(_) => return None,
        }
        Some(payload)
    }
}

fn sealed_generation(sealed: &Value, fallback: u64) -> u64 {
    u64_of(sealed, "generation", fallback)
}

fn sealed_end(sealed: &Value) -> u64 {
    sealed.get("final_sample_count").and_then(Value::as_u64).unwrap_or(0)
}

/// The service as the host sees it.
impl crate::host::HostService for RecorderService {
    fn startup(&self) -> Result<()> {
        RecorderService::startup(self).map(|_| ())
    }
    fn sweep(&self) -> Result<()> {
        RecorderService::sweep(self).map(|_| ())
    }
    fn on_stream_detached(&self, stream_id: &str) -> Result<()> {
        RecorderService::on_stream_detached(self, stream_id);
        Ok(())
    }
    fn has_stream(&self, stream_id: &str) -> bool {
        self.streams.as_ref().is_none_or(|streams| streams.has_stream(stream_id))
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
