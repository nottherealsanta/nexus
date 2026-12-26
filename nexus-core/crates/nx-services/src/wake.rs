//! In-memory wake-word listener lease and global speech playback state.
//!
//! The wake listener is a small sibling of the recorder's capture lease: one client at a time may hold it, bound to a
//! connected event stream and a bearer token that Core stores only as a SHA-256 hash. Latest acquire wins (the client
//! that just gained focus), so a takeover replaces the previous holder. Leases expire after 20 s without a heartbeat
//! (nominal every 5 s); a detached stream gets the recorder's 20 s rebind grace before expiry. Nothing here is
//! persisted across a Core restart.
//!
//! All events are global and live-only: `wake.listener`, `wake.detected` and `voice.playback`. Public state and events
//! never contain the lease token or the bound stream id.
//!
//! The HTTP routes belong to the server: `GET/POST /api/wake/listener`, `.../heartbeat`, `.../release`,
//! `POST /api/wake`, `POST /api/wake/acknowledge` and `GET/POST /api/voice/playback` call the methods here, with
//! [`parse_body`] and [`text_field`] for their bodies.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use nx_types::{CoreError, EventSink, Publish};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::util::{Clock, lock, system_clock};

pub const LEASE_TTL_SECONDS: f64 = 20.0;
pub const DETACH_GRACE_SECONDS: f64 = 20.0;
pub const HEARTBEAT_SECONDS: f64 = 5.0;
pub const SWEEP_INTERVAL_SECONDS: f64 = 0.5;
pub const MAX_WAKE_JSON: usize = 64 * 1024;
pub const MAX_AT_LENGTH: usize = 128;
pub const PHRASES: [&str; 2] = ["nexus", "hey_nexus"];

type Result<T> = std::result::Result<T, CoreError>;

/// The server's connected event streams.
pub trait Streams: Send + Sync {
    fn has_stream(&self, stream_id: &str) -> bool;
    /// The view the stream reported: `{"client_id", ...}`, or null.
    fn view_for(&self, stream_id: &str) -> Value;
}

fn conflict(message: &str, code: &str) -> CoreError {
    CoreError::Conflict { message: message.into(), code: Some(code.into()), payload: None }
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Invalid(message.into())
}

/// Printable ASCII without spaces, `min..=max` long.
fn printable(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.len()) && value.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

fn identifier<'a>(value: &'a str, name: &str) -> Result<&'a str> {
    if printable(value, 1, 128) { Ok(value) } else { Err(invalid(format!("{name} must be 1-128 printable ASCII characters"))) }
}

fn token(value: &Value) -> Result<&str> {
    value.as_str().filter(|v| printable(v, 16, 512)).ok_or_else(|| invalid("token must be a valid wake listener token"))
}

fn hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn matches(token: &str, digest: &[u8; 32]) -> bool {
    hash(token).iter().zip(digest).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
}

fn random(buffer: &mut [u8]) -> Result<()> {
    getrandom::fill(buffer).map_err(|e| CoreError::Internal(e.to_string()))
}

/// A route's JSON body: empty is `{}`.
pub fn parse_body(raw: &[u8]) -> Result<Map<String, Value>> {
    if raw.len() > MAX_WAKE_JSON {
        return Err(invalid("request body too large"));
    }
    if raw.is_empty() {
        return Ok(Map::new());
    }
    match std::str::from_utf8(raw).ok().and_then(|t| nx_base::json::loads(t).ok()) {
        Some(Value::Object(body)) => Ok(body),
        Some(_) => Err(invalid("request body must be a JSON object")),
        None => Err(invalid("request body is not valid JSON")),
    }
}

pub fn text_field<'a>(body: &'a Map<String, Value>, name: &str) -> Result<&'a str> {
    body.get(name).and_then(Value::as_str).ok_or_else(|| invalid(format!("{name} must be a string")))
}

struct Listener {
    client_id: String,
    stream_id: String,
    token_hash: [u8; 32],
    acquired_at: f64,
    expires_at: f64,
    detached_at: Option<f64>,
}

impl Listener {
    fn deadline(&self) -> f64 {
        self.detached_at.map_or(self.expires_at, |at| at + DETACH_GRACE_SECONDS)
    }
}

type OnHold = Arc<dyn Fn(bool) + Send + Sync>;

#[derive(Default)]
struct State {
    listener: Option<Listener>,
    on_hold: Option<OnHold>,
    last_ack: Option<String>,
    /// stream id -> client id for streams now playing Nexus speech.
    playback: HashMap<String, String>,
}

/// One in-memory wake listener lease and the set of clients playing Nexus speech. The server calls
/// [`WakeService::on_stream_detached`] when a stream goes and runs [`WakeService::run`].
pub struct WakeService {
    events: Option<Arc<dyn EventSink>>,
    streams: Option<Arc<dyn Streams>>,
    clock: Clock,
    monotonic: Clock,
    state: Mutex<State>,
}

impl WakeService {
    pub fn new(events: Option<Arc<dyn EventSink>>, streams: Option<Arc<dyn Streams>>) -> Self {
        let start = Instant::now();
        Self::with_clocks(events, streams, system_clock(), Arc::new(move || start.elapsed().as_secs_f64()))
    }

    pub fn with_clocks(
        events: Option<Arc<dyn EventSink>>,
        streams: Option<Arc<dyn Streams>>,
        clock: Clock,
        monotonic: Clock,
    ) -> Self {
        Self { events, streams, clock, monotonic, state: Mutex::default() }
    }

    pub fn listener_state(&self) -> Value {
        let mut state = lock(&self.state);
        self.sweep_locked(&mut state);
        listener_json(&state)
    }

    /// Called when a listener lease is acquired (true) or released or expires (false). It must not call back here.
    pub fn set_hold_callback(&self, callback: Option<OnHold>) {
        lock(&self.state).on_hold = callback;
    }

    pub fn acquire(&self, client_id: &str, stream_id: &str) -> Result<Value> {
        let client_id = identifier(client_id, "client_id")?;
        let stream_id = identifier(stream_id, "stream_id")?;
        let mut state = lock(&self.state);
        let client_id = self.bound_client(client_id, stream_id)?;
        self.sweep_locked(&mut state);
        let was_held = state.listener.is_some();
        let mut bytes = [0u8; 32];
        random(&mut bytes)?;
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        state.listener = Some(Listener {
            client_id,
            stream_id: stream_id.to_owned(),
            token_hash: hash(&token),
            acquired_at: (self.clock)(),
            expires_at: (self.monotonic)() + LEASE_TTL_SECONDS,
            detached_at: None,
        });
        self.publish("wake.listener", listener_json(&state));
        if !was_held {
            notify_hold(&state, true);
        }
        Ok(json!({"token": token, "lease_seconds": LEASE_TTL_SECONDS, "heartbeat_seconds": HEARTBEAT_SECONDS}))
    }

    fn holder<'a>(state: &'a mut State, value: &str, message: &str) -> Result<&'a mut Listener> {
        state
            .listener
            .as_mut()
            .filter(|l| matches(value, &l.token_hash))
            .ok_or_else(|| conflict(message, "not_holder"))
    }

    pub fn heartbeat(&self, value: &Value) -> Result<Value> {
        let value = token(value)?;
        let mut state = lock(&self.state);
        self.sweep_locked(&mut state);
        let listener = Self::holder(&mut state, value, "this client is not the current wake listener holder")?;
        if listener.detached_at.is_some() {
            return Err(conflict("the listener stream detached; acquire the listener again", "stream_detached"));
        }
        listener.expires_at = (self.monotonic)() + LEASE_TTL_SECONDS;
        Ok(listener_json(&state))
    }

    pub fn release(&self, value: &Value) -> Result<()> {
        let value = token(value)?;
        let mut state = lock(&self.state);
        self.sweep_locked(&mut state);
        if state.listener.as_ref().is_some_and(|l| matches(value, &l.token_hash)) {
            state.listener = None;
            self.publish("wake.listener", listener_json(&state));
            notify_hold(&state, false);
        }
        Ok(())
    }

    pub fn require_holder(&self, value: &Value) -> Result<()> {
        let value = token(value)?;
        let mut state = lock(&self.state);
        self.sweep_locked(&mut state);
        Self::holder(&mut state, value, "this client is not the current wake listener holder").map(|_| ())
    }

    /// Pick a random phrase, avoiding the previous one when more than one is configured. None when there is none.
    pub fn pick_acknowledgement(&self, phrases: &[String]) -> Result<Option<String>> {
        let mut state = lock(&self.state);
        let mut choices: Vec<&String> = phrases.iter().collect();
        if phrases.len() > 1 && state.last_ack.is_some() {
            choices.retain(|p| Some(*p) != state.last_ack.as_ref());
            if choices.is_empty() {
                choices = phrases.iter().collect();
            }
        }
        if choices.is_empty() {
            return Ok(None);
        }
        let mut bytes = [0u8; 8];
        random(&mut bytes)?;
        let chosen = choices[(u64::from_le_bytes(bytes) % choices.len() as u64) as usize].clone();
        state.last_ack = Some(chosen.clone());
        Ok(Some(chosen))
    }

    pub fn detect(&self, value: &Value, phrase: &Value, score: &Value, at: &Value) -> Result<()> {
        let value = token(value)?;
        let phrase = phrase
            .as_str()
            .filter(|p| PHRASES.contains(p))
            .ok_or_else(|| invalid("phrase must be 'nexus' or 'hey_nexus'"))?;
        let score = score.as_f64().ok_or_else(|| invalid("score must be a number between 0 and 1"))?;
        if !(0.0..=1.0).contains(&score) {
            return Err(invalid("score must be a number between 0 and 1"));
        }
        match at {
            Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => {}
            Value::Number(_) => return Err(invalid("at must be a finite timestamp")),
            Value::String(s) if (1..=MAX_AT_LENGTH).contains(&s.chars().count()) => {}
            Value::String(_) => return Err(invalid(format!("at must be 1-{MAX_AT_LENGTH} characters"))),
            _ => return Err(invalid("at must be a client timestamp string or number")),
        }
        let client_id = {
            let mut state = lock(&self.state);
            self.sweep_locked(&mut state);
            let message = "only the current wake listener holder may report a detection";
            Self::holder(&mut state, value, message)?.client_id.clone()
        };
        self.publish("wake.detected", json!({"client_id": client_id, "phrase": phrase, "score": score, "at": at}));
        tracing::info!("wake detection phrase={phrase} score={score:.4} at={at}");
        Ok(())
    }

    pub fn playback_state(&self) -> Value {
        let mut state = lock(&self.state);
        self.sweep_locked(&mut state);
        playback_json(&state)
    }

    pub fn set_playback(&self, client_id: &str, stream_id: &str, playing: bool) -> Result<Value> {
        let client_id = identifier(client_id, "client_id")?;
        let stream_id = identifier(stream_id, "stream_id")?;
        let mut state = lock(&self.state);
        let client_id = self.bound_client(client_id, stream_id)?;
        self.sweep_locked(&mut state);
        let before = playback_json(&state);
        if playing {
            state.playback.insert(stream_id.to_owned(), client_id);
        } else {
            state.playback.remove(stream_id);
        }
        let after = playback_json(&state);
        if after != before {
            self.publish("voice.playback", after.clone());
        }
        Ok(after)
    }

    pub fn sweep(&self) {
        self.sweep_locked(&mut lock(&self.state));
    }

    pub fn on_stream_detached(&self, stream_id: &str) {
        let mut state = lock(&self.state);
        let now = (self.monotonic)();
        if let Some(listener) = state.listener.as_mut()
            && listener.stream_id == stream_id
            && listener.detached_at.is_none()
        {
            listener.detached_at = Some(now);
        }
        if state.playback.remove(stream_id).is_some() {
            self.publish("voice.playback", playback_json(&state));
        }
    }

    /// The sweep loop; drop the future to stop it.
    pub async fn run(&self) {
        loop {
            tokio::time::sleep(Duration::from_secs_f64(SWEEP_INTERVAL_SECONDS)).await;
            self.sweep();
        }
    }

    fn sweep_locked(&self, state: &mut State) {
        let now = (self.monotonic)();
        if state.listener.as_ref().is_some_and(|l| now >= l.deadline()) {
            state.listener = None;
            self.publish("wake.listener", listener_json(state));
            notify_hold(state, false);
        }
        if let Some(streams) = &self.streams {
            let before = state.playback.len();
            state.playback.retain(|stream, _| streams.has_stream(stream));
            if state.playback.len() != before {
                self.publish("voice.playback", playback_json(state));
            }
        }
    }

    fn publish(&self, kind: &str, data: Value) {
        if let Some(events) = &self.events
            && let Err(error) = events.publish(kind, data, Publish::default().live())
        {
            tracing::warn!("wake event publish failed for {kind}: {error}");
        }
    }

    /// The stream's reported client label, which must be the caller's; without a registry, the caller's.
    fn bound_client(&self, client_id: &str, stream_id: &str) -> Result<String> {
        let Some(streams) = &self.streams else { return Ok(client_id.to_owned()) };
        if !streams.has_stream(stream_id) {
            return Err(conflict("the event stream is not connected; reconnect first", "stream_closed"));
        }
        let view = streams.view_for(stream_id);
        if !view.is_object() {
            let message = "the event stream has no reported client label; report its view and retry";
            return Err(conflict(message, "stream_unbound"));
        }
        let bound = view["client_id"]
            .as_str()
            .filter(|c| printable(c, 1, 128))
            .ok_or_else(|| conflict("the event stream's client label is invalid", "stream_unbound"))?;
        if bound != client_id {
            return Err(conflict("the event stream reports a different client label", "client_mismatch"));
        }
        Ok(bound.to_owned())
    }
}

fn listener_json(state: &State) -> Value {
    match &state.listener {
        Some(l) => json!({"holder_client_id": l.client_id, "since": l.acquired_at}),
        None => json!({"holder_client_id": null, "since": null}),
    }
}

fn playback_json(state: &State) -> Value {
    let clients: BTreeSet<&String> = state.playback.values().collect();
    json!({"playing": !clients.is_empty(), "client_ids": clients})
}

fn notify_hold(state: &State, held: bool) {
    if let Some(callback) = &state.on_hold {
        callback(held);
    }
}
