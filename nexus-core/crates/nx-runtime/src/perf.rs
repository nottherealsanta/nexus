//! Turn-start timing from `perf.py`: slow turn starts keep only the turn id, total and phase timings.
//!
//! Request routes, event-loop stalls, stack sampling and the `nexus perf` renderer are not in this module yet.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::PoisonError;

use serde_json::{Map, Value, json};

/// The phases of a turn start, in the order `perf.json` reports them.
pub const TURN_START_PHASES: [&str; 9] = [
    "scheduling",
    "agent_build",
    "hooks",
    "prompt_persist",
    "image_lookup",
    "refresh",
    "writer_wait",
    "begin_request",
    "other",
];

/// A turn start from turn start to the first `turn_request` at least this slow is kept and logged.
pub const TURN_START_SLOW_MS: f64 = 500.0;

fn round_digits(value: f64, digits: i32) -> f64 {
    let scale = 10f64.powi(digits);
    (value * scale).round_ties_even() / scale
}

/// Recent turn starts; request timing and event-loop health belong to the server.
pub struct Perf {
    started: f64,
    turn_start_slow_ms: f64,
    slow_turn_starts: Mutex<VecDeque<Value>>,
}

impl Default for Perf {
    fn default() -> Self {
        Self::new()
    }
}

impl Perf {
    pub fn new() -> Self {
        Self::with_turn_start_slow_ms(TURN_START_SLOW_MS)
    }

    pub fn with_turn_start_slow_ms(turn_start_slow_ms: f64) -> Self {
        Self {
            started: nx_base::time::now(),
            turn_start_slow_ms,
            slow_turn_starts: Mutex::new(VecDeque::new()),
        }
    }

    pub fn since(&self) -> f64 {
        round_digits(self.started, 3)
    }

    pub fn turn_start_slow_ms(&self) -> f64 {
        self.turn_start_slow_ms
    }

    /// Keep one slow turn start and log it; below the threshold nothing is recorded.
    pub fn record_turn_start(&self, turn_id: &str, total_ms: f64, phases: &HashMap<String, f64>) {
        if total_ms < self.turn_start_slow_ms {
            return;
        }
        let total_ms = round_digits(total_ms, 1);
        let mut rounded = Map::new();
        let mut measured = 0.0;
        for name in TURN_START_PHASES.iter().filter(|name| **name != "other") {
            let value = round_digits(phases.get(*name).copied().unwrap_or(0.0), 1);
            measured += value;
            rounded.insert((*name).to_owned(), value.into());
        }
        let other = round_digits(total_ms - measured, 1).max(0.0);
        rounded.insert("other".to_owned(), other.into());
        let entry = json!({
            "at": round_digits(nx_base::time::now(), 3),
            "turn_id": turn_id,
            "total_ms": total_ms,
            "phases": rounded,
        });
        let phase_text: Vec<String> = TURN_START_PHASES
            .iter()
            .map(|name| format!("{name} {:.1} ms", rounded.get(*name).and_then(Value::as_f64).unwrap_or(0.0)))
            .collect();
        tracing::warn!(target: "nexus.perf", "slow turn start {turn_id} {total_ms:.1} ms: {}", phase_text.join(", "));
        let mut entries = self.slow_turn_starts.lock().unwrap_or_else(PoisonError::into_inner);
        if entries.len() >= 200 {
            entries.pop_front();
        }
        entries.push_back(entry);
    }

    pub fn slow_turn_starts(&self) -> Vec<Value> {
        self.slow_turn_starts.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect()
    }

    pub fn clear_slow_turn_starts(&self) {
        self.slow_turn_starts.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }
}
