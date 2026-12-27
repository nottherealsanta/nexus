//! Revisioned transcript primitives with conservative overlap joins.
//!
//! Text-only overlap is ambiguous, so matching words are reported but never removed.
use crate::{ErrorKind, RecorderError, Result};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;

pub const MAX_ATTEMPTS: u32 = 3;
pub const STATUSES: [&str; 4] = ["provisional", "final", "error", "skipped"];
pub const DEFAULT_MAX_OVERLAP_TOKENS: usize = 32;
pub const DEFAULT_MAX_ACTIVE_SEGMENTS: usize = 512;
pub const DEFAULT_MAX_TEXT_CHARS: usize = 8_192;

fn invalid(code: &str, message: &str) -> RecorderError {
    RecorderError::invalid(code, message)
}
fn invalid_with(code: &str, message: &str, key: &str, value: Value) -> RecorderError {
    invalid(code, message).with(key, value)
}
fn field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object()?.get(key)
}
fn u64_field(v: &Value, key: &str) -> Option<u64> {
    field(v, key)?.as_u64()
}
fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    field(v, key)?.as_str()
}
fn bool_field(v: &Value, key: &str, default: bool) -> bool {
    field(v, key).and_then(Value::as_bool).unwrap_or(default)
}
fn json_u64(v: u64) -> Value {
    Value::from(v)
}
fn ensure_object(v: &Value) -> Result<()> {
    if v.is_object() {
        Ok(())
    } else {
        Err(invalid("invalid_document", "transcript document is missing required fields"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinPolicy {
    pub max_overlap_tokens: usize,
}
impl Default for JoinPolicy {
    fn default() -> Self {
        Self { max_overlap_tokens: DEFAULT_MAX_OVERLAP_TOKENS }
    }
}
impl JoinPolicy {
    pub fn new(max_overlap_tokens: usize) -> Result<Self> {
        if max_overlap_tokens == 0 {
            Err(invalid("invalid_policy", "max_overlap_tokens must be a positive integer"))
        } else {
            Ok(Self { max_overlap_tokens })
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinResult {
    pub text: String,
    pub overlap_tokens: usize,
    pub uncertain: bool,
    pub reason: String,
}
impl JoinResult {
    pub fn document(&self) -> Value {
        let mut m = Map::new();
        m.insert("text".into(), Value::String(self.text.clone()));
        m.insert("overlap_tokens".into(), Value::from(self.overlap_tokens as u64));
        m.insert("uncertain".into(), Value::Bool(self.uncertain));
        m.insert("reason".into(), Value::String(self.reason.clone()));
        Value::Object(m)
    }
}

fn tokens(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_alphanumeric() || chars[i] == '_' {
            let start = i;
            i += 1;
            while i < chars.len() {
                if chars[i].is_alphanumeric()
                    || chars[i] == '_'
                    || ((chars[i] == '\'' || chars[i] == '’')
                        && i + 1 < chars.len()
                        && (chars[i + 1].is_alphanumeric() || chars[i + 1] == '_'))
                {
                    i += 1;
                } else {
                    break;
                }
            }
            let token: String = chars[start..i].iter().collect();
            out.push(token.nfkc().case_fold().collect());
        } else {
            i += 1;
        }
    }
    out
}
fn proper_border(t: &[String]) -> bool {
    (1..t.len()).any(|n| t[..t.len() - n] == t[n..])
}
pub fn join_boundary(previous_text: &str, text: &str, overlap: bool, policy: Option<&JoinPolicy>) -> JoinResult {
    if !overlap {
        return JoinResult { text: text.into(), overlap_tokens: 0, uncertain: false, reason: "no_overlap".into() };
    }
    let (a, b) = (tokens(previous_text), tokens(text));
    if a.is_empty() || b.is_empty() {
        return JoinResult { text: text.into(), overlap_tokens: 0, uncertain: false, reason: "no_match".into() };
    }
    let limit = policy.map(|p| p.max_overlap_tokens).unwrap_or(DEFAULT_MAX_OVERLAP_TOKENS).min(a.len()).min(b.len());
    let n = (1..=limit).rev().find(|&n| a[a.len() - n..] == b[..n]).unwrap_or(0);
    if n == 0 {
        return JoinResult { text: text.into(), overlap_tokens: 0, uncertain: false, reason: "no_match".into() };
    }
    let reason = if n == 1 {
        "ambiguous_short"
    } else if proper_border(&b[..n]) {
        "ambiguous_repetition"
    } else {
        "ambiguous_overlap"
    };
    JoinResult { text: text.into(), overlap_tokens: n, uncertain: true, reason: reason.into() }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptSegment {
    pub segment_id: u64,
    pub revision: u64,
    pub start: u64,
    pub end: u64,
    pub status: String,
    pub raw_text: String,
    pub text: String,
    pub attempt: u32,
    pub generation: u64,
    pub window_start: Option<u64>,
    pub uncertain_join: bool,
    pub join: String,
    pub retranscription_token: Option<String>,
}
impl TranscriptSegment {
    pub fn new(
        segment_id: u64,
        revision: u64,
        start: u64,
        end: u64,
        status: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        let text = text.into();
        Self {
            segment_id,
            revision,
            start,
            end,
            status: status.into(),
            raw_text: text.clone(),
            text,
            attempt: 1,
            generation: 0,
            window_start: None,
            uncertain_join: false,
            join: "none".into(),
            retranscription_token: None,
        }
    }
    pub fn as_document(&self) -> Value {
        let mut m = Map::new();
        m.insert("segment_id".into(), json_u64(self.segment_id));
        m.insert("revision".into(), json_u64(self.revision));
        m.insert("start".into(), json_u64(self.start));
        m.insert("end".into(), json_u64(self.end));
        m.insert("status".into(), Value::String(self.status.clone()));
        m.insert("text".into(), Value::String(self.text.clone()));
        m.insert("raw_text".into(), Value::String(self.raw_text.clone()));
        m.insert("attempt".into(), Value::from(self.attempt));
        m.insert("generation".into(), json_u64(self.generation));
        m.insert("window_start".into(), json_u64(self.window_start.unwrap_or(self.start)));
        m.insert("uncertain_join".into(), Value::Bool(self.uncertain_join));
        m.insert("join".into(), Value::String(self.join.clone()));
        m.insert(
            "retranscription_token".into(),
            self.retranscription_token.clone().map(Value::String).unwrap_or(Value::Null),
        );
        Value::Object(m)
    }
    pub fn from_document(v: &Value) -> Result<Self> {
        ensure_object(v)?;
        let id = u64_field(v, "segment_id")
            .ok_or_else(|| invalid("invalid_document", "transcript document is missing required fields"))?;
        let revision = u64_field(v, "revision")
            .ok_or_else(|| invalid("invalid_document", "transcript document is missing required fields"))?;
        let start = u64_field(v, "start")
            .ok_or_else(|| invalid("invalid_document", "transcript document is missing required fields"))?;
        let end = u64_field(v, "end")
            .ok_or_else(|| invalid("invalid_document", "transcript document is missing required fields"))?;
        let status = str_field(v, "status")
            .ok_or_else(|| invalid("invalid_document", "transcript document is missing required fields"))?
            .to_owned();
        let raw = str_field(v, "raw_text").or_else(|| str_field(v, "text")).unwrap_or("").to_owned();
        let text = str_field(v, "text").unwrap_or(&raw).to_owned();
        let attempt = field(v, "attempt").and_then(Value::as_u64).unwrap_or(1).min(u32::MAX as u64) as u32;
        let generation = u64_field(v, "generation").unwrap_or(0);
        let window_start = match field(v, "window_start") {
            None | Some(Value::Null) => None,
            Some(x) => Some(
                x.as_u64()
                    .ok_or_else(|| invalid("invalid_document", "transcript document is missing required fields"))?,
            ),
        };
        let join = str_field(v, "join").unwrap_or("none").to_owned();
        let token = match field(v, "retranscription_token") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            _ => return Err(invalid("invalid_document", "transcript document is missing required fields")),
        };
        Ok(Self {
            segment_id: id,
            revision,
            start,
            end,
            status,
            raw_text: raw,
            text,
            attempt,
            generation,
            window_start,
            uncertain_join: bool_field(v, "uncertain_join", false),
            join,
            retranscription_token: token,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyResult {
    pub accepted: bool,
    pub reason: String,
    pub segment: Option<TranscriptSegment>,
    pub changed: Vec<u64>,
    pub evicted: Vec<TranscriptSegment>,
}
impl ApplyResult {
    fn new(accepted: bool, reason: &str) -> Self {
        Self { accepted, reason: reason.into(), segment: None, changed: Vec::new(), evicted: Vec::new() }
    }
    pub fn applied(&self) -> bool {
        self.accepted && self.reason == "applied"
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptPage {
    pub through_segment_id: u64,
    pub segments: Vec<TranscriptSegment>,
    pub revisions: Vec<TranscriptSegment>,
}
impl TranscriptPage {
    pub fn documents(&self) -> Vec<Value> {
        self.segments.iter().map(TranscriptSegment::as_document).collect()
    }
    pub fn revision_documents(&self) -> Vec<Value> {
        self.revisions.iter().map(TranscriptSegment::as_document).collect()
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptCheckpoint {
    pub generation: u64,
    pub paged_through: i64,
    pub last_paged: Option<TranscriptSegment>,
    pub revision_floors: Vec<(u64, u64)>,
}
impl TranscriptCheckpoint {
    pub fn as_document(&self) -> Value {
        let mut m = Map::new();
        m.insert("generation".into(), json_u64(self.generation));
        m.insert("paged_through".into(), Value::from(self.paged_through));
        m.insert(
            "last_paged".into(),
            self.last_paged.as_ref().map(TranscriptSegment::as_document).unwrap_or(Value::Null),
        );
        m.insert(
            "revision_floors".into(),
            Value::Array(
                self.revision_floors.iter().map(|(a, b)| Value::Array(vec![json_u64(*a), json_u64(*b)])).collect(),
            ),
        );
        Value::Object(m)
    }
    pub fn from_document(v: &Value) -> Result<Self> {
        ensure_object(v)?;
        let generation = u64_field(v, "generation")
            .ok_or_else(|| invalid("invalid_checkpoint", "transcript checkpoint is missing or invalid fields"))?;
        let paged = field(v, "paged_through")
            .and_then(Value::as_i64)
            .ok_or_else(|| invalid("invalid_checkpoint", "transcript checkpoint is missing or invalid fields"))?;
        let last = match field(v, "last_paged") {
            None | Some(Value::Null) => None,
            Some(x) => Some(
                TranscriptSegment::from_document(x)
                    .map_err(|_| invalid("invalid_checkpoint", "transcript checkpoint is missing or invalid fields"))?,
            ),
        };
        let mut floors = Vec::new();
        if let Some(arr) = field(v, "revision_floors").and_then(Value::as_array) {
            for pair in arr {
                let p = pair.as_array().ok_or_else(|| {
                    invalid("invalid_checkpoint", "transcript checkpoint is missing or invalid fields")
                })?;
                if p.len() < 2 {
                    return Err(invalid("invalid_checkpoint", "transcript checkpoint is missing or invalid fields"));
                }
                floors.push((p[0].as_i64().unwrap_or(0) as u64, p[1].as_i64().unwrap_or(0) as u64));
            }
        }
        Ok(Self { generation, paged_through: paged, last_paged: last, revision_floors: floors })
    }
}

#[derive(Clone, Debug)]
pub struct TranscriptConfig {
    pub generation: u64,
    pub policy: JoinPolicy,
    pub live_revisions_per_segment: usize,
    pub max_active_segments: usize,
    pub max_text_chars: usize,
}
impl Default for TranscriptConfig {
    fn default() -> Self {
        Self {
            generation: 0,
            policy: JoinPolicy::default(),
            live_revisions_per_segment: 8,
            max_active_segments: DEFAULT_MAX_ACTIVE_SEGMENTS,
            max_text_chars: DEFAULT_MAX_TEXT_CHARS,
        }
    }
}
pub type PersistenceSink = Arc<dyn Fn(&[TranscriptSegment]) -> Result<()> + Send + Sync>;
#[derive(Default)]
struct State {
    history: BTreeMap<u64, Vec<TranscriptSegment>>,
    current: BTreeMap<u64, TranscriptSegment>,
    reserved: BTreeMap<u64, u64>,
    tokens: BTreeMap<u64, String>,
    paged: i64,
    last: Option<TranscriptSegment>,
}
impl std::fmt::Debug for Transcript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transcript").field("generation", &self.generation).finish_non_exhaustive()
    }
}
pub struct Transcript {
    pub generation: u64,
    pub policy: JoinPolicy,
    pub live_revisions_per_segment: usize,
    pub max_active_segments: usize,
    pub max_text_chars: usize,
    sink: Option<PersistenceSink>,
    state: Mutex<State>,
}
impl Transcript {
    pub fn new(config: TranscriptConfig) -> Result<Self> {
        Self::with_sink(config, None)
    }
    pub fn with_sink(config: TranscriptConfig, sink: Option<PersistenceSink>) -> Result<Self> {
        if config.live_revisions_per_segment == 0
            || config.max_active_segments == 0
            || config.max_text_chars == 0
            || config.policy.max_overlap_tokens == 0
        {
            return Err(invalid("invalid_limits", "transcript limits must be positive"));
        }
        Ok(Self {
            generation: config.generation,
            policy: config.policy,
            live_revisions_per_segment: config.live_revisions_per_segment,
            max_active_segments: config.max_active_segments,
            max_text_chars: config.max_text_chars,
            sink,
            state: Mutex::new(State { paged: -1, ..State::default() }),
        })
    }
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        self.state
            .lock()
            .map_err(|_| RecorderError::new(ErrorKind::Recorder, "transcript_lock", "transcript lock poisoned"))
    }
    pub fn current_segments(&self) -> Result<Vec<TranscriptSegment>> {
        Ok(self.lock()?.current.values().cloned().collect())
    }
    pub fn active_segment_ids(&self) -> Result<Vec<u64>> {
        Ok(self.lock()?.current.keys().copied().collect())
    }
    pub fn paged_through(&self) -> Result<i64> {
        Ok(self.lock()?.paged)
    }
    pub fn segment(&self, id: u64) -> Result<Option<TranscriptSegment>> {
        Ok(self.lock()?.current.get(&id).cloned())
    }
    pub fn next_revision(&self, id: u64) -> Result<u64> {
        let mut s = self.lock()?;
        if id as i128 <= s.paged as i128 {
            return Err(invalid("segment_paged_out", "cannot reserve a revision for a paged segment"));
        }
        if !s.history.contains_key(&id) && s.current.len() >= self.max_active_segments {
            return Err(invalid_with(
                "active_segments_full",
                "cannot reserve a new segment until a terminal page is persisted and paged out",
                "max_active_segments",
                Value::from(self.max_active_segments as u64),
            ));
        }
        let latest = s.history.get(&id).and_then(|h| h.last()).map(|x| x.revision).unwrap_or(0);
        let n = latest.max(*s.reserved.get(&id).unwrap_or(&0)).saturating_add(1);
        s.reserved.insert(id, n);
        Ok(n)
    }
    pub fn reserve_through(&self, id: u64, revision: u64) -> Result<u64> {
        let mut s = self.lock()?;
        if id as i128 <= s.paged as i128 {
            return Err(invalid("segment_paged_out", "cannot reserve a revision floor for a paged segment"));
        }
        if !s.history.contains_key(&id) && s.current.len() >= self.max_active_segments {
            return Err(invalid_with(
                "active_segments_full",
                "cannot reserve a new segment until a terminal page is persisted and paged out",
                "max_active_segments",
                Value::from(self.max_active_segments as u64),
            ));
        }
        let latest = s.history.get(&id).and_then(|h| h.last()).map(|x| x.revision).unwrap_or(0);
        let n = latest.max(*s.reserved.get(&id).unwrap_or(&0)).max(revision);
        s.reserved.insert(id, n);
        Ok(n)
    }
    pub fn begin_retranscription(&self, id: u64) -> Result<String> {
        let mut s = self.lock()?;
        if !s.current.contains_key(&id) {
            return Err(invalid("segment_not_active", "retranscription requires an active segment"));
        }
        let token = nx_base::ids::token_hex(16);
        s.tokens.insert(id, token.clone());
        Ok(token)
    }
    /// Replay only: restore the token of an accepted retranscription revision.
    pub(crate) fn arm_retranscription(&self, id: u64, token: &str) -> Result<()> {
        self.lock()?.tokens.insert(id, token.to_owned());
        Ok(())
    }
    pub fn end_retranscription(&self, token: &str) -> Result<bool> {
        let mut s = self.lock()?;
        if let Some(id) = s.tokens.iter().find(|(_, v)| v.as_str() == token).map(|(k, _)| *k) {
            s.tokens.remove(&id);
            return Ok(true);
        }
        Ok(false)
    }
    fn validate(&self, x: &TranscriptSegment) -> Result<()> {
        if x.revision == 0 {
            return Err(invalid("invalid_revision", "revision must be a positive integer"));
        }
        if x.end < x.start {
            return Err(invalid("invalid_range", "end must not precede start"));
        }
        if x.window_start.is_some_and(|w| w > x.start) {
            return Err(invalid("invalid_range", "window_start must not follow content start"));
        }
        if !STATUSES.contains(&x.status.as_str()) {
            return Err(invalid("invalid_status", "status must be one of provisional, final, error, skipped"));
        }
        if x.attempt == 0 || x.attempt > MAX_ATTEMPTS {
            return Err(invalid("invalid_attempt", "attempt must be between 1 and 3"));
        }
        if x.raw_text.chars().count() > self.max_text_chars || x.text.chars().count() > self.max_text_chars {
            return Err(invalid_with(
                "text_too_long",
                "transcript text exceeds max_text_chars",
                "max_text_chars",
                Value::from(self.max_text_chars as u64),
            ));
        }
        Ok(())
    }
    fn persist(&self, records: &[TranscriptSegment]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let count = Value::from(records.len() as u64);
        let sink = self.sink.as_ref().ok_or_else(|| {
            invalid_with(
                "persistence_required",
                "pruning requires a persist_revisions sink; nothing was removed",
                "records",
                count.clone(),
            )
        })?;
        sink(records).map_err(|_| {
            invalid_with("persistence_failed", "persist_revisions failed; nothing was pruned", "records", count)
        })
    }
    pub fn apply(&self, x: TranscriptSegment) -> Result<ApplyResult> {
        self.validate(&x)?;
        let mut s = self.lock()?;
        if x.generation != self.generation {
            return Ok(ApplyResult::new(false, "stale_generation"));
        }
        let is_new = !s.history.contains_key(&x.segment_id);
        if is_new && x.segment_id as i128 <= s.paged as i128 {
            return Ok(ApplyResult::new(false, "segment_paged_out"));
        }
        if is_new && s.current.len() >= self.max_active_segments {
            return Ok(ApplyResult::new(false, "active_segments_full"));
        }
        let history = s.history.get(&x.segment_id).map(Vec::as_slice).unwrap_or(&[]);
        if let Some(latest) = history.last() {
            if x.revision <= latest.revision {
                if x.revision == latest.revision && same_result(latest, &x) {
                    let mut r = ApplyResult::new(true, "duplicate");
                    r.segment = s.current.get(&x.segment_id).cloned();
                    return Ok(r);
                }
                return Ok(ApplyResult::new(false, "stale_revision"));
            }
            let active = s.tokens.get(&x.segment_id);
            if x.retranscription_token.as_ref().is_some_and(|t| Some(t) != active) {
                let mut r = ApplyResult::new(false, "retranscription_not_active");
                r.segment = s.current.get(&x.segment_id).cloned();
                return Ok(r);
            }
            if active.is_some() && x.retranscription_token.is_none() {
                let mut r = ApplyResult::new(false, "retranscription_in_progress");
                r.segment = s.current.get(&x.segment_id).cloned();
                return Ok(r);
            }
            if let Some(e) = transition_error(latest, &x, x.retranscription_token.is_some()) {
                let mut r = ApplyResult::new(false, e);
                r.segment = s.current.get(&x.segment_id).cloned();
                return Ok(r);
            }
        } else if x.retranscription_token.is_some() {
            return Ok(ApplyResult::new(false, "retranscription_not_active"));
        }
        let mut raw = x.clone();
        raw.text = raw.raw_text.clone();
        raw.uncertain_join = false;
        raw.join = "none".into();
        let evicted = if history.len() >= self.live_revisions_per_segment {
            let n = history.len() + 1 - self.live_revisions_per_segment;
            history[..n].to_vec()
        } else {
            Vec::new()
        };
        self.persist(&evicted)?;
        let h = s.history.entry(x.segment_id).or_default();
        h.push(raw);
        if !evicted.is_empty() {
            h.drain(..evicted.len());
        }
        let changed = recompute(&mut s, x.segment_id, &self.policy);
        if x.status == "final" && x.retranscription_token.is_some() {
            s.tokens.remove(&x.segment_id);
        }
        let mut r = ApplyResult::new(true, "applied");
        r.segment = s.current.get(&x.segment_id).cloned();
        r.changed = changed;
        r.evicted = evicted;
        Ok(r)
    }
    pub fn apply_tolerant(&self, x: TranscriptSegment) -> Result<ApplyResult> {
        let id = x.segment_id;
        let mut r = self.apply(x)?;
        if r.reason == "duplicate" || r.reason == "stale_revision" {
            r.accepted = true;
            r.reason = format!("skipped_{}", r.reason);
            r.segment = self.segment(id)?;
        }
        Ok(r)
    }
    pub fn apply_documents<I>(&self, documents: I) -> Result<Vec<ApplyResult>>
    where
        I: IntoIterator<Item = Value>,
    {
        documents.into_iter().map(|v| TranscriptSegment::from_document(&v).and_then(|x| self.apply(x))).collect()
    }
    pub fn from_documents<I>(
        documents: I,
        mut config: TranscriptConfig,
        checkpoint: Option<&TranscriptCheckpoint>,
    ) -> Result<Self>
    where
        I: IntoIterator<Item = Value>,
    {
        let mut iter = documents.into_iter();
        let first = iter.next().map(|v| TranscriptSegment::from_document(&v)).transpose()?;
        if config.generation == 0
            && let Some(x) = &first
        {
            config.generation = x.generation;
        }
        let transcript = Self::new(config)?;
        if let Some(c) = checkpoint {
            transcript.restore_checkpoint(c)?;
        }
        for item in first.into_iter().map(Ok).chain(iter.map(|v| TranscriptSegment::from_document(&v))) {
            let x = item?;
            if let Some(token) = &x.retranscription_token {
                transcript.lock()?.tokens.insert(x.segment_id, token.clone());
            }
            let out = transcript.apply(x.clone())?;
            if !out.accepted && out.reason != "duplicate" {
                return Err(invalid("replay_incomplete", "ordered transcript replay was rejected")
                    .with("reason", out.reason)
                    .with("segment_id", x.segment_id)
                    .with("revision", x.revision));
            }
        }
        Ok(transcript)
    }
    pub fn page_out_through(&self, id: u64) -> Result<TranscriptPage> {
        let mut s = self.lock()?;
        if s.current.is_empty() {
            return Err(invalid("invalid_paging", "there are no active segments to page"));
        }
        if id as i128 <= s.paged as i128 {
            return Err(invalid_with(
                "invalid_paging",
                "segment is already paged or precedes the paging floor",
                "paged_through",
                Value::from(s.paged),
            ));
        }
        let keys: Vec<u64> = s.current.keys().copied().collect();
        if id < keys[0] {
            return Err(invalid_with(
                "invalid_paging",
                "through is before the oldest active segment",
                "oldest",
                Value::from(keys[0]),
            ));
        }
        let mut run = Vec::new();
        for (expected, k) in (keys[0]..).zip(keys) {
            if k != expected {
                break;
            }
            run.push(k);
            if k >= id {
                break;
            }
        }
        if run.is_empty() {
            return Err(invalid("invalid_paging", "no contiguous segment can be paged"));
        }
        for k in &run {
            let x = &s.current[k];
            if !terminal(x) {
                return Err(invalid(
                    "segment_not_terminal",
                    "only terminal segments (final, skipped or error at the retry limit) can be paged",
                )
                .with("segment_id", Value::from(*k))
                .with("status", Value::String(x.status.clone()))
                .with("attempt", Value::from(x.attempt)));
            }
            if s.tokens.contains_key(k) {
                return Err(invalid_with(
                    "retranscription_in_progress",
                    "cannot page a segment with an active retranscription request",
                    "segment_id",
                    Value::from(*k),
                ));
            }
        }
        let segments: Vec<_> = run.iter().filter_map(|k| s.current.get(k).cloned()).collect();
        let revisions: Vec<_> = run.iter().flat_map(|k| s.history.get(k).cloned().unwrap_or_default()).collect();
        self.persist(&revisions)?;
        for k in &run {
            s.current.remove(k);
            s.history.remove(k);
            s.reserved.remove(k);
            s.tokens.remove(k);
        }
        let last =
            segments.last().cloned().ok_or_else(|| invalid("invalid_paging", "no contiguous segment can be paged"))?;
        s.paged = last.segment_id as i64;
        s.last = Some(last.clone());
        if let Some(next) = s.current.keys().next().copied() {
            recompute(&mut s, next, &self.policy);
        }
        Ok(TranscriptPage { through_segment_id: last.segment_id, segments, revisions })
    }
    pub fn checkpoint(&self) -> Result<TranscriptCheckpoint> {
        let s = self.lock()?;
        Ok(TranscriptCheckpoint {
            generation: self.generation,
            paged_through: s.paged,
            last_paged: s.last.clone(),
            revision_floors: s.reserved.iter().map(|(a, b)| (*a, *b)).collect(),
        })
    }
    pub fn restore_checkpoint(&self, c: &TranscriptCheckpoint) -> Result<()> {
        let mut s = self.lock()?;
        if c.generation != self.generation {
            return Err(invalid("checkpoint_generation", "checkpoint belongs to another generation"));
        }
        if !s.current.is_empty() || !s.history.is_empty() || s.paged != -1 {
            return Err(invalid("checkpoint_conflict", "checkpoint requires an empty transcript"));
        }
        let p = c.paged_through;
        if p < -1 {
            return Err(invalid("invalid_checkpoint", "paged_through must be at least -1"));
        }
        if (p == -1 && c.last_paged.is_some())
            || (p >= 0 && c.last_paged.as_ref().is_none_or(|x| x.segment_id != p as u64))
        {
            return Err(invalid("invalid_checkpoint", "last_paged must match paged_through"));
        }
        if let Some(x) = &c.last_paged {
            self.validate(x)?;
            if !terminal(x) {
                return Err(invalid("invalid_checkpoint", "last_paged must be terminal"));
            }
        }
        let mut floors = BTreeMap::new();
        for (id, rev) in &c.revision_floors {
            if *id <= p as u64 && p >= 0 {
                return Err(invalid_with(
                    "invalid_checkpoint",
                    "a revision floor cannot refer to a paged segment",
                    "segment_id",
                    Value::from(*id),
                ));
            }
            floors.entry(*id).and_modify(|v: &mut u64| *v = (*v).max(*rev)).or_insert(*rev);
        }
        s.paged = p;
        s.last = c.last_paged.clone();
        s.reserved = floors;
        Ok(())
    }
    pub fn history_documents(&self) -> Result<Vec<Value>> {
        let s = self.lock()?;
        Ok(s.history.values().flat_map(|h| h.iter().map(TranscriptSegment::as_document)).collect())
    }
    pub fn documents(&self) -> Result<Vec<Value>> {
        Ok(self.current_segments()?.iter().map(TranscriptSegment::as_document).collect())
    }
    pub fn text(&self, separator: &str) -> Result<String> {
        Ok(self
            .current_segments()?
            .iter()
            .filter(|x| x.status != "skipped")
            .map(|x| x.text.trim())
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join(separator))
    }
    pub fn pending_finalizations(&self) -> Result<Vec<TranscriptSegment>> {
        Ok(self.current_segments()?.into_iter().filter(|x| x.status == "provisional" || x.status == "error").collect())
    }
    pub fn retryable(x: &TranscriptSegment) -> bool {
        x.status == "error" && x.attempt < MAX_ATTEMPTS
    }
    pub fn terminal(x: &TranscriptSegment) -> bool {
        terminal(x)
    }
}
fn same_result(a: &TranscriptSegment, b: &TranscriptSegment) -> bool {
    a.segment_id == b.segment_id
        && a.revision == b.revision
        && a.start == b.start
        && a.end == b.end
        && a.status == b.status
        && a.raw_text == b.raw_text
        && a.attempt == b.attempt
        && a.generation == b.generation
        && a.window_start == b.window_start
        && a.retranscription_token == b.retranscription_token
}
fn transition_error(a: &TranscriptSegment, b: &TranscriptSegment, retrans: bool) -> Option<&'static str> {
    if retrans {
        return None;
    }
    if b.start != a.start || b.end < a.end {
        return Some("boundary_regression");
    }
    if a.status == "final" && !(b.status == "final" && b.end == a.end && b.raw_text == a.raw_text) {
        return Some("final_immutable");
    }
    None
}
fn terminal(x: &TranscriptSegment) -> bool {
    x.status == "final" || x.status == "skipped" || (x.status == "error" && x.attempt >= MAX_ATTEMPTS)
}
fn predecessor(s: &State, id: u64) -> Option<TranscriptSegment> {
    s.current
        .range(..id)
        .next_back()
        .map(|(_, x)| x.clone())
        .or_else(|| s.last.as_ref().filter(|x| x.segment_id < id).cloned())
}
fn recompute(s: &mut State, id: u64, policy: &JoinPolicy) -> Vec<u64> {
    let keys: Vec<u64> = s.history.range(id..).map(|(k, _)| *k).collect();
    let mut changed = Vec::new();
    for k in keys {
        let Some(raw) = s.history.get(&k).and_then(|h| h.last()).cloned() else { continue };
        let prev = predecessor(s, k);
        let txt = if raw.status == "skipped" { String::new() } else { raw.raw_text.clone() };
        let joined = if let Some(p) = prev.filter(|p| !p.text.is_empty() && !txt.is_empty()) {
            join_boundary(&p.text, &txt, raw.window_start.is_some_and(|w| w < p.end), Some(policy))
        } else {
            JoinResult { text: txt, overlap_tokens: 0, uncertain: false, reason: "none".into() }
        };
        let mut c = raw;
        c.text = joined.text;
        c.uncertain_join = joined.uncertain;
        c.join = joined.reason;
        let differs = s.current.get(&k) != Some(&c);
        s.current.insert(k, c);
        if differs { changed.push(k) } else { break }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    fn seg(id: u64, rev: u64, start: u64, end: u64, text: &str, status: &str) -> TranscriptSegment {
        let mut x = TranscriptSegment::new(id, rev, start, end, status, text);
        x.window_start = Some(start);
        x
    }
    #[test]
    fn revision_duplicate_stale_and_final_immutability() {
        let t = Transcript::new(TranscriptConfig::default()).expect("config");
        let mut a = seg(0, 1, 0, 100, "draft", "provisional");
        assert!(t.apply(a.clone()).expect("apply").applied());
        let b = seg(0, 2, 0, 100, "hello", "final");
        assert!(t.apply(b.clone()).expect("apply").applied());
        assert_eq!(t.apply(b.clone()).expect("duplicate").reason, "duplicate");
        a.revision = 1;
        assert_eq!(t.apply(a).expect("stale").reason, "stale_revision");
        let c = seg(0, 3, 0, 100, "changed", "final");
        assert_eq!(t.apply(c).expect("immutable").reason, "final_immutable");
    }
    #[test]
    fn overlap_is_conservative_and_out_of_order_recomputed() {
        let t = Transcript::new(TranscriptConfig::default()).expect("config");
        let mut later = seg(1, 1, 100, 200, "on the mat and then", "final");
        later.window_start = Some(75);
        t.apply(later).expect("later");
        let earlier = seg(0, 1, 0, 100, "the cat sat on the mat", "final");
        let out = t.apply(earlier).expect("earlier");
        assert_eq!(out.changed, vec![0, 1]);
        let got = t.segment(1).expect("read").expect("segment");
        assert_eq!(got.join, "ambiguous_overlap");
        assert!(got.uncertain_join);
        assert_eq!(got.text, "on the mat and then");
        assert_eq!(t.text(" ").expect("text"), "the cat sat on the mat on the mat and then");
    }
    #[test]
    fn exact_overlap_and_repeat_are_kept() {
        let r = join_boundary("hello hello", "hello hello world", true, None);
        assert_eq!(r.reason, "ambiguous_repetition");
        assert_eq!(r.text, "hello hello world");
        assert_eq!(join_boundary("go now", "now go", true, None).overlap_tokens, 1);
    }
    #[test]
    fn python_generated_revision_merge_fixture_matches() {
        let fixture: Value =
            serde_json::from_str(include_str!("../tests/fixtures/transcript.json")).expect("fixture JSON");
        let inputs = fixture["inputs"].as_array().expect("inputs");
        let expected = fixture["steps"].as_array().expect("steps");
        let transcript = Transcript::new(TranscriptConfig::default()).expect("config");
        for (input, expected) in inputs.iter().zip(expected) {
            let outcome = transcript.apply(TranscriptSegment::from_document(input).expect("segment")).expect("apply");
            assert_eq!(outcome.accepted, expected["accepted"]);
            assert_eq!(outcome.reason, expected["reason"]);
            assert_eq!(serde_json::to_value(&outcome.changed).expect("changed"), expected["changed"]);
            assert_eq!(outcome.segment.expect("accepted segment").as_document(), expected["segment"]);
            assert_eq!(
                serde_json::to_value(transcript.documents().expect("documents")).expect("docs"),
                expected["documents"]
            );
            assert_eq!(transcript.text(" ").expect("text"), expected["text"]);
        }
    }
}
