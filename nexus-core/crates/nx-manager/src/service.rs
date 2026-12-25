//! The Manager service: one per daemon, above every project (docs/manager.md sections 5 to 7 and 10.7).
//!
//! The Manager has visible sessions (`Session.kind == "manager"`), one row per episode linked by `continued_from`,
//! so the loop, retries, provider auth, wire log, usage ledger and recovery are the ones every session has.
//! One call at a time. A client starts a call with the id of its event stream and becomes the *holder*; starting
//! from another client moves the call. Events carry `call_id`, never a `stream_id`: `manager.state`,
//! `manager.caption`, `manager.speech`, `manager.card`, `manager.navigate`.
//!
//! The live voice front (GPT-Live, Duplex, Cascade) lives in `nx-voice`; the Manager reaches it only through
//! [`VoiceFront`], which `nx-runtime` supplies as a [`LiveFactory`].
#![allow(clippy::result_large_err, clippy::type_complexity)]

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nx_base::compat::{is_py_space, py_strip};
use nx_config::{ConfigFile, config};
use nx_store::Store;
use nx_types::{CoreApi, EventSink, Publish, Session};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex as AsyncMutex;

use crate::consent::Consent;
use crate::context::{self as ctx, WorldRow};
use crate::files::{memory as memory_mod, soul as soul_mod};
use crate::menu;
use crate::prompt::PROMPT;
use crate::redact::redact;
use crate::retrieval::{HandleRegistry, Retriever};
use crate::stage::Stage;
use crate::state::{SessionFacts, session_state};
use crate::tools::ManagerTools;
use crate::topics::Topics;
use crate::turn::{RateLimiter, SentenceSplitter, TurnState};
use crate::view::{HolderView, ViewSource};
use crate::voice_context::{Line, transcript_block};

pub const MAX_UTTERANCE_CHARS: usize = 4000;
pub const LIVE_CONSENT_REF: &str = "codex/gpt-live";
pub const MAX_STEPS: usize = 10;
pub const MAX_PROGRESS_CHARS: usize = 240;
pub const MAX_PROGRESS_UPDATES: u32 = 4;
pub const PROGRESS_MIN_INTERVAL: f64 = 3.0;
pub const EPISODE_PREF: &str = "manager.episode";
pub const FAREWELL_GRACE: f64 = 3.0;
pub const FAREWELL_TIMEOUT: f64 = 15.0;
pub const CALL_IDLE_SECONDS: f64 = 30.0-0.0;

const END_PHRASES: [&str; 12] = [
    "bye", "bye bye", "goodbye", "good bye", "good night", "goodnight", "see you", "thats all",
    "thats all for now", "that is all", "that is all for now", "end the call",
];
const END_PHRASES_TAIL: [&str; 2] = ["end call", "hang up"];
const END_FILLERS: [&str; 2] = ["all right", "thank you"];
const END_FILLER_WORDS: [&str; 9] = ["okay", "ok", "alright", "thanks", "thank", "you", "yes", "yeah", "well"];

/// True when a user transcript is only a spoken farewell, never a longer request containing one.
pub fn is_end_phrase(text: &str) -> bool {
    let normalized = text.to_lowercase().replace('\u{2019}', "'").replace('\'', "");
    let mut words: Vec<String> = normalized
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split(is_py_space)
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    while !words.is_empty() {
        let joined = words.join(" ");
        if END_PHRASES.contains(&joined.as_str()) || END_PHRASES_TAIL.contains(&joined.as_str()) {
            return true;
        }
        let mut stripped = false;
        for prefix in END_FILLERS {
            let head: Vec<&str> = prefix.split(' ').collect();
            if words.len() >= head.len() && head.iter().zip(&words).all(|(a, b)| a == b) {
                words = words[head.len()..].to_vec();
                stripped = true;
                break;
            }
        }
        if stripped {
            continue;
        }
        if END_FILLER_WORDS.contains(&words[0].as_str()) {
            words = words[1..].to_vec();
        } else {
            return false;
        }
    }
    false
}

/// The caller is not the holder of the call. The message names no ids.
#[derive(Clone, Debug)]
pub struct Forbidden(pub String);

impl std::fmt::Display for Forbidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Forbidden {}

/// A conflict with a code and optional extra payload (`Conflict` in Python).
#[derive(Clone, Debug)]
pub struct Conflict {
    pub message: String,
    pub code: &'static str,
    pub extra: Option<(&'static str, Value)>,
}

impl Conflict {
    pub fn new(message: impl Into<String>, code: &'static str) -> Self {
        Self { message: message.into(), code, extra: None }
    }

    pub fn payload(mut self, key: &'static str, value: Value) -> Self {
        self.extra = Some((key, value));
        self
    }
}

/// The live voice front's side of the Manager call (implemented in `nx-voice`).
#[async_trait]
pub trait VoiceFront: Send + Sync {
    fn info(&self) -> Value;
    fn speak(&self, text: &str, delegation_id: Option<&str>);
    async fn stop_speaking(&self);
    async fn close(&self, reason: &str);
    fn turn_done(&self, delegation_id: Option<&str>, spoken: bool, error: Option<&str>);
    fn stop_input(&self) {}
    async fn wait_farewell(&self) {}
    /// Active pending delegations.
    fn pending_delegations(&self) -> usize {
        0
    }
    fn pending(&self) -> usize {
        0
    }
    /// Tier 1 actions run locally only on the LFM path.
    fn tier1(&self) -> bool {
        false
    }
    /// Duplex only: speak progress separately; false when the turn is no longer waiting.
    fn progress(&self, _text: &str, _delegation_id: &str) -> bool {
        false
    }
}

/// Opens the configured voice front (`DuplexVoice`, `LiveVoice` or `CascadeVoice` in Python).
pub type LiveFactory = Arc<dyn Fn(&Arc<ManagerService>, &Call, &ManagerSettings) -> Arc<dyn VoiceFront> + Send + Sync>;

/// `None` for `LiveError`-style failures: `(code, message)`.
pub type VoiceOpenError = Arc<dyn Fn() -> Option<(&'static str, String)> + Send + Sync>;

#[derive(Clone, Debug, Default)]
pub struct ManagerSettings {
    pub enabled: bool,
    pub mode: String,
    pub model: String,
    pub effort: String,
    pub duplex_url: String,
    pub cascade_url: String,
    pub cascade_model: String,
    pub live_warm: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Call {
    pub call_id: String,
    pub stream_id: String,
    pub client_id: String,
    pub started: f64,
    /// `idle` | `thinking` | `replying`.
    pub phase: String,
    pub error: Option<Map<String, Value>>,
    pub listening: bool,
    pub speaking: bool,
    pub turns: i64,
    pub active: bool,
    pub preview: Option<Value>,
    pub preview_at: f64,
    pub typed_only: bool,
    pub ending: bool,
    pub pending_transcript: Option<(String, String)>,
    pub delegated_caption: Option<String>,
    /// `(role, text)` voice transcript for handoff.
    pub transcript: Vec<(String, String)>,
    pub transcript_handed: usize,
}

#[derive(Clone, Debug)]
pub struct Utterance {
    pub turn_id: String,
    pub text: String,
    pub source: String,
    pub delegation_id: Option<String>,
    pub episode_id: Option<String>,
    pub local: Option<menu::Binding>,
    pub voice_transcript: Option<String>,
}

pub type Narrator = Arc<dyn Fn(String) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send>> + Send + Sync>;

/// One call's and one turn's mutable state. Never held across an await.
#[derive(Default)]
pub struct State {
    pub call: Option<Call>,
    pub turn: Option<TurnState>,
    /// Pending approval/question id -> (fingerprint, utterance index).
    pub presented: HashMap<String, (String, i64)>,
    baseline: Option<HashMap<String, (String, String)>>,
    pending_baseline: Option<BTreeMap<String, (String, String)>>,
    baseline_episode: Option<String>,
    pub(crate) told_view: Option<(Option<String>, Option<String>, Option<String>)>,
    pub(crate) told_view_set: bool,
    queue: VecDeque<Utterance>,
    voice_carry: Vec<(String, String)>,
    pub live: Option<Arc<dyn VoiceFront>>,
    pub(crate) live_starting: bool,
    voice_work: HashSet<String>,
    last_activity: f64,
}

pub struct ManagerService {
    pub runtime: Arc<dyn CoreApi>,
    pub store: Store,
    pub events: Arc<dyn EventSink>,
    pub config: ConfigFile,
    pub clock: crate::retrieval::Clock,
    pub handles: Arc<HandleRegistry>,
    pub retriever: Retriever,
    pub consent: Consent,
    pub stage: Stage,
    pub holder_view: Arc<HolderView>,
    pub topics: Topics,
    pub limiter: Arc<Mutex<RateLimiter>>,
    pub tools: Arc<ManagerTools>,
    pub narrator: Option<Narrator>,
    pub live_factory: Option<LiveFactory>,
    pub call_idle_seconds: f64,
    pub lock: AsyncMutex<()>,
    pub(crate) state: Arc<Mutex<State>>,
    weak: Mutex<std::sync::Weak<ManagerService>>,
}

pub(crate) fn lock_state(service: &ManagerService) -> std::sync::MutexGuard<'_, State> {
    crate::retrieval::lock(&service.state)
}

fn publish_via(state: &Mutex<State>, events: &dyn EventSink, kind: &str, mut data: Map<String, Value>) {
    let shared = {
        let state = crate::retrieval::lock(state);
        let Some(call) = state.call.clone().filter(|c| c.active) else { return };
        if kind == "manager.speech"
            && let Some(live) = state.live.clone()
        {
            let delegation = state
                .turn
                .as_ref()
                .filter(|t| data.get("turn_id").and_then(Value::as_str) == Some(t.turn_id.as_str()))
                .and_then(|t| t.delegation_id.clone());
            let text = data.get("text").and_then(Value::as_str).unwrap_or("").to_owned();
            live.speak(&text, delegation.as_deref());
            let caption = json!({"call_id": call.call_id, "turn_id": data.get("turn_id"),
                                 "role": "manager", "text": data.get("text"), "final": true});
            (Some(call), Some(caption), None)
        } else {
            let mut payload = Map::new();
            payload.insert("call_id".into(), call.call_id.clone().into());
            payload.extend(std::mem::take(&mut data));
            (Some(call), None, Some(Value::Object(payload)))
        }
    };
    if let (_, Some(caption), _) = &shared {
        let _ = events.publish("manager.caption", caption.clone(), Publish::default());
    } else if let (_, _, Some(payload)) = shared {
        let _ = events.publish(kind, payload, Publish::default());
    }
}

#[allow(clippy::too_many_arguments)]
fn preview_via(state: &Mutex<State>, events: &dyn EventSink, call_id: &str, text: &str, source: &str, tool: Option<Value>, force: bool, clock: &crate::retrieval::Clock) {
    let clean = redact(text);
    let lines: Vec<String> = clean.lines().flat_map(|line| wrap_text(line, 100)).collect();
    let start = lines.len().saturating_sub(3);
    let previous_tool = crate::retrieval::lock(state)
        .call
        .as_ref()
        .filter(|c| c.call_id == call_id)
        .and_then(|c| c.preview.as_ref())
        .and_then(|p| p.get("tool"))
        .cloned();
    let total = clean.chars().count();
    let tail: String = if total > 12000 { clean.chars().skip(total - 12000).collect() } else { clean };
    let preview = json!({
        "source": source, "lines": lines[start..], "clipped": lines.len() > 3, "text": tail,
        "details_clipped": total > 12000, "tool": tool.or(previous_tool),
    });
    let now = clock();
    let publish = {
        let mut state = crate::retrieval::lock(state);
        match state.call.as_mut().filter(|c| c.call_id == call_id && c.active) {
            Some(c) => {
                c.preview = Some(preview.clone());
                if force || now - c.preview_at >= 0.15 {
                    c.preview_at = now;
                    true
                } else {
                    false
                }
            }
            None => false,
        }
    };
    if publish {
        publish_via(state, events, "manager.preview", Map::from_iter([("preview".to_owned(), preview)]));
    }
}

impl ManagerService {
    pub fn new_details(
        runtime: Arc<dyn CoreApi>,
        store: Store,
        config: ConfigFile,
        clock: crate::retrieval::Clock,
        views: Option<Arc<dyn ViewSource>>,
    ) -> Result<Arc<Self>, String> {
        let events = runtime.events();
        let handles_map = store.db().handles().unwrap_or_default();
        let store_for_assign = store.clone();
        let handles = Arc::new(
            HandleRegistry::new(
                handles_map.into_iter().collect::<Vec<_>>(),
                Some(Box::new(move |session_id, handle| {
                    let _ = store_for_assign.db().save_handle(session_id, handle);
                })),
            )
            .unwrap_or_default(),
        );
        let retriever = Retriever::new(store.clone(), Some(clock.clone()), Some(handles.clone()));
        let consent = Consent::new(store.clone(), clock.clone());
        let limiter = Arc::new(Mutex::new(RateLimiter::new(clock.clone())));
        let state: Arc<Mutex<State>> = Arc::default();
        let stage = Stage::new({
            let state = state.clone();
            let events = events.clone();
            move |card| {
                let mut data = Map::new();
                data.insert("card".into(), card.map_or(Value::Null, |c| Value::Object(c.clone())));
                publish_via(&state, events.as_ref(), "manager.card", data);
            }
        });
        let topics = Topics::new(store.clone(), None, None);
        let holder_view = Arc::new(HolderView::new(views, crate::view::NAVIGATE_TIMEOUT));
        Ok(Arc::new_cyclic(|weak| {
            let weak = weak.clone();
            ManagerService {
                runtime,
                store,
                events,
                config,
                clock,
                handles,
                retriever,
                consent,
                stage,
                holder_view,
                topics,
                limiter,
                tools: Arc::new(ManagerTools::new()),
                narrator: None,
                live_factory: None,
                call_idle_seconds: CALL_IDLE_SECONDS,
                lock: AsyncMutex::new(()),
                state,
                weak: Mutex::new(weak),
            }
        }))
    }

    pub fn settings(&self) -> ManagerSettings {
        let values = self.config.read().ok();
        let manager = values.as_ref().and_then(|v| v.get("values")).and_then(|v| v.get("manager"));
        let get = |key: &str| manager.and_then(|m| m.get(key));
        let text = |key: &str, default: &str| {
            get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(default).to_owned()
        };
        ManagerSettings {
            enabled: get("enabled").and_then(Value::as_bool).unwrap_or(false),
            mode: text("mode", "duplex"),
            model: text("model", "mock/manager_demo"),
            effort: get("effort").and_then(Value::as_str).unwrap_or("").to_owned(),
            duplex_url: text("duplex_url", "ws://127.0.0.1:8765"),
            cascade_url: text("cascade_url", config::CASCADE_URL_DEFAULT),
            cascade_model: text("cascade_model", config::CASCADE_MODEL_DEFAULT),
            live_warm: get("live_warm").and_then(Value::as_bool).unwrap_or(false),
        }
    }

    /// Borrow the Manager's call and turn state. Never called across an await.
    pub fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut lock_state(self))
    }

    /// True while a Manager turn or delegated voice work is in flight (independent of speaking).
    pub fn is_working(&self) -> bool {
        let state = lock_state(self);
        state.turn.is_some() || !state.voice_work.is_empty()
    }

    pub fn note_activity(&self, call_id: Option<&str>) {
        let state = lock_state(self);
        let Some(call) = state.call.as_ref().filter(|c| c.active) else { return };
        if call_id.is_some_and(|id| id != call.call_id) {
            return;
        }
        drop(state);
        let now = (self.clock)();
        lock_state(self).last_activity = now;
    }

    /// The call's holder stream, or `Err(Forbidden)`.
    pub fn holder(&self, stream_id: &str) -> Result<Call, Forbidden> {
        let state = lock_state(self);
        let Some(call) = state.call.as_ref().filter(|c| c.active && !c.typed_only) else {
            return Err(Forbidden("this client does not hold the Manager call".into()));
        };
        if call.stream_id.len() != stream_id.len() || !constant_time_eq(call.stream_id.as_bytes(), stream_id.as_bytes()) {
            return Err(Forbidden("this client does not hold the Manager call".into()));
        }
        Ok(call.clone())
    }

    pub fn require_holder(&self, stream_id: &str) -> Result<(), Forbidden> {
        self.holder(stream_id).map(|_| ())
    }

    pub fn status(&self) -> Value {
        let settings = self.settings();
        let state = lock_state(self);
        let call = state.call.as_ref().filter(|c| c.active);
        let consent = self.consent.status(&settings.model).unwrap_or(Value::Null);
        let live_consent = if settings.mode == "live" {
            self.consent.status(LIVE_CONSENT_REF).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let call_value = match call {
            None => Value::Null,
            Some(call) => json!({
                "call_id": call.call_id,
                "holder": call.client_id,
                "phase": call.phase,
                "error": call.error,
                "card": self.stage.payload(),
                "last_card": self.stage.last_payload(),
                "live": state.live.as_ref().map(|l| l.info()),
                "preview": call.preview,
            }),
        };
        json!({
            "enabled": settings.enabled,
            "mode": settings.mode,
            "model": settings.model,
            "consent": consent,
            "working": self.is_working(),
            "live_consent": live_consent,
            "call": call_value,
        })
    }

    fn state_data(&self, call: &Call) -> Value {
        json!({
            "call_id": call.call_id,
            "active": call.active,
            "phase": if call.active { call.phase.clone() } else { "idle".into() },
            "holder": call.client_id,
            "mode": self.settings().mode,
            "working": self.is_working(),
            "error": call.error,
            "preview": call.preview,
        })
    }

    fn publish_state(&self, call: &Call) {
        let _ = self.events.publish("manager.state", self.state_data(call), Publish::default());
    }

    pub fn publish(&self, kind: &str, data: Map<String, Value>) {
        publish_via(&self.state, self.events.as_ref(), kind, data);
    }

    /// Speak one bounded, redacted interim update on an active unmuted spoken turn.
    pub fn report_progress(&self, turn_id: &str, text: &str) -> String {
        let (live, allowed) = {
            let state = lock_state(self);
            let allowed = state.call.as_ref().filter(|c| c.active).and_then(|_| state.turn.as_ref())
                .filter(|t| t.turn_id == turn_id)
                .cloned();
            (state.live.clone(), allowed)
        };
        let Some(turn) = allowed else { return "Progress was not spoken: there is no active Manager turn.".into() };
        if turn.source != "speech" {
            return "Progress was not spoken: only spoken turns play progress updates.".into();
        }
        if turn.muted || turn.cancelled {
            return "Progress was not spoken: the user interrupted; keep working and give the final answer when ready.".into();
        }
        let (Some(live), Some(delegation)) = (live, turn.delegation_id.clone()) else {
            return "Progress was not spoken: the voice has no active delegated turn.".into();
        };
        let cleaned = text.split(is_py_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
        if cleaned.is_empty() {
            return "Progress was not spoken: the update was empty.".into();
        }
        if turn.progress_count >= MAX_PROGRESS_UPDATES {
            return format!(
                "Progress was not spoken: limit {MAX_PROGRESS_UPDATES} updates per turn reached; continue to the final answer."
            );
        }
        let now = (self.clock)();
        if turn.progress_count > 0 && now - turn.progress_at < PROGRESS_MIN_INTERVAL {
            return format!(
                "Progress was not spoken: too soon after the last update (wait {} seconds); continue working.",
                nx_base::json::py_float_repr(PROGRESS_MIN_INTERVAL)
            );
        }
        let cleaned: String = redact(&cleaned).chars().take(MAX_PROGRESS_CHARS).collect();
        if !live.progress(&cleaned, &delegation) {
            return "Progress was not spoken: the voice turn is no longer waiting.".into();
        }
        if let Some(turn) = lock_state(self).turn.as_mut().filter(|t| t.turn_id == turn_id) {
            turn.progress_count += 1;
            turn.progress_at = now;
        }
        "Progress update spoken separately; do not repeat it in your final answer.".into()
    }

    pub async fn start(&self, stream_id: &str, client_id: &str, audio: bool) -> Result<Value, StartError> {
        let settings = self.settings();
        if !settings.enabled {
            return Err(StartError::Conflict(Conflict::new(
                "the Manager is off; turn it on in Settings, Manager ([manager] enabled)",
                "manager_disabled",
            )));
        }
        self.require_consent(audio)?;
        let _guard = self.lock.lock().await;
        let existing = lock_state(self).call.clone().filter(|c| c.active);
        if let Some(call) = existing {
            if call.stream_id == stream_id {
                if let Some(c) = lock_state(self).call.as_mut() {
                    c.client_id = client_id.to_owned();
                }
                return Ok(self.start_result(&call));
            }
            if call.typed_only {
                return Err(StartError::Conflict(Conflict::new(
                    "the Manager is handling a typed message; try again when it finishes",
                    "manager_busy",
                )));
            }
            self.retire(&call, true);
        }
        let call = Call {
            call_id: format!("call_{}", nx_base::ids::token_hex(8)),
            stream_id: stream_id.to_owned(),
            client_id: client_id.to_owned(),
            started: (self.clock)(),
            phase: "idle".into(),
            active: true,
            ..Call::default()
        };
        {
            let mut state = lock_state(self);
            state.call = Some(call.clone());
            state.presented.clear();
            state.told_view = None;
            state.told_view_set = false;
            state.queue.clear();
            state.last_activity = call.started;
        }
        self.holder_view.reset();
        self.stage.clear();
        self.publish_state(&call);
        Ok(self.start_result(&call))
    }

    fn require_consent(&self, audio: bool) -> Result<(), StartError> {
        let settings = self.settings();
        let mut refs = vec![settings.model.clone()];
        if settings.mode == "live" && audio {
            refs.push(LIVE_CONSENT_REF.into());
        }
        for reference in refs {
            let status = self.consent.status(&reference).map_err(|e| StartError::Store(e.to_string()))?;
            if status.get("required").and_then(Value::as_bool).unwrap_or(true) {
                return Err(StartError::Conflict(
                    Conflict::new(
                        "the Manager sends session text to a provider; acknowledge the privacy notice first (POST /api/manager/consent)",
                        "consent_required",
                    )
                    .payload("consent", status),
                ));
            }
        }
        Ok(())
    }

    pub fn start_result(&self, call: &Call) -> Value {
        let settings = self.settings();
        json!({"call_id": call.call_id, "holder": call.client_id, "mode": settings.mode,
               "model": settings.model, "preview": call.preview})
    }

    pub async fn stop(&self, stream_id: &str, call_id: Option<&str>) -> Result<bool, Forbidden> {
        let _guard = self.lock.lock().await;
        let call = self.holder(stream_id)?;
        if call_id.is_some_and(|id| id != call.call_id) {
            return Ok(true);
        }
        let retired = self.retire(&call, true);
        drop(_guard);
        self.teardown(retired).await;
        Ok(false)
    }

    /// Mark the call ended and take its live voice for `teardown`. Synchronous.
    fn retire(&self, call: &Call, publish: bool) -> (Option<Arc<dyn VoiceFront>>, Option<(String, TurnState)>) {
        let (voice, interrupt, updated) = {
            let mut state = lock_state(self);
            if let Some(c) = state.call.as_mut().filter(|c| c.call_id == call.call_id) {
                c.active = false;
                c.phase = "idle".into();
            }
            let updated = state.call.clone().filter(|c| c.call_id == call.call_id);
            self.carry_voice_transcript_at(&mut state, call);
            let voice = state.live.clone();
            state.live = None;
            state.live_starting = false;
            let episode = state.turn.as_ref().and_then(|t| t.episode_id.clone()).or_else(|| self.episode_id(&state));
            let interrupt = match (state.turn.as_mut(), episode) {
                (Some(turn), Some(ep)) => {
                    turn.cancelled = true;
                    Some((ep, turn.clone()))
                }
                _ => None,
            };
            (voice, interrupt, updated)
        };
        self.holder_view.reset();
        self.stage.clear();
        if publish && let Some(updated) = updated {
            self.publish_state(&updated);
        }
        (voice, interrupt)
    }

    async fn teardown(&self, retired: (Option<Arc<dyn VoiceFront>>, Option<(String, TurnState)>)) {
        if let Some(voice) = retired.0 {
            voice.close("done").await;
        }
        if let Some((episode, turn)) = retired.1 {
            let same = lock_state(self).turn.as_ref().is_some_and(|t| t.turn_id == turn.turn_id);
            if same {
                let _ = self.runtime.interrupt(&episode, "manager call ended").await;
            }
        }
    }

    /// The holder's event stream closed: the call ends (a session is never touched).
    pub fn on_stream_closed(&self, stream_id: String) {
        let matched = lock_state(self).call.as_ref().filter(|c| c.active && c.stream_id == stream_id).cloned();
        if let Some(call) = matched
            && let Some(this) = self.self_arc()
        {
            tokio::spawn(async move {
                let guard = this.lock.lock().await;
                if !lock_state(&this).call.as_ref().is_some_and(|c| c.call_id == call.call_id && c.active) {
                    return;
                }
                let retired = this.retire(&call, true);
                drop(guard);
                this.teardown(retired).await;
            });
        }
    }

    fn self_arc(&self) -> Option<Arc<ManagerService>> {
        crate::retrieval::lock(&self.weak).upgrade()
    }

    pub fn debug_session(&self) -> Value {
        match self.current_episode() {
            Some(session) => self.session_summary(&session),
            None => {
                let settings = self.settings();
                match self.new_episode(&settings.model, None) {
                    Ok(session) => self.session_summary(&session),
                    Err(error) => json!({"error": error.to_string()}),
                }
            }
        }
    }

    fn carry_voice_transcript_at(&self, state: &mut State, call: &Call) {
        let known = state.call.as_ref().filter(|c| c.call_id == call.call_id).cloned().unwrap_or_else(|| call.clone());
        if known.transcript_handed < call.transcript.len() {
            state.voice_carry.extend(call.transcript[known.transcript_handed..].iter().cloned());
            let extra = state.voice_carry.len().saturating_sub(100);
            state.voice_carry.drain(..extra);
        }
    }

    pub fn voice_context(&self) -> Value {
        let home = nx_base::paths::home().unwrap_or_default();
        json!({
            "memory": memory_mod::read_memory(&memory_mod::memory_path(&home)),
            "soul": soul_mod::read_soul(&soul_mod::soul_path(&home), true),
        })
    }

    pub fn activity(&self, stream_id: &str, listening: bool, speaking: bool) -> Result<(), Forbidden> {
        self.holder(stream_id)?;
        {
            let mut state = lock_state(self);
            if let Some(call) = state.call.as_mut() {
                call.listening = listening;
                call.speaking = speaking;
            }
            if listening || speaking {
                state.last_activity = (self.clock)();
            }
        }
        Ok(())
    }

    pub fn dismiss_card(&self, stream_id: Option<&str>, card_id: &str) -> Result<bool, Forbidden> {
        if let Some(stream_id) = stream_id.filter(|s| !s.is_empty()) {
            self.holder(stream_id)?;
        }
        Ok(self.stage.dismiss(card_id))
    }

    pub fn choose_card(&self, card_id: &str, option: &Value) -> Result<Value, ChoiceError> {
        let payload = {
            let state = lock_state(self);
            let card = state.call.as_ref().filter(|c| c.active).and_then(|_| self.stage.payload());
            let Some(payload) = card.filter(|p| p.get("id").and_then(Value::as_str) == Some(card_id)) else {
                return Err(ChoiceError::Conflict(Conflict::new(
                    "that choices card is no longer showing",
                    "card_stale",
                )));
            };
            if payload.get("type").and_then(Value::as_str) != Some("choices") {
                return Err(ChoiceError::Conflict(Conflict::new(
                    "that choices card is no longer showing",
                    "card_stale",
                )));
            }
            payload
        };
        let options: Vec<&str> =
            payload.get("options").and_then(Value::as_array).map(|o| o.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let Some(label) = option.as_str().map(py_strip).filter(|o| options.contains(o)) else {
            return Err(ChoiceError::Value("option must be one of the labels shown on the card".into()));
        };
        let call = match lock_state(self).call.clone().filter(|c| c.active) {
            Some(call) => call,
            None => return Err(ChoiceError::Conflict(Conflict::new("there is no active Manager call", "no_call"))),
        };
        let prompt = payload.get("prompt").and_then(Value::as_str).unwrap_or("");
        self.stage.clear();
        self.note_activity(Some(&call.call_id));
        Ok(self.enqueue(&call, format!("The user picked \"{label}\" for \"{prompt}\"."), "typed"))
    }

    pub fn navigate_result(&self, stream_id: &str, request_id: &str, ok: bool, reason: Option<String>) -> Result<bool, Forbidden> {
        self.holder(stream_id)?;
        Ok(self.holder_view.result(stream_id, request_id, ok, reason))
    }

    /// Queue one user utterance. Returns at once; the turn's words arrive as events.
    pub fn say(&self, stream_id: &str, text: &Value, source: &Value) -> Result<Value, SayError> {
        let call = self.holder(stream_id).map_err(SayError::Forbidden)?;
        let Some(source) = source.as_str().filter(|s| *s == "typed" || *s == "speech") else {
            return Err(SayError::Value("source must be 'typed' or 'speech'".into()));
        };
        let Some(text) = text.as_str().filter(|t| !py_strip(t).is_empty()) else {
            return Err(SayError::Value("text must be a non-empty string".into()));
        };
        let count = text.chars().count();
        if count > MAX_UTTERANCE_CHARS {
            return Err(SayError::Value(format!("text is {count} characters; the limit is {MAX_UTTERANCE_CHARS}")));
        }
        if !self.settings().enabled {
            return Err(SayError::Conflict(Conflict::new("the Manager is off", "manager_disabled")));
        }
        let audio = lock_state(self).live.is_some();
        self.require_consent(audio).map_err(|e| match e {
            StartError::Conflict(c) => SayError::Conflict(c),
            StartError::Store(m) => SayError::Value(m),
        })?;
        self.note_activity(Some(&call.call_id));
        Ok(self.enqueue(&call, py_strip(text).to_owned(), source))
    }

    fn enqueue(&self, call: &Call, text: String, source: &str) -> Value {
        let turn_id = format!("mt_{}", nx_base::ids::token_hex(6));
        if source == "typed" {
            let mut data = Map::new();
            data.insert("turn_id".into(), turn_id.clone().into());
            data.insert("role".into(), "user".into());
            data.insert("text".into(), text.clone().into());
            data.insert("final".into(), true.into());
            self.publish("manager.caption", data);
        }
        let _ = call;
        lock_state(self).queue.push_back(Utterance {
            turn_id: turn_id.clone(),
            text,
            source: source.to_owned(),
            delegation_id: None,
            episode_id: None,
            local: None,
            voice_transcript: None,
        });
        json!({"turn_id": turn_id})
    }

    /// Queue the user's words in the selected Manager session, even without a voice call.
    pub async fn typed_session(&self, episode_id: &str, text: &Value) -> Result<Value, SayError> {
        match self.store.db().session(episode_id).ok().flatten() {
            Some(episode) if episode.kind == "manager" => {}
            _ => return Err(SayError::Value("not a Manager session".into())),
        }
        if self.store.db().session(episode_id).ok().flatten().is_some_and(|e| e.archived != 0) {
            return Err(SayError::Conflict(Conflict::new(
                "unarchive the Manager session before sending a message",
                "session_archived",
            )));
        }
        let text = text.as_str().filter(|t| !py_strip(t).is_empty() && t.chars().count() <= MAX_UTTERANCE_CHARS);
        let Some(text) = text else {
            return Err(SayError::Value(format!(
                "text must be non-empty and at most {MAX_UTTERANCE_CHARS} characters"
            )));
        };
        self.require_consent(false).map_err(|e| match e {
            StartError::Conflict(c) => SayError::Conflict(c),
            StartError::Store(m) => SayError::Value(m),
        })?;
        let mut state = lock_state(self);
        if state.call.as_ref().is_none_or(|c| !c.active) {
            state.call = Some(Call {
                call_id: format!("call_{}", nx_base::ids::token_hex(8)),
                stream_id: String::new(),
                client_id: "typed".into(),
                started: (self.clock)(),
                phase: "idle".into(),
                active: true,
                typed_only: true,
                ..Call::default()
            });
            state.queue.clear();
        }
        let turn_id = format!("mt_{}", nx_base::ids::token_hex(6));
        state.queue.push_back(Utterance {
            turn_id: turn_id.clone(),
            text: py_strip(text).to_owned(),
            source: "typed".into(),
            delegation_id: None,
            episode_id: Some(episode_id.to_owned()),
            local: None,
            voice_transcript: None,
        });
        state.last_activity = (self.clock)();
        drop(state);
        Ok(json!({"turn_id": turn_id, "status": "busy"}))
    }

    /// Seam for a turn with no user words: it may inform and ask, but never act.
    pub fn wake(&self, text: &str) -> Option<Value> {
        let call = lock_state(self).call.clone().filter(|c| c.active)?;
        let turn_id = format!("mt_{}", nx_base::ids::token_hex(6));
        let _ = call;
        lock_state(self).queue.push_back(Utterance {
            turn_id: turn_id.clone(),
            text: text.to_owned(),
            source: "wake".into(),
            delegation_id: None,
            episode_id: None,
            local: None,
            voice_transcript: None,
        });
        Some(json!({"turn_id": turn_id}))
    }

    /// The worker: run queued utterances one after another. Callers spawn it when a call starts.
    pub fn take_utterance(&self, call_id: &str) -> Option<Utterance> {
        let state = lock_state(self);
        let call = state.call.as_ref().filter(|c| c.active && c.call_id == call_id)?;
        let _ = call;
        state.queue.front().cloned()
    }

    pub fn pop_utterance(&self) -> Option<Utterance> {
        lock_state(self).queue.pop_front()
    }

    /// Barge-in: stop speech now; cancel the turn only if nothing has had side effects.
    pub async fn cancel(&self, stream_id: &str) -> Result<Value, Forbidden> {
        let _ = self.holder(stream_id)?;
        let (turn, live, dropped) = {
            let mut state = lock_state(self);
            let dropped = state.queue.len() as u64;
            state.queue.clear();
            let turn = state.turn.clone();
            let live = state.live.clone();
            let speaking = state.call.as_mut().map(|c| {
                c.speaking = false;
            });
            let _ = speaking;
            (turn, live, dropped)
        };
        let Some(turn) = turn else {
            return Ok(json!({"cancelled": false, "muted": false, "dropped": dropped}));
        };
        if let Some(call) = lock_state(self).call.as_mut() {
            call.speaking = false;
        }
        if let Some(turn) = lock_state(self).turn.as_mut().filter(|t| t.turn_id == turn.turn_id) {
            turn.muted = true;
        }
        if let Some(live) = &live {
            live.stop_speaking().await;
        }
        if turn.acted {
            return Ok(json!({"cancelled": false, "muted": true, "dropped": dropped,
                             "reason": "the turn already changed a session, so it keeps going"}));
        }
        {
            let mut state = lock_state(self);
            if let Some(t) = state.turn.as_mut().filter(|t| t.turn_id == turn.turn_id) {
                t.cancelled = true;
            }
        }
        let episode = turn.episode_id.clone().or_else(|| self.episode_id(&lock_state(self)));
        if let Some(episode) = episode {
            let _ = self.runtime.interrupt(&episode, "barge-in").await;
        }
        if let Some(call) = lock_state(self).call.as_mut() {
            call.speaking = false;
        }
        Ok(json!({"cancelled": true, "muted": true, "dropped": dropped}))
    }

    pub(crate) fn episode_id(&self, _state: &State) -> Option<String> {
        self.store.db().preference(EPISODE_PREF).ok().flatten()
    }

    pub fn episodes(&self) -> Vec<Session> {
        self.store.db().sessions(None, "include", Some("manager")).unwrap_or_default()
    }

    pub fn current_episode(&self) -> Option<Session> {
        let mut sessions = self.episodes();
        sessions.sort_by(|a, b| a.created.total_cmp(&b.created));
        sessions.pop()
    }

    pub fn context_view(&self) -> Value {
        let current = self.current_episode();
        let episodes = self.episodes();
        ctx::debug_document(&self.store, current.as_ref(), &episodes).unwrap_or(Value::Null)
    }

    /// Live facts for each session; roots roll their whole tree up, as the clients' rail counts do.
    pub fn facts(&self, sessions: &[Session]) -> HashMap<String, SessionFacts> {
        let approvals: HashMap<String, u64> = self.runtime.approvals().into_iter().fold(HashMap::new(), |mut acc, a| {
            *acc.entry(a.session_id).or_default() += 1;
            acc
        });
        let questions: HashMap<String, u64> =
            self.runtime.pending_questions(None).into_iter().fold(HashMap::new(), |mut acc, q| {
                if let Some(id) = q.get("session_id").and_then(Value::as_str) {
                    *acc.entry(id.to_owned()).or_default() += 1;
                }
                acc
            });
        let escalated: HashSet<String> = self.runtime.escalations().into_iter().filter(|(_, b)| !b.is_empty()).map(|(s, _)| s).collect();
        let busy: HashSet<String> = self.runtime.running_sessions().into_iter().collect();
        let mut failed: HashSet<String> = HashSet::new();
        for session in sessions {
            if let Ok(turns) = self.store.db().turns_for_session(&session.id)
                && let Some(last) = turns.iter().max_by(|a, b| {
                    a.get("started").and_then(Value::as_f64).unwrap_or(0.0).total_cmp(&b.get("started").and_then(Value::as_f64).unwrap_or(0.0))
                })
                && last.get("status").and_then(Value::as_str) == Some("failed")
            {
                failed.insert(session.id.clone());
            }
        }
        let unread = self.runtime.finished_unread().map(|ids| ids.into_iter().collect::<HashSet<_>>());
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        for session in sessions {
            if let Some(parent) = session.parent_id.as_deref().filter(|p| !p.is_empty()) {
                children.entry(parent.to_owned()).or_default().push(session.id.clone());
            }
        }
        let tree = |root: &str| {
            let mut out = Vec::new();
            let mut stack = vec![root.to_owned()];
            while let Some(current) = stack.pop() {
                out.push(current.clone());
                if let Some(kids) = children.get(&current) {
                    stack.extend(kids.iter().cloned());
                }
            }
            out
        };
        let mut facts = HashMap::new();
        for session in sessions {
            let members = if session.parent_id.is_none() { tree(&session.id) } else { vec![session.id.clone()] };
            facts.insert(
                session.id.clone(),
                SessionFacts {
                    pending_approvals: Some(members.iter().map(|m| approvals.get(m).copied().unwrap_or(0)).sum()),
                    pending_questions: Some(members.iter().map(|m| questions.get(m).copied().unwrap_or(0)).sum()),
                    escalations: Some(members.iter().filter(|m| escalated.contains(*m)).count() as u64),
                    failed: Some(failed.contains(&session.id)),
                    busy: Some(members.iter().any(|m| busy.contains(m))),
                    unread: unread.as_ref().map(|set| set.contains(&session.id)),
                },
            );
        }
        facts
    }

    pub fn states(&self, sessions: &[Session]) -> HashMap<String, &'static str> {
        let facts = self.facts(sessions);
        sessions.iter().map(|s| (s.id.clone(), session_state(s, facts.get(&s.id).copied()).state)).collect()
    }

    pub fn world(&self, project: Option<&nx_types::Project>, roots_only: bool) -> Vec<WorldRow> {
        let project_id = project.map(|p| p.id.as_str());
        let sessions = self.store.db().sessions(project_id, "include", Some("user")).unwrap_or_default();
        let all = if project_id.is_none() {
            sessions.clone()
        } else {
            self.store.db().sessions(None, "include", Some("user")).unwrap_or_default()
        };
        let states = self.states(&all);
        let names: HashMap<String, String> =
            self.store.db().projects(false).unwrap_or_default().into_iter().map(|p| (p.id, p.name)).collect();
        sessions
            .into_iter()
            .filter(|s| !roots_only || s.parent_id.is_none())
            .map(|session| WorldRow {
                handle: self.retriever.handle_for(&session),
                project: names
                    .get(&session.project_id)
                    .cloned()
                    .unwrap_or_else(|| {
                        std::path::Path::new(&session.directory).file_name().and_then(|n| n.to_str()).unwrap_or("").to_owned()
                    }),
                state: states.get(&session.id).copied().unwrap_or("unknown").to_owned(),
                updated: session.updated,
                archived: session.archived != 0,
                session_id: session.id,
                title: session.title,
                why: None,
            })
            .collect()
    }

    pub fn session_summary(&self, session: &Session) -> Value {
        let snapshot = self.store.db().snapshot(&session.id).ok().flatten();
        let tools = snapshot
            .as_ref()
            .and_then(|s| s.get("tools"))
            .cloned()
            .unwrap_or_else(|| json!(self.tool_names()));
        json!({
            "id": session.id, "project_id": null, "directory": session.directory,
            "title": session.title, "agent": session.agent, "kind": session.kind, "parent_id": null, "fork": null,
            "model": session.model, "model_source": "session", "effort": session.effort,
            "effort_source": if session.effort.is_some() { "session" } else { "provider" },
            "tools": tools,
            "disabled_tools": [], "status": if self.runtime.is_running(&session.id) { "busy" } else { "idle" },
            "archived": session.archived != 0, "revision": session.revision, "continued_from": session.continued_from,
            "created": session.created, "updated": session.updated,
            "last_user_message_at": session.last_user_message_at,
            "run_started_at": session.run_started_at, "children": [],
        })
    }

    pub fn tool_names(&self) -> Vec<String> {
        crate::tools::definitions()
            .iter()
            .filter_map(|d| d.get("name").and_then(Value::as_str).map(str::to_owned))
            .collect()
    }

    /// The Manager's system prompt.
    pub fn prompt(&self) -> &'static str {
        PROMPT
    }

    fn project(&self) -> Result<nx_types::Project, nx_store::Error> {
        let home = nx_base::paths::home().map_err(|e| nx_store::Error::Store(e.to_string()))?;
        let path = home.join("manager");
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&path)?;
        let project = self.store.db().project_for_path(&path.to_string_lossy(), Some("Manager"), true)?;
        Ok(project.0)
    }

    fn snapshot(&self, reference: &str) -> Result<Value, StoreError> {
        let definitions = crate::tools::definitions();
        let names: Vec<String> = self.runtime.mcp().names(false);
        let mcp = if names.is_empty() {
            json!({"servers": [], "unavailable": {}, "off": [], "scopes": {}, "listing": ""})
        } else {
            let (full, limit) = self.config.mcp_modes().unwrap_or((false, 25));
            let rows = self.runtime.mcp().listing_rows(&names);
            let listing = self.runtime.mcp().listing(&rows, full, limit as usize);
            let unavailable: Map<String, Value> = names
                .iter()
                .filter(|n| {
                    self.runtime
                        .mcp()
                        .connection_state(n)
                        .and_then(|s| s.get("state").and_then(Value::as_str).map(|st| st != "connected"))
                        .unwrap_or(true)
                })
                .map(|n| {
                    let error = self
                        .runtime
                        .mcp()
                        .connection_state(n)
                        .and_then(|s| s.get("error").and_then(Value::as_str).map(str::to_owned))
                        .unwrap_or_else(|| "not connected".into());
                    (n.clone(), Value::from(error))
                })
                .collect();
            json!({
                "servers": names,
                "unavailable": unavailable,
                "off": [],
                "scopes": names.iter().map(|n| (n.clone(), Value::from("global"))).collect::<Map<_, _>>(),
                "listing": listing,
            })
        };
        let mut defs: Vec<Value> = definitions.clone();
        if !names.is_empty() {
            for definition in definitions_for_mcp(mcp["listing"].as_str().unwrap_or("")) {
                defs.push(definition);
            }
        }
        let tool_names: Vec<Value> = defs.iter().filter_map(|d| d.get("name").cloned()).collect();
        let tool_definitions: Map<String, Value> = defs
            .iter()
            .filter_map(|d| d.get("name").and_then(Value::as_str).map(|n| (n.to_owned(), d.clone())))
            .collect();
        let home = nx_base::paths::home().unwrap_or_default();
        Ok(json!({
            "version": 1, "origin": "manager", "created": nx_base::time::now(), "kind": "manager",
            "agent": {"name": "manager", "model": reference, "effort": self.settings().effort, "steps": MAX_STEPS,
                      "source": "builtin", "path": null, "fingerprint": "builtin"},
            "tools": tool_names, "tool_definitions": tool_definitions, "mcp": mcp,
            "system_prompt": PROMPT, "directory": home.join("manager"),
        }))
    }

    pub fn new_episode(&self, reference: &str, continued_from: Option<&str>) -> Result<Session, StoreError> {
        let project = self.project()?;
        let snapshot = self.snapshot(reference)?;
        let mut new = nx_store::NewSession::new("Manager", "manager");
        new.model = reference.to_owned();
        new.permission = "allow".into();
        new.effort = Some(self.settings().effort).filter(|e| !e.is_empty());
        new.kind = "manager".into();
        new.snapshot = Some(snapshot);
        new.directory = Some(project.path.clone());
        new.continued_from = continued_from.map(str::to_owned);
        let session = self.store.db().create_session(&project, new)?;
        self.store.db().set_preference(EPISODE_PREF, Some(&session.id))?;
        {
            let mut state = lock_state(self);
            state.baseline = None;
            state.pending_baseline = None;
        }
        let json = self.session_summary(&session);
        let _ = self.events.publish("session.created", json.clone(), Publish::session(session.id.clone()));
        let _ = self.events.publish("manager.session", json!({"session": json}), Publish::default());
        Ok(session)
    }

    /// The episode this turn runs in, whether it is a fresh one, and the recap it starts from.
    pub async fn admit(&self, target_id: Option<&str>) -> Result<(Session, bool, Option<String>), StoreError> {
        let settings = self.settings();
        let episode = match target_id {
            Some(id) => Some(self.store.db().session(id)?).flatten(),
            None => self.current_episode(),
        };
        if target_id.is_some() && episode.as_ref().is_none_or(|e| e.kind != "manager" || e.archived != 0) {
            return Err(StoreError::Message("the selected Manager session is unavailable".into()));
        }
        match episode {
            Some(episode) if episode.archived == 0 => {
                if episode.model != settings.model || episode.effort.as_deref().unwrap_or("") != settings.effort {
                    let update = nx_store::SessionUpdate {
                        model: Some(settings.model.clone()),
                        effort: Some(settings.effort.clone()),
                        ..Default::default()
                    };
                    let updated = self.store.db().update_session(&episode.id, update)?;
                    return Ok((updated.unwrap_or(episode), false, None));
                }
                Ok((episode, false, None))
            }
            episode => {
                let (recap, continued_from) = match &episode {
                    Some(episode) => (self.recap(episode).await, Some(episode.id.clone())),
                    None => (None, None),
                };
                if let Some(mcp_names) = Some(self.runtime.mcp().names(false)).filter(|n| !n.is_empty()) {
                    let _ = self.runtime.mcp().connect_all(mcp_names).await;
                }
                Ok((self.new_episode(&settings.model, continued_from.as_deref())?, true, recap))
            }
        }
    }

    /// Written before the episode closes: deterministic parts always, a same-model narrative if it works.
    pub async fn recap(&self, episode: &Session) -> Option<String> {
        let presented = lock_state(self).presented.clone();
        let finished: Vec<String> = self.runtime.finished_unread().unwrap_or_default();
        let _ = finished;
        let approvals: Vec<String> = self.runtime.approvals().into_iter().map(|a| a.id).collect();
        let questions: Vec<String> =
            self.runtime.pending_questions(None).into_iter().filter_map(|q| q.get("id").and_then(Value::as_str).map(str::to_owned)).collect();
        let open_items: Vec<String> = presented
            .keys()
            .filter_map(|item| {
                if approvals.contains(item) {
                    Some(format!("approval {item} was shown and has no answer yet"))
                } else if questions.contains(item) {
                    Some(format!("question {item} was shown and has no answer yet"))
                } else {
                    None
                }
            })
            .collect();
        let audit = self.store.db().audit(200, None).unwrap_or_default();
        let mut recap = ctx::build_recap(&self.store, &episode.id, &audit, &open_items, "").ok()?;
        let material = ctx::narrative_material(&self.store, &episode.id).unwrap_or_default();
        if !material.is_empty() {
            let narrated = match &self.narrator {
                Some(narrator) => narrator(material).await,
                None => Err("no narrator configured".into()),
            };
            if let Ok(text) = narrated {
                recap.narrative = py_strip(&text).to_owned();
            }
        }
        Some(recap.text())
    }

    fn pending_refs(&self) -> BTreeMap<String, (String, String)> {
        let mut refs = BTreeMap::new();
        let mut add = |kind: &str, item_id: String, session_id: &str| {
            let Ok(Some(session)) = self.store.db().session(session_id) else { return };
            if self.store.is_hidden(Some(session_id)) || session.kind == "manager" {
                return;
            }
            refs.insert(item_id, (kind.to_owned(), self.retriever.handle_for(&session)));
        };
        for approval in self.runtime.approvals() {
            add("approval", approval.id, &approval.session_id);
        }
        for question in self.runtime.pending_questions(None) {
            let Some(id) = question.get("id").and_then(Value::as_str) else { continue };
            let Some(session_id) = question.get("session_id").and_then(Value::as_str) else { continue };
            add("question", id.to_owned(), session_id);
        }
        refs
    }

    pub fn view_names_public(&self, view: Option<&crate::view::View>) -> HashMap<String, String> {
        self.view_names(view)
    }

    fn view_names(&self, view: Option<&crate::view::View>) -> HashMap<String, String> {
        let mut names = HashMap::new();
        let Some(view) = view else { return names };
        if let Some(project_id) = &view.project
            && let Ok(Some(project)) = self.store.db().project(project_id)
        {
            names.insert("project".into(), project.name);
        }
        if let Some(session_id) = &view.session
            && let Ok(Some(session)) = self.store.db().session(session_id)
            && session.kind == "user"
        {
            names.insert("handle".into(), self.retriever.handle_for(&session));
            names.insert("session".into(), session.title);
        }
        names
    }

    pub(crate) fn view_for_turn(&self, call: &Call) -> Option<String> {
        let view = self.holder_view.current(Some(&call.stream_id));
        let key = view.as_ref().map(|v| (v.project.clone(), v.session.clone(), v.panel.clone()));
        let mut state = lock_state(self);
        if state.told_view_set && state.told_view == key {
            return None;
        }
        if view.is_none() && !state.told_view_set {
            return Some(ctx::view_line(None, &HashMap::new()));
        }
        state.told_view = key;
        state.told_view_set = true;
        drop(state);
        let names = self.view_names(view.as_ref());
        let value = view.map(|v| json!({"project": v.project, "session": v.session, "panel": v.panel}));
        Some(ctx::view_line(value.as_ref(), &names))
    }

    /// Run one queued utterance as the Manager's turn. The caller is the call's worker task.
    pub async fn run_turn(&self, call: &Call, utterance: Utterance) {
        let (turns, index) = {
            let mut state = lock_state(self);
            if let Some(c) = state.call.as_mut().filter(|c| c.call_id == call.call_id) {
                c.turns += 1;
                (c.turns, c.turns)
            } else {
                (0, 0)
            }
        };
        let _ = turns;
        let mut turn = TurnState::new(utterance.turn_id.clone(), utterance.source.clone(), utterance.text.clone(), index);
        turn.delegation_id = utterance.delegation_id.clone();
        turn.episode_id = utterance.episode_id.clone();
        turn.voice_transcript = utterance.voice_transcript.clone();
        turn.local = utterance.local.clone();
        lock_state(self).turn = Some(turn.clone());
        self.set_phase(call, "thinking");
        let outcome = self.execute(call, &mut turn).await;
        if let Err(message) = outcome {
            self.fail(call, &turn, "manager_error", &message, "Try again; if it keeps failing, run nexus doctor.");
        }
        let error = {
            let mut state = lock_state(self);
            state.turn = None;
            if let Some(d) = turn.delegation_id.as_deref() {
                state.voice_work.remove(&format!("{}:{d}", call.call_id));
            }
            state.call.as_ref().filter(|c| c.call_id == call.call_id).and_then(|c| c.error.clone())
        };
        self.note_activity(Some(&call.call_id));
        let error_text = error.and_then(|e| e.get("message").and_then(Value::as_str).map(str::to_owned));
        if let Some(live) = lock_state(self).live.clone() {
            live.turn_done(
                turn.delegation_id.as_deref(),
                !turn.spoken.is_empty(),
                if turn.spoken.is_empty() { error_text.as_deref() } else { None },
            );
        }
        self.set_phase(call, "idle");
    }

    fn set_phase(&self, call: &Call, phase: &str) {
        let updated = {
            let mut state = lock_state(self);
            match state.call.as_mut().filter(|c| c.active && c.call_id == call.call_id) {
                Some(c) if c.phase != phase => {
                    c.phase = phase.to_owned();
                    Some(c.clone())
                }
                _ => None,
            }
        };
        if let Some(updated) = updated {
            self.publish_state(&updated);
        }
    }

    fn fail(&self, call: &Call, turn: &TurnState, code: &str, message: &str, fix: &str) {
        let mut error = Map::new();
        error.insert("code".into(), code.into());
        error.insert("message".into(), message.into());
        error.insert("fix".into(), fix.into());
        let changed = {
            let mut state = lock_state(self);
            match state.call.as_mut().filter(|c| c.call_id == call.call_id) {
                Some(c) if c.error.as_ref() != Some(&error) => {
                    c.error = Some(error);
                    true
                }
                _ => false,
            }
        };
        if changed
            && let Some(updated) = lock_state(self).call.clone().filter(|c| c.call_id == call.call_id)
        {
            self.publish_state(&updated);
        }
        let text = format!("{message} {fix}").trim().to_owned();
        let mut data = Map::new();
        data.insert("turn_id".into(), turn.turn_id.clone().into());
        data.insert("role".into(), "manager".into());
        data.insert("text".into(), text.into());
        data.insert("final".into(), true.into());
        self.publish("manager.caption", data);
    }

    async fn execute(&self, call: &Call, turn: &mut TurnState) -> Result<(), String> {
        let (episode, first, recap) = self.admit(turn.episode_id.as_deref()).await.map_err(|e| e.to_string())?;
        turn.episode_id = Some(episode.id.clone());
        let has_user = self
            .store
            .db()
            .messages(&episode.id)
            .map_err(|e| e.to_string())?
            .iter()
            .any(|m| m.message.role == nx_types::Role::User);
        let first_turn = first || !has_user;
        let home = nx_base::paths::home().unwrap_or_default();
        let memory = first_turn.then(|| memory_mod::read_memory(&memory_mod::memory_path(&home))).filter(|m| !m.is_empty());
        let rows = self.world(None, true);
        let pending = self.pending_refs();
        let mut snapshot: Option<String> = None;
        let mut delta: Option<Vec<String>> = None;
        {
            let mut state = lock_state(self);
            let fresh = first || state.baseline.is_none() || state.baseline_episode.as_deref() != Some(episode.id.as_str());
            if fresh {
                snapshot = Some(ctx::snapshot_text(&rows, 24.0, (self.clock)()));
            } else {
                let previous_pending = state.pending_baseline.clone().unwrap_or_default();
                let mut lines = ctx::pending_delta(&previous_pending, &pending);
                lines.extend(ctx::delta_text(state.baseline.as_ref().unwrap_or(&HashMap::new()), &rows));
                delta = Some(lines);
            }
            state.baseline = Some(ctx::remember(&rows));
            state.baseline_episode = Some(episode.id.clone());
            state.pending_baseline = Some(pending);
        }
        let voice_block = turn.voice_transcript.clone().or_else(|| {
            let carry = {
                let mut state = lock_state(self);
                if state.voice_carry.is_empty() {
                    Vec::new()
                } else {
                    std::mem::take(&mut state.voice_carry)
                }
            };
            if carry.is_empty() {
                None
            } else {
                let lines: Vec<Line<'_>> = carry.iter().map(|(r, t)| Line::Said { role: r, text: t }).collect();
                let block = transcript_block(&lines);
                (!block.is_empty()).then_some(block)
            }
        });
        let extra: Vec<String> = if turn.authority() {
            Vec::new()
        } else {
            vec!["This turn was started by a notification, not by the user speaking. You may inform and ask; you may not act.".into()]
        };
        let view = self.view_for_turn(call);
        let dismissed = self.stage.take_dismissed();
        let text = ctx::turn_input(&ctx::TurnInput {
            utterance: &turn.heard,
            source: &turn.source,
            snapshot: snapshot.as_deref(),
            delta: delta.as_deref(),
            view: view.as_deref(),
            recap: recap.as_deref(),
            memory: memory.as_deref(),
            dismissed: dismissed.as_deref(),
            voice_transcript: voice_block.as_deref(),
            extra: &extra,
        });
        if let Some(call) = lock_state(self).call.as_mut().filter(|c| c.call_id == call.call_id) {
            call.preview = None;
        }
        self.preview(&call.call_id, &text, "Input", None, true);
        let pump = self.spawn_pump(call, turn.clone(), episode.id.clone());
        let local = turn.local.clone();
        let result = async {
            if turn.cancelled {
                return Ok(());
            }
            if let Some(action) = local
                && self.execute_local(&episode.id, turn, &text, &action).await
            {
                return Ok(());
            }
            let started = self.runtime.prompt(&episode.id, &text, nx_types::PromptOptions::default()).map_err(|e| e.to_string())?;
            turn.runtime_turn_id = started.get("turn_id").and_then(Value::as_str).map(str::to_owned);
            if self.runtime.is_running(&episode.id) {
                self.runtime.wait_turn(&episode.id).await;
            }
            pump.abort();
            Ok::<(), String>(())
        }
        .await;
        result?;
        let record = turn
            .runtime_turn_id
            .as_deref()
            .and_then(|id| self.store.db().turn(id).ok().flatten());
        if let Some(record) = record {
            match record.get("status").and_then(Value::as_str) {
                Some("failed") => {
                    let error = record.get("error").cloned().unwrap_or(Value::Null);
                    let (code, message, fix) = error_for(&error);
                    self.fail(call, turn, code, &message, fix);
                }
                Some("completed") => {
                    let changed = {
                        let mut state = lock_state(self);
                        match state.call.as_mut().filter(|c| c.call_id == call.call_id) {
                            Some(c) if c.error.is_some() => {
                                c.error = None;
                                true
                            }
                            _ => false,
                        }
                    };
                    if changed
                        && let Some(updated) = lock_state(self).call.clone().filter(|c| c.call_id == call.call_id)
                    {
                        self.publish_state(&updated);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn execute_local(&self, episode_id: &str, turn: &TurnState, text: &str, action: &menu::Binding) -> bool {
        let tools = self.tools.clone();
        let args = match action.action.as_str() {
            "answer" => json!({"handle": action.handle, "question": action.request_id, "answers": [
                {"question_id": action.question_id, "selected": [action.option_id]}]}),
            "decide" => json!({"handle": action.handle, "approval": action.request_id, "allow": action.allow}),
            "relay" => json!({"handle": action.handle, "text": turn.heard}),
            _ => return false,
        };
        let called = match action.action.as_str() {
            "answer" => tools.answer_question(self, &args).await,
            "decide" => tools.decide_approval(self, &args).await,
            _ => tools.send_to_session(self, &args).await,
        };
        if let Err(error) = called {
            tracing::info!(%error, "tier-1 action refused");
            return false;
        }
        let sentence = match action.action.as_str() {
            "answer" => format!("Answered {}: {}.", action.handle, action.label),
            "decide" => format!(
                "{} {} to {}.",
                if action.allow == Some(true) { "Allowed" } else { "Denied" },
                action.handle,
                action.summary
            ),
            _ => format!("Sent your words to {}.", action.handle),
        };
        let sentence = redact(&sentence);
        for (role, content) in [(nx_types::Role::User, text.to_owned()), (nx_types::Role::Assistant, sentence)] {
            let message = nx_types::Message::new(role, vec![nx_types::Part::Text(nx_types::Text::new(content))]);
            let Ok(stored) = self.store.db().append_message(episode_id, &message, None, &[]) else { return false };
            let _ = self.runtime.publish_message(episode_id, &stored);
        }
        true
    }

    /// A bounded debug excerpt, never a conversation/history surface.
    pub fn preview(&self, call_id: &str, text: &str, source: &str, tool: Option<Value>, force: bool) {
        preview_via(&self.state, self.events.as_ref(), call_id, text, source, tool, force, &self.clock);
    }

    /// Turn the episode's streamed text into `manager.speech`, one sentence at a time.
    fn spawn_pump(&self, call: &Call, mut turn: TurnState, episode_id: String) -> tokio::task::JoinHandle<()> {
        let mut events = self.events.subscribe();
        let sink = self.events.clone();
        let state = self.state.clone();
        let clock = self.clock.clone();
        let call_id = call.call_id.clone();
        let stream_id = call.stream_id.clone();
        let mode = self.settings().mode;
        tokio::spawn(async move {
            use futures::StreamExt;
            let mut splitter = SentenceSplitter::default();
            let mut fed = false;
            let mut preview_text = String::new();
            let mut preview_source = "Response".to_owned();
            while let Some(event) = events.next().await {
                if event.get("session_id").and_then(Value::as_str) != Some(episode_id.as_str()) {
                    continue;
                }
                let data = event.get("data").cloned().unwrap_or_else(|| json!({}));
                let kind = event.get("type").and_then(Value::as_str).unwrap_or("").to_owned();
                match kind.as_str() {
                    "text_delta" | "reasoning_delta" => {
                        let source = if kind == "text_delta" { "Response" } else { "Reasoning" };
                        if source != preview_source {
                            preview_text.clear();
                        }
                        preview_source = source.to_owned();
                        preview_text.push_str(data.get("text").and_then(Value::as_str).unwrap_or(""));
                        preview_via(&state, sink.as_ref(), &call_id, &preview_text, &preview_source, None, false, &clock);
                    }
                    "tool_start" | "tool_end" => {
                        let tool_call = data.get("call").cloned().unwrap_or_else(|| json!({}));
                        let args = data
                            .get("args")
                            .cloned()
                            .unwrap_or_else(|| tool_call.get("arguments").cloned().unwrap_or_else(|| json!({})));
                        let args = match args {
                            Value::String(raw) => serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw)),
                            other => other,
                        };
                        let pretty = nx_base::json::py_dumps(
                            &args,
                            &nx_base::json::PyOptions { ensure_ascii: false, indent: Some(2), ..Default::default() },
                        );
                        let arguments = redact(&pretty);
                        let clipped = arguments.chars().count() > 4096;
                        let arguments: String = arguments.chars().take(4096).collect();
                        let status = if kind == "tool_start" { "running" } else { "done" };
                        let mut tool = json!({"name": tool_call.get("name").and_then(Value::as_str).unwrap_or("tool"),
                                              "arguments": arguments, "clipped": clipped, "status": status});
                        if kind == "tool_end" {
                            let result = data.get("result").cloned().unwrap_or_else(|| json!({}));
                            tool["status"] = Value::from(
                                if result.get("is_error").and_then(Value::as_bool).unwrap_or(false) { "failed" } else { "done" },
                            );
                            let output = result.get("output").map(value_string).unwrap_or_default();
                            preview_via(&state, sink.as_ref(), &call_id, &output, "Tool result", Some(tool), true, &clock);
                        } else {
                            preview_via(&state, sink.as_ref(), &call_id, &preview_text, &preview_source, Some(tool), true, &clock);
                        }
                    }
                    _ => {}
                }
                if kind == "text_delta" {
                    fed = true;
                    for sentence in splitter.feed(data.get("text").and_then(Value::as_str).unwrap_or("")) {
                        emit_sentence(&state, sink.as_ref(), &call_id, &stream_id, &mode, &mut turn, &sentence);
                    }
                } else if kind == "message.added" && data.get("role").and_then(Value::as_str) == Some("assistant") {
                    let whole: String = data
                        .get("parts")
                        .and_then(Value::as_array)
                        .map(|parts| {
                            parts
                                .iter()
                                .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                                .filter_map(|p| p.get("text").and_then(Value::as_str))
                                .collect::<Vec<_>>()
                                .join("")
                        })
                        .unwrap_or_default();
                    if !fed {
                        for sentence in splitter.feed(&whole) {
                            emit_sentence(&state, sink.as_ref(), &call_id, &stream_id, &mode, &mut turn, &sentence);
                        }
                    }
                    for sentence in splitter.flush() {
                        emit_sentence(&state, sink.as_ref(), &call_id, &stream_id, &mode, &mut turn, &sentence);
                    }
                    fed = false;
                    let shown = if preview_text.is_empty() { whole } else { preview_text.clone() };
                    preview_via(&state, sink.as_ref(), &call_id, &shown, &preview_source, None, true, &clock);
                }
            }
        })
    }

    /// `after_turn`: refresh a topic line if the Manager is on and the topic moved.
    pub fn after_turn(&self, session_id: &str) {
        if !self.settings().enabled {
            return;
        }
        let session_id = session_id.to_owned();
        if let Some(this) = self.self_arc() {
            tokio::spawn(async move {
                this.topics.schedule(&[session_id]).await;
            });
        }
    }

    pub async fn shutdown(&self) {
        let active = lock_state(self).call.clone().filter(|c| c.active);
        if let Some(call) = active {
            let retired = self.retire(&call, false);
            self.teardown(retired).await;
        }
        self.topics.drain().await;
    }
}

fn emit_sentence(
    state: &Mutex<State>,
    events: &dyn EventSink,
    call_id: &str,
    stream_id: &str,
    mode: &str,
    turn: &mut TurnState,
    sentence: &str,
) {
    if turn.muted {
        return;
    }
    let updated = {
        let mut guard = crate::retrieval::lock(state);
        match guard.call.as_mut().filter(|c| c.call_id == call_id && c.active && c.stream_id == stream_id) {
            Some(c) if c.phase != "replying" => {
                c.phase = "replying".into();
                Some(json!({"call_id": c.call_id, "active": c.active, "phase": c.phase, "holder": c.client_id,
                            "mode": mode, "working": true, "error": c.error, "preview": c.preview}))
            }
            Some(_) => None,
            None => return,
        }
    };
    if let Some(data) = updated {
        let _ = events.publish("manager.state", data, Publish::default());
    }
    let sentence = redact(sentence);
    turn.spoken.push(sentence.clone());
    let payload = json!({"call_id": call_id, "turn_id": turn.turn_id, "seq": turn.seq, "text": sentence, "urgent": false});
    let _ = events.publish("manager.speech", payload, Publish::default());
    turn.seq += 1;
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

/// `textwrap.wrap(line, 100)`: break long lines at spaces, keeping long words whole.
fn wrap_text(line: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut count = 0;
    for word in line.split(is_py_space).filter(|w| !w.is_empty()) {
        let size = word.chars().count();
        if count > 0 && count + 1 + size > width {
            out.push(std::mem::take(&mut current));
            count = 0;
        }
        if count > 0 {
            current.push(' ');
            count += 1;
        }
        current.push_str(word);
        count += size;
    }
    if count > 0 || out.is_empty() {
        out.push(current);
    }
    out
}

fn value_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn error_for(error: &Value) -> (&'static str, String, &'static str) {
    let kind = error.get("kind").and_then(Value::as_str).unwrap_or("");
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .unwrap_or("the Manager's model failed")
        .to_owned();
    if kind == "auth" {
        return ("model_unavailable", message, "Sign in again with nexus login, or choose another model in Settings, Manager.");
    }
    if kind == "provider" {
        return ("model_failed", message, "Try again in a moment, or choose another model in Settings, Manager.");
    }
    ("model_unavailable", message, "Choose a model in Settings, Manager.")
}

/// The MCP tool definitions a Manager snapshot adds (`mcp_tool_search` and `mcp_call`).
fn definitions_for_mcp(listing: &str) -> Vec<Value> {
    vec![json!({
        "name": "mcp_tool_search",
        "description": "Find MCP tools and get their definitions. A keyword query ranks the tools of the connected servers; a server name lists that server's tools.",
        "parameters": {"type": "object", "properties": {
            "server": {"type": "string"}, "query": {"type": "string"}}, "required": [], "additionalProperties": false},
    }), json!({
        "name": "mcp_call",
        "description": format!("Call one MCP tool, as mcp_tool_search shows it.\\n\\n{listing}"),
        "parameters": {"type": "object", "properties": {
            "tool": {"type": "string"}, "arguments": {"type": "object"}},
            "required": ["tool"], "additionalProperties": false},
    })]
}

#[derive(Debug)]
pub enum StartError {
    Conflict(Conflict),
    Store(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict(c) => f.write_str(&c.message),
            Self::Store(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for StartError {}

#[derive(Debug)]
pub enum SayError {
    Forbidden(Forbidden),
    Conflict(Conflict),
    Value(String),
}

impl std::fmt::Display for SayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forbidden(e) => f.write_str(&e.0),
            Self::Conflict(e) => f.write_str(&e.message),
            Self::Value(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for SayError {}

#[derive(Debug)]
pub enum ChoiceError {
    Conflict(Conflict),
    Value(String),
}

impl std::fmt::Display for ChoiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict(c) => f.write_str(&c.message),
            Self::Value(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ChoiceError {}

#[derive(Debug)]
pub enum StoreError {
    Store(nx_store::Error),
    Message(String),
}

impl From<nx_store::Error> for StoreError {
    fn from(error: nx_store::Error) -> Self {
        Self::Store(error)
    }
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Store(e) => e.fmt(f),
            Self::Message(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for StoreError {}
