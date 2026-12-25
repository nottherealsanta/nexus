//! Checkpointed diagnostic output of an unfinished request; never model context (`live.py`).

use serde_json::{Map, Value, json};

/// Live-only event types.
pub const EPHEMERAL: [&str; 5] =
    ["text_delta", "reasoning_delta", "tool_call_started", "tool_args_delta", "request_speed"];
/// The live-only part events and `part_done`.
pub const PART_EVENTS: [&str; 5] =
    ["text_delta", "reasoning_delta", "tool_call_started", "tool_args_delta", "part_done"];
pub const LIVE_SPEED_INTERVAL: f64 = 1.0;
pub const MIN_SPEED_WINDOW: f64 = 0.05;
pub const FALLBACK_TPS: f64 = 3000.0;
pub const HIDDEN_REASONING_RATIO: f64 = 0.5;

#[derive(Clone, Debug, PartialEq)]
pub struct RequestSpeed {
    pub request_id: String,
    pub tokens_per_sec: Option<f64>,
    pub estimated: bool,
}

/// One attempt's output-speed window: first generated delta to Done, with fallbacks. Times are seconds on the
/// caller's monotonic clock.
pub struct SpeedMeter {
    clock: Box<dyn Fn() -> f64 + Send>,
    pub first_output_at: Option<f64>,
    last_emit_at: Option<f64>,
    chars: usize,
    reasoning_chars: usize,
    request_started_at: Option<f64>,
    attempt_started_at: Option<f64>,
    wire_started_at: Option<f64>,
}

impl SpeedMeter {
    pub fn new(clock: impl Fn() -> f64 + Send + 'static) -> Self {
        Self {
            clock: Box::new(clock),
            first_output_at: None,
            last_emit_at: None,
            chars: 0,
            reasoning_chars: 0,
            request_started_at: None,
            attempt_started_at: None,
            wire_started_at: None,
        }
    }

    pub fn reset(&mut self) {
        (self.first_output_at, self.last_emit_at, self.chars, self.reasoning_chars) = (None, None, 0, 0);
        (self.request_started_at, self.attempt_started_at, self.wire_started_at) = (None, None, None);
    }

    pub fn start_request(&mut self) {
        let now = (self.clock)();
        self.reset();
        self.request_started_at = Some(now);
        self.attempt_started_at = Some(now);
    }

    pub fn start_attempt(&mut self) {
        let now = (self.clock)();
        (self.first_output_at, self.last_emit_at, self.chars, self.reasoning_chars) = (None, None, 0, 0);
        self.wire_started_at = None;
        self.attempt_started_at = Some(now);
    }

    pub fn note_wire_start(&mut self) {
        self.wire_started_at = Some((self.clock)());
    }

    /// Record a generated delta; returns `now` when a live estimate is due.
    pub fn delta(&mut self, chars: usize, reasoning: bool) -> Option<f64> {
        let now = (self.clock)();
        if self.first_output_at.is_none() {
            (self.first_output_at, self.last_emit_at) = (Some(now), Some(now));
        }
        self.chars += chars;
        if reasoning {
            self.reasoning_chars += chars;
        }
        if self.last_emit_at.is_some_and(|last| now - last >= LIVE_SPEED_INTERVAL) {
            self.last_emit_at = Some(now);
            return Some(now);
        }
        None
    }

    pub fn estimate(&self, now: f64) -> Option<f64> {
        let elapsed = now - self.first_output_at?;
        (elapsed > 0.0).then(|| self.chars as f64 / 4.0 / elapsed)
    }

    pub fn exact(&self, output_tokens: Option<i64>, now: f64, reasoning_tokens: i64) -> Option<f64> {
        let tokens = output_tokens? as f64;
        let first = self.first_output_at.map(|at| now - at);
        let hidden = reasoning_tokens > 0
            && (self.reasoning_chars as f64 / 4.0) < HIDDEN_REASONING_RATIO * reasoning_tokens as f64;
        let too_fast = first.is_some_and(|e| e <= 0.0 || tokens / e > FALLBACK_TPS);
        let elapsed = match first.filter(|_| !hidden && !too_fast) {
            Some(elapsed) => elapsed,
            None => now - self.wire_started_at.or(self.attempt_started_at).or(self.request_started_at)?,
        };
        (elapsed >= MIN_SPEED_WINDOW).then(|| tokens / elapsed)
    }
}

pub struct LivePartial {
    pub request_id: String,
    pub seq: i64,
    pub parts: Vec<Value>,
    pub reasoning_seconds: Option<f64>,
    pub counts: Map<String, Value>,
}

fn append(part: &mut Value, field: &str, more: &str) {
    if let Some(Value::String(text)) = part.get_mut(field) {
        text.push_str(more);
    }
}

impl LivePartial {
    pub fn new(request_id: impl Into<String>) -> Self {
        Self { request_id: request_id.into(), seq: 0, parts: Vec::new(), reasoning_seconds: None, counts: Map::new() }
    }

    /// Fold one normalized event and attach its request and part identity.
    pub fn apply(&mut self, data: &Value) -> Value {
        let kind = data["type"].as_str().unwrap_or_default();
        self.seq += 1;
        let text = data["text"].as_str().unwrap_or_default();
        let delta = data["delta"].as_str().unwrap_or_default();
        let count = self.counts.entry(kind).or_insert_with(|| json!({"count": 0, "chars": 0, "arg_chars": 0}));
        for (key, more) in [("count", 1), ("chars", text.chars().count()), ("arg_chars", delta.chars().count())] {
            count[key] = (count[key].as_u64().unwrap_or(0) + more as u64).into();
        }
        let index = if kind == "part_done" {
            let part = &data["part"];
            let found = self.parts.iter().position(|p| {
                p["done"] != true && p["type"] == part["type"] && (part["type"] != "tool_call" || p["id"] == part["id"])
            });
            let mut last = part.clone();
            last["done"] = true.into();
            match found {
                Some(i) => {
                    self.parts[i] = last;
                    i
                }
                None => {
                    self.parts.push(last);
                    self.parts.len() - 1
                }
            }
        } else if matches!(kind, "text_delta" | "reasoning_delta") {
            let (type_, field) = if kind == "text_delta" { ("text", "text") } else { ("reasoning", "summary") };
            if self.parts.last().is_none_or(|p| p["type"] != type_ || p["done"] == true) {
                self.parts.push(json!({"type": type_, field: "", "done": false}));
            }
            let i = self.parts.len() - 1;
            append(&mut self.parts[i], field, text);
            i
        } else {
            let ident = &data["id"];
            let found = self.parts.iter().position(|p| p["type"] == "tool_call" && &p["id"] == ident);
            let i = found.unwrap_or_else(|| {
                let name = data["name"].as_str().unwrap_or_default();
                self.parts
                    .push(json!({"type": "tool_call", "id": ident, "name": name, "arguments": "", "done": false}));
                self.parts.len() - 1
            });
            if kind == "tool_args_delta" {
                append(&mut self.parts[i], "arguments", delta);
            }
            i
        };
        let mut out = data.clone();
        out["request_id"] = self.request_id.clone().into();
        out["seq"] = self.seq.into();
        out["part_index"] = index.into();
        out
    }

    pub fn json(&self) -> Value {
        json!({"request_id": self.request_id, "seq": self.seq, "parts": self.parts,
               "reasoning_seconds": self.reasoning_seconds, "counts": self.counts, "diagnostic_only": true})
    }
}

pub fn partial_summary(partial: &Value) -> Value {
    let mut parts = Map::new();
    let mut calls = Vec::new();
    for part in partial["parts"].as_array().into_iter().flatten() {
        let kind = part["type"].as_str().unwrap_or_default();
        if part["done"] == true {
            let count = parts.entry(kind).or_insert_with(|| 0.into());
            *count = (count.as_i64().unwrap_or(0) + 1).into();
        }
        if kind == "tool_call" && calls.len() < 50 {
            calls.push(json!({"id": part["id"], "name": part["name"]}));
        }
    }
    let counts = partial.get("counts").cloned().unwrap_or_else(|| json!({}));
    json!({"counts": counts, "parts": parts, "tool_calls": calls})
}

/// The summary of a `turn_request`'s partial output.
pub fn request_summary(request: &Value) -> Value {
    match request.get("partial").filter(|p| !p.is_null()) {
        Some(partial) => partial_summary(partial),
        None => json!({"counts": {}, "parts": {}, "tool_calls": []}),
    }
}
