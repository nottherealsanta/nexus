//! Display labels for external worker children (`worker_labels.py`).

use serde_json::{Map, Value};

pub const CLAUDE_LABEL: &str = "PTY · Claude Code";
pub const AGY_LABEL: &str = "ACP · Antigravity";
pub const LEGACY_LABEL: &str = "CLI · Antigravity";
const OLD: [&str; 2] = ["ZMX · Claude Code", "ZMX · Antigravity"];
const LABEL_PROVIDERS: [(&str, &str); 5] = [
    ("ZMX · Claude Code", "claude-code"),
    ("PTY · Claude Code", "claude-code"),
    ("ZMX · Antigravity", "agy"),
    ("ACP · Antigravity", "agy"),
    ("CLI · Antigravity", "agy"),
];

pub fn label(provider: &str) -> Option<&'static str> {
    match provider {
        "claude-code" => Some(CLAUDE_LABEL),
        "agy" => Some(AGY_LABEL),
        _ => None,
    }
}

fn text<'a>(worker: &'a Map<String, Value>, key: &str) -> &'a str {
    worker.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The label a stored worker shows now. A legacy Antigravity history keeps the neutral CLI label.
pub fn display_label(worker: &Map<String, Value>) -> String {
    let raw = text(worker, "label");
    let provider = Some(text(worker, "provider"))
        .filter(|p| label(p).is_some())
        .or_else(|| LABEL_PROVIDERS.iter().find(|(prefix, _)| raw.starts_with(prefix)).map(|(_, id)| *id));
    match provider {
        Some("agy") => {
            match worker.get("transport").filter(|m| !m.is_null()) {
                Some(marker) if marker == "acp-v1" => return AGY_LABEL.into(),
                Some(_) => return LEGACY_LABEL.into(),
                None => {}
            }
            if raw.starts_with("ACP · ") {
                return AGY_LABEL.into();
            }
            if raw.starts_with("CLI · ") || raw.starts_with("ZMX · ") {
                return LEGACY_LABEL.into();
            }
            // A brand-new child has no transport marker yet; existing history without one is the legacy transport.
            let new =
                matches!(worker.get("status"), None | Some(Value::Null)) || text(worker, "status") == "not_started";
            if new && text(worker, "session_id").is_empty() { AGY_LABEL.into() } else { LEGACY_LABEL.into() }
        }
        Some(_) => CLAUDE_LABEL.into(),
        None => raw.into(),
    }
}

/// A display copy of a frozen worker row: current labels, stored facts untouched.
pub fn display_worker(worker: &Value) -> Value {
    let Value::Object(map) = worker else { return worker.clone() };
    let mut out = map.clone();
    let label = display_label(&out);
    if !label.is_empty() {
        out.insert("label".into(), label.clone().into());
    }
    let replaced = out
        .get("disclosure")
        .and_then(Value::as_str)
        .and_then(|d| OLD.iter().find_map(|old| d.strip_prefix(old)))
        .map(|rest| format!("{label}{rest}"));
    if let Some(disclosure) = replaced {
        out.insert("disclosure".into(), disclosure.into());
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn labels() {
        let show = |v: Value| display_worker(&v)["label"].as_str().unwrap().to_owned();
        assert_eq!(show(json!({"provider": "agy"})), AGY_LABEL);
        assert_eq!(show(json!({"provider": "agy", "status": "completed"})), LEGACY_LABEL);
        assert_eq!(show(json!({"label": "ZMX · Claude Code"})), CLAUDE_LABEL);
        assert_eq!(show(json!({"provider": "agy", "transport": "acp-v1", "status": "failed"})), AGY_LABEL);
        let old = display_worker(&json!({"label": "ZMX · Antigravity", "disclosure": "ZMX · Antigravity ran"}));
        assert_eq!(old["disclosure"], "CLI · Antigravity ran");
    }
}
