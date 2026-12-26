//! Bounded retention for diagnostics, without destroying recovery evidence (`retention.py`).
//!
//! Conversation, turn context and snapshots are canonical and go only with their session. Execution records
//! are evidence, kept until resolved and then by their own age rules. Heavy wire payloads expire: at most an
//! hour after a successful turn, 24 hours after a failed one, sooner over a soft byte budget. Finished session
//! diagnostics compact with an announcement. Maintenance is bounded and resumable.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nx_base::time::now;
use nx_types::{CancellationToken, EventSink, Publish};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::bus::Bus;
use crate::db::{lock, marks};
use crate::error::Result;
use crate::threads::Store;

pub const MIB: i64 = 1024 * 1024;
/// Old tool rows whose output copy one pass clears.
const TOOL_OUTPUT_BATCH: usize = 25;
/// Older user messages whose inline images one pass moves to the artifact store.
const IMAGE_MESSAGE_BATCH: usize = 4;
/// Updating each wire event can trigger expensive body cleanup under the writer lock.
const WIRE_EXPIRY_CHUNK: usize = 10;
const LOCK_CHUNK: usize = 100;
const PRUNE_CHUNK: usize = 500;
/// Pause between store calls: the lock is not fair, so a writer that retakes it at once can starve a waiter.
const BREATHE: Duration = Duration::from_millis(2);
/// Cursor windows walked per pass by each of the one-time migrations.
const SCAN_WINDOWS: usize = 16;
/// Free pages returned per writer-lock hold.
const RECLAIM_STEP_PAGES: i64 = 100;

macro_rules! settings {
    ($($name:ident: $type:ty = $default:expr),* $(,)?) => {
        #[derive(Clone, Debug, PartialEq)]
        pub struct Settings {
            $(pub $name: $type,)*
            /// Read from the environment, which changes how Python writes some of the numbers.
            pub from_env: bool,
        }

        impl Default for Settings {
            fn default() -> Self {
                Self { $($name: $default,)* from_env: false }
            }
        }

        impl Settings {
            /// `asdict`, in field order.
            pub fn to_json(&self) -> Value {
                let mut out = serde_json::Map::new();
                $(
                    let value = Value::from(self.$name);
                    out.insert(stringify!($name).into(), self.as_python(stringify!($name), value));
                )*
                Value::Object(out)
            }
        }
    };
}

settings! {
    event_age_seconds: f64 = 14.0 * 24.0 * 3600.0,
    event_bytes: i64 = 256 * MIB,
    wire_success_seconds: f64 = 3600.0,
    wire_failure_seconds: f64 = 24.0 * 3600.0,
    wire_bytes: i64 = 256 * MIB,
    wire_debug_seconds: f64 = 0.0,
    turn_age_seconds: f64 = 30.0 * 24.0 * 3600.0,
    keep_turns_per_session: usize = 200,
    mutation_lifetime: f64 = 7.0 * 24.0 * 3600.0,
    interval_seconds: f64 = 60.0,
    batch_size: usize = 2000,
    event_batches: usize = 4,
    catchup_delay_seconds: f64 = 0.05,
    announce_seconds: f64 = 60.0,
    session_idle_seconds: f64 = 86400.0,
    reclaim_threshold_bytes: i64 = 8 * MIB,
    reclaim_pages: i64 = 1000,
    startup_delay_seconds: f64 = 5.0,
    chunk_rows: usize = 200,
    wal_truncate_bytes: i64 = 32 * MIB,
}

impl Settings {
    /// Python keeps whichever type made the value: the dataclass defaults written as integers stay integers,
    /// `from_env` reads floats, and its `max(floor, value)` returns an integer floor when the value is at it.
    fn as_python(&self, name: &str, value: Value) -> Value {
        let Some(number) = value.as_f64().filter(|n| value.is_f64() && n.fract() == 0.0) else { return value };
        let integer = if self.from_env {
            match name {
                "session_idle_seconds" | "startup_delay_seconds" => false,
                "interval_seconds" => number == 1.0,
                _ => number == 0.0,
            }
        } else {
            matches!(
                name,
                "event_age_seconds"
                    | "wire_success_seconds"
                    | "wire_failure_seconds"
                    | "turn_age_seconds"
                    | "mutation_lifetime"
                    | "session_idle_seconds"
            )
        };
        if integer { Value::from(number as i64) } else { value }
    }

    pub fn from_env() -> Settings {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Settings {
        let number = |name: &str, default: f64, floor: f64| match get(name) {
            None => default.max(floor),
            Some(text) => match text.trim().parse::<f64>() {
                Ok(value) if value.is_finite() => value.max(floor),
                _ => default,
            },
        };
        let day = 24.0 * 3600.0;
        let mib = MIB as f64;
        Settings {
            from_env: true,
            event_age_seconds: number("NEXUS10_EVENT_RETENTION_DAYS", 14.0, 0.0) * day,
            event_bytes: number("NEXUS10_EVENT_RETENTION_BYTES", 256.0 * mib, 0.0) as i64,
            wire_success_seconds: number("NEXUS10_WIRE_SUCCESS_RETENTION_SECONDS", 3600.0, 0.0),
            wire_failure_seconds: number("NEXUS10_WIRE_FAILURE_RETENTION_SECONDS", day, 0.0),
            wire_bytes: number("NEXUS10_WIRE_PAYLOAD_BYTES", 256.0 * mib, 0.0) as i64,
            wire_debug_seconds: number("NEXUS10_WIRE_DEBUG_RETENTION_DAYS", 0.0, 0.0) * day,
            turn_age_seconds: number("NEXUS10_TURN_RETENTION_DAYS", 30.0, 0.0) * day,
            keep_turns_per_session: number("NEXUS10_KEEP_TURNS", 200.0, 0.0) as usize,
            mutation_lifetime: number("NEXUS10_MUTATION_RETENTION_DAYS", 7.0, 0.0) * day,
            interval_seconds: number("NEXUS10_RETENTION_INTERVAL_SECONDS", 60.0, 1.0).min(60.0),
            batch_size: number("NEXUS10_RETENTION_BATCH_SIZE", 2000.0, 1.0) as usize,
            event_batches: number("NEXUS10_RETENTION_EVENT_BATCHES", 4.0, 1.0) as usize,
            catchup_delay_seconds: number("NEXUS10_RETENTION_CATCHUP_DELAY_SECONDS", 0.05, 0.0),
            session_idle_seconds: number("NEXUS10_SESSION_EVENT_IDLE_SECONDS", 86400.0, 0.0),
            reclaim_threshold_bytes: number("NEXUS10_RECLAIM_THRESHOLD_BYTES", 8.0 * mib, 0.0) as i64,
            reclaim_pages: number("NEXUS10_RECLAIM_PAGES", 1000.0, 0.0) as i64,
            startup_delay_seconds: number("NEXUS10_RETENTION_STARTUP_DELAY_SECONDS", 5.0, 0.0),
            chunk_rows: number("NEXUS10_RETENTION_CHUNK_ROWS", 200.0, 1.0) as usize,
            wal_truncate_bytes: number("NEXUS10_WAL_TRUNCATE_BYTES", 32.0 * mib, 0.0) as i64,
            announce_seconds: number("NEXUS10_RETENTION_ANNOUNCE_SECONDS", 60.0, 0.0),
        }
    }
}

/// What retention needs from the runtime.
#[async_trait]
pub trait RetentionHost: Send + Sync {
    /// Sessions with a running turn or a pending question.
    fn busy_sessions(&self) -> HashSet<String>;
    /// Compaction ended this session's diagnostic history (disarm its cache refresh).
    async fn session_compacted(&self, session_id: &str);
}

#[derive(Default)]
struct Status {
    last_run: Option<f64>,
    last_duration_ms: f64,
    last_summary: Option<Value>,
    last_error: Option<String>,
    last_announce: Option<f64>,
}

pub struct Retention {
    store: Store,
    bus: Bus,
    pub settings: Settings,
    wake: Notify,
    status: Mutex<Status>,
}

struct Pass {
    summary: Value,
    deliveries: Vec<Value>,
}

fn int(value: &Value) -> i64 {
    value.as_i64().unwrap_or(0)
}

fn flag(value: &Value) -> bool {
    value.as_bool().unwrap_or(false)
}

fn breathe(breathed: &mut Instant) {
    if breathed.elapsed() >= BREATHE * 2 {
        std::thread::sleep(BREATHE);
        *breathed = Instant::now();
    }
}

/// Run a windowed migration until it finds work or the pass's window budget is spent.
fn walk(breathed: &mut Instant, mut step: impl FnMut() -> Result<usize>) -> Result<usize> {
    for _ in 0..SCAN_WINDOWS {
        let done = step()?;
        breathe(breathed);
        if done > 0 {
            return Ok(done);
        }
    }
    Ok(0)
}

/// The store work of one pass. Each store call takes the lock on its own. Blocks.
fn pass(store: &Store, settings: &Settings, extra: HashSet<String>) -> Result<Pass> {
    let at = now();
    let mut deliveries = Vec::new();
    let mut breathed = Instant::now();
    let batch = settings.batch_size;

    let indexes = store.db().ensure_payload_indexes(1)?;
    let migration = store.db().backfill_event_payloads(batch.min(500))?;
    breathe(&mut breathed);
    let deduplicated = store.db().deduplicate_requests(batch.min(10))?;
    breathe(&mut breathed);
    let turn_links = walk(&mut breathed, || store.db().backfill_wire_turn_ids(LOCK_CHUNK.min(batch), None))?;
    let tool_outputs = walk(&mut breathed, || store.db().dedupe_tool_outputs(TOOL_OUTPUT_BATCH.min(batch), None))?;
    let images = walk(&mut breathed, || store.db().externalize_message_images(IMAGE_MESSAGE_BATCH, None))?;

    let chunk = settings.chunk_rows.min(batch).clamp(1, LOCK_CHUNK);
    let (mut scheduled, mut unlinked) = (0, 0);
    for _ in 0..(batch / chunk).max(1) {
        let one = store.schedule_wire_expiry(
            settings.wire_success_seconds,
            settings.wire_failure_seconds,
            settings.wire_debug_seconds,
            chunk,
        )?;
        scheduled += int(&one["scheduled"]);
        unlinked += int(&one["unlinked"]);
        breathe(&mut breathed);
        if int(&one["scheduled"]) < chunk as i64 && int(&one["unlinked"]) < chunk as i64 {
            break;
        }
    }
    let mut protected = store.protected_sessions_snapshot()?;
    protected.extend(extra);
    let mut wire = json!({"expired": 0, "expired_bytes": 0, "wire_bytes": 0, "over_budget": false,
                          "blocked": false, "batches": 0});
    let expiry_chunk = chunk.min(WIRE_EXPIRY_CHUNK);
    for _ in 0..(batch / expiry_chunk).max(1) {
        let one = store.db().expire_wire_payloads(at, Some(settings.wire_bytes), &protected, expiry_chunk)?;
        for key in ["expired", "expired_bytes", "batches"] {
            wire[key] = (int(&wire[key]) + int(&one[key])).into();
        }
        for key in ["wire_bytes", "over_budget", "blocked"] {
            wire[key] = one[key].clone();
        }
        breathe(&mut breathed);
        if int(&one["expired"]) < expiry_chunk as i64 {
            break;
        }
    }
    if !flag(&wire["over_budget"]) {
        store.db().pressure_notified.set(false);
    }

    // LIMIT bounds candidate work; protected sessions are excluded in SQL so a busy old session cannot starve
    // unrelated finished ones.
    let mut compacted = Vec::new();
    let mut names: Vec<String> = protected.iter().cloned().collect();
    names.sort();
    let (skip, idle, event_batches) = (names.clone(), settings.session_idle_seconds, settings.event_batches);
    let candidates: Vec<String> = store.read_blocking(move |db| {
        use rusqlite::types::Value as Sql;
        let not_in = if skip.is_empty() { String::new() } else { format!(" and s.id not in ({})", marks(skip.len())) };
        let mut params = vec![Sql::from(at - idle)];
        params.extend(skip.into_iter().map(Sql::from));
        params.push((event_batches as i64).into());
        db.rows(
            &format!("select s.id from session s where (s.archived = 1 or s.updated <= ?){not_in} and exists (select 1 from event e where e.session_id = s.id and e.type != 'session.compacted') order by s.updated limit ?"),
            rusqlite::params_from_iter(params),
            |r| r.get(0),
        )
    })?;
    for session in candidates {
        let info = store.compact_session(&session, at, idle, &protected, LOCK_CHUNK.min(batch))?;
        breathe(&mut breathed);
        if let Some(mut info) = info {
            let event = info.as_object_mut().and_then(|o| o.shift_remove("event"));
            deliveries.extend(event.filter(|e| !e.is_null()));
            compacted.push(info);
        }
    }

    let pinned = |store: &Store| store.pinned_count();
    let mut events = json!({"removed": 0, "floor": store.db().log_floor()?, "head": store.db().log_head()?,
                            "protected": names, "pinned": pinned(store) > 0, "batches": 0, "retained_bytes": 0,
                            "over_budget": false});
    let prune_batch = PRUNE_CHUNK.min(batch).max(1);
    for _ in 0..settings.event_batches * (batch / prune_batch).max(1) {
        breathe(&mut breathed);
        let one = store.db().prune_events(
            at,
            Some(settings.event_age_seconds),
            Some(settings.event_bytes),
            &protected,
            prune_batch,
        )?;
        for key in ["removed", "batches"] {
            events[key] = (int(&events[key]) + int(&one[key])).into();
        }
        for key in ["floor", "head", "pinned", "retained_bytes", "over_budget"] {
            events[key] = one[key].clone();
        }
        if int(&one["removed"]) == 0 {
            break;
        }
    }
    let turns = store.db().prune_turns(at, settings.turn_age_seconds, settings.keep_turns_per_session)?;
    let mutations = store.db().prune_mutations(Some(at))?;
    let before = store.db().storage_inventory()?;
    let step = RECLAIM_STEP_PAGES.min(settings.reclaim_pages).max(1);
    let mut reclaim = store.db().reclaim_space(int(&before["free_bytes"]) < settings.reclaim_threshold_bytes, step)?;
    let mut pages = int(&reclaim["bounded_pages"]);
    while flag(&reclaim["performed"]) && pages + step <= settings.reclaim_pages {
        breathe(&mut breathed);
        let mut more = store.db().reclaim_space(false, step)?;
        if !flag(&more["performed"]) {
            break;
        }
        pages += int(&more["bounded_pages"]);
        more["before"] = reclaim["before"].clone();
        more["bounded_pages"] = pages.into();
        reclaim = more;
    }
    let inventory = store.db().storage_inventory()?;
    let worked = !compacted.is_empty()
        || deduplicated > 0
        || flag(&reclaim["performed"])
        || int(&indexes["built"]) > 0
        || int(&migration["rows"]) > 0
        || turn_links > 0
        || tool_outputs > 0
        || images > 0
        || scheduled > 0
        || unlinked > 0
        || int(&wire["expired"]) > 0
        || int(&events["removed"]) > 0
        || int(&turns["turns_removed"]) > 0
        || mutations > 0;
    let summary = json!({
        "at": at, "elapsed_ms": 0.0,
        "events": events, "wire": wire, "indexes": indexes, "migration": migration,
        "turn_links": turn_links, "deduplicated_requests": deduplicated, "tool_outputs": tool_outputs,
        "message_images": images,
        "compacted": compacted, "reclaim": reclaim,
        "scheduled": {"scheduled": scheduled, "unlinked": unlinked}, "turns": turns, "mutations": mutations,
        "storage": inventory,
        "blockers": {
            "protected_sessions": protected.len(),
            "pinned_ranges": pinned(store),
            "unmeasured_events": inventory["unmeasured_events"],
            "wire_over_budget": wire["over_budget"],
        },
        "worked": worked,
        "settings": settings.to_json(),
    });
    Ok(Pass { summary, deliveries })
}

impl Retention {
    pub fn new(store: Store, bus: Bus, settings: Settings) -> Self {
        Self { store, bus, settings, wake: Notify::new(), status: Mutex::default() }
    }

    /// A turn reached a terminal state; schedule its payload deadline soon.
    pub fn note_terminal(&self) {
        self.wake.notify_one();
    }

    /// Storage crossed a soft budget; run a bounded pass without waiting.
    pub fn note_pressure(&self) {
        self.wake.notify_one();
    }

    pub fn metrics(&self) -> Result<Value> {
        let storage = self.store.peek(|db| db.storage_inventory())?;
        let status = lock(&self.status);
        Ok(json!({"last_run": status.last_run,
                  "last_duration_ms": (status.last_duration_ms * 10.0).round_ties_even() / 10.0,
                  "last_error": status.last_error, "last": status.last_summary, "storage": storage}))
    }

    fn finish(&self, done: Pass, started: Instant) -> Result<Value> {
        let Pass { mut summary, deliveries } = done;
        for event in deliveries {
            self.bus.deliver_stored(event);
        }
        let at = summary["at"].as_f64().unwrap_or_else(now);
        let elapsed = (started.elapsed().as_secs_f64() * 10_000.0).round_ties_even() / 10.0;
        summary["elapsed_ms"] = elapsed.into();
        let announce = flag(&summary["worked"])
            || flag(&summary["wire"]["over_budget"])
            || flag(&summary["events"]["over_budget"]);
        let due = {
            let mut status = lock(&self.status);
            status.last_run = Some(at);
            status.last_duration_ms = elapsed;
            status.last_summary = Some(summary.clone());
            announce && status.last_announce.is_none_or(|last| at - last >= self.settings.announce_seconds)
        };
        if due {
            // A global, rate-limited record so a resyncing client can see why the floor moved.
            self.bus.publish_body(
                "log.retention",
                summary.clone(),
                Publish::default(),
                crate::events::Body::Unprepared,
            )?;
            lock(&self.status).last_announce = Some(at);
        }
        Ok(summary)
    }

    /// One bounded, resumable maintenance pass on the calling thread.
    pub fn run_once(&self, busy: HashSet<String>) -> Result<Value> {
        let started = Instant::now();
        let done = pass(&self.store, &self.settings, busy)?;
        self.finish(done, started)
    }

    /// The same pass with its SQLite work on the store's writer thread.
    pub async fn run_once_async(&self, host: &dyn RetentionHost) -> Result<Value> {
        let started = Instant::now();
        let (busy, settings) = (host.busy_sessions(), self.settings.clone());
        let done = self.store.steps(move |store| pass(store, &settings, busy)).await?;
        let summary = self.finish(done, started)?;
        for info in summary["compacted"].as_array().into_iter().flatten() {
            if let Some(session) = info["session_id"].as_str() {
                host.session_compacted(session).await;
            }
        }
        Ok(summary)
    }

    fn wal_idle(&self, idle: bool) {
        self.store.set_wal_truncate(idle.then_some(self.settings.wal_truncate_bytes.max(0) as u64));
    }

    /// The maintenance loop; returns when `cancel` fires.
    pub async fn run_forever(self: Arc<Self>, host: Arc<dyn RetentionHost>, cancel: CancellationToken) {
        let seconds = |s: f64| Duration::from_secs_f64(s.clamp(0.0, 1e9));
        let work = async {
            tokio::time::sleep(seconds(self.settings.startup_delay_seconds)).await;
            loop {
                loop {
                    self.wal_idle(false);
                    match self.run_once_async(host.as_ref()).await {
                        Ok(summary) => {
                            lock(&self.status).last_error = None;
                            if flag(&summary["worked"]) {
                                // Short batches with an explicit yield.
                                tokio::time::sleep(seconds(self.settings.catchup_delay_seconds)).await;
                            } else if flag(&summary["wire"]["over_budget"]) || flag(&summary["events"]["over_budget"]) {
                                // Pressure with nothing eligible: retry on a bounded backoff.
                                tokio::time::sleep(seconds(self.settings.interval_seconds.min(60.0))).await;
                            } else {
                                break;
                            }
                        }
                        Err(error) => {
                            tracing::error!("retention pass failed: {error}");
                            lock(&self.status).last_error = Some(error.to_string());
                            break;
                        }
                    }
                }
                // Wakes that arrived during the passes above are already served.
                let _ = futures::FutureExt::now_or_never(self.wake.notified());
                self.wal_idle(true);
                let _ = tokio::time::timeout(seconds(self.settings.interval_seconds), self.wake.notified()).await;
            }
        };
        tokio::select! {
            () = cancel.cancelled() => {}
            () = work => {}
        }
    }
}
