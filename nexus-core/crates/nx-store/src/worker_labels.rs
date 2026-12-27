//! Display labels for external worker children (`worker_labels.py`), shared with the runtime and registry.

use serde_json::Value;

const CLAUDE: &str = "PTY · Claude Code";
const AGY: &str = "ACP · Antigravity";
const LEGACY_LABEL: &str = "CLI · Antigravity";
const OLD: [&str; 2] = ["ZMX · Claude Code", "ZMX · Antigravity"];
const LABEL_PROVIDERS: [(&str, &str); 5] = [
    ("ZMX · Claude Code", "claude-code"),
    ("PTY · Claude Code", "claude-code"),
    ("ZMX · Antigravity", "agy"),
    ("ACP · Antigravity", "agy"),
    ("CLI · Antigravity", "agy"),
];

fn provider(worker: &Value) -> Option<&str> {
    if let Some(id @ ("claude-code" | "agy")) = worker["provider"].as_str() {
        return Some(id);
    }
    let label = worker["label"].as_str().unwrap_or_default();
    LABEL_PROVIDERS.iter().find(|(prefix, _)| label.starts_with(prefix)).map(|(_, id)| *id)
}

/// The label a stored worker shows now. A legacy Antigravity history keeps the neutral CLI label.
pub fn display_label(worker: &Value) -> String {
    let raw = worker["label"].as_str().unwrap_or_default();
    match provider(worker) {
        Some("agy") => {
            let marker = &worker["transport"];
            let label = if marker == "acp-v1" {
                AGY
            } else if !marker.is_null() {
                LEGACY_LABEL
            } else if raw.starts_with("ACP · ") {
                AGY
            } else if raw.starts_with("CLI · ") || raw.starts_with("ZMX · ") {
                LEGACY_LABEL
            } else if (worker["status"].is_null() || worker["status"] == "not_started")
                && worker["session_id"].as_str().unwrap_or_default().is_empty()
            {
                // A brand-new child has no transport marker yet; other history without one is legacy.
                AGY
            } else {
                LEGACY_LABEL
            };
            label.into()
        }
        Some("claude-code") => CLAUDE.into(),
        _ => raw.into(),
    }
}

/// A display copy of a frozen worker row: current labels, stored facts untouched.
pub fn display_worker(mut worker: Value) -> Value {
    if !worker.is_object() {
        return worker;
    }
    let label = display_label(&worker);
    if !label.is_empty() {
        worker["label"] = label.clone().into();
    }
    let renamed = worker["disclosure"]
        .as_str()
        .and_then(|d| OLD.iter().find_map(|old| d.strip_prefix(old)))
        .map(|rest| format!("{label}{rest}"));
    if let Some(disclosure) = renamed {
        worker["disclosure"] = disclosure.into();
    }
    worker
}
