//! Collapsed text pastes: validate them and place them among a prompt's text parts.
//!
//! A client sends the display text with one unique marker per paste plus the full content behind each marker. The
//! model receives the content as an ordinary text part; `collapsed` only tells clients to show the marker
//! instead. Nothing is silently dropped: every paste must match a marker in the text.

use nx_types::Text;
use serde_json::Value;

use crate::py;

pub const MAX_PASTES: usize = 8;
pub const MAX_PASTE_CHARS: usize = 1_000_000;
pub const MAX_TOTAL_CHARS: usize = 4_000_000;

/// The prompt's text split into ordinary and collapsed parts, in marker order. The error is Python's message.
pub fn paste_parts(text: &str, pastes: &Value) -> Result<Vec<Text>, String> {
    if pastes.is_null() {
        return Ok(vec![Text::new(text)]);
    }
    let pastes =
        pastes.as_array().filter(|p| p.len() <= MAX_PASTES).ok_or("pastes must be a list of at most eight pastes")?;
    let mut entries: Vec<(&str, &str)> = Vec::new();
    let mut total = 0;
    for item in pastes {
        let item = item.as_object().ok_or("each paste must have a marker and text")?;
        let marker = item
            .get("marker")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty() && py::len(m) <= 128)
            .ok_or("paste marker must be 1-128 characters")?;
        let content = item
            .get("text")
            .and_then(Value::as_str)
            .filter(|c| !nx_base::compat::py_strip(c).is_empty())
            .ok_or("paste text must not be empty")?;
        let length = py::len(content);
        if length > MAX_PASTE_CHARS {
            return Err("paste text exceeds 1,000,000 characters".into());
        }
        if entries.iter().any(|e| e.0 == marker) {
            return Err("paste markers must be unique".into());
        }
        total += length;
        entries.push((marker, content));
    }
    if total > MAX_TOTAL_CHARS {
        return Err("pastes exceed 4,000,000 characters in total".into());
    }
    if entries.is_empty() {
        return Ok(vec![Text::new(text)]);
    }
    let mut parts = Vec::new();
    let mut pos = 0;
    while pos < text.len() && !entries.is_empty() {
        let found = entries
            .iter()
            .enumerate()
            .filter_map(|(index, e)| text[pos..].find(e.0).map(|at| (pos + at, index)))
            .min();
        let Some((at, index)) = found else { break };
        if at > pos {
            parts.push(Text::new(&text[pos..at]));
        }
        let (marker, content) = entries.remove(index);
        parts.push(Text { collapsed: true, ..Text::new(content) });
        pos = at + marker.len();
    }
    if pos < text.len() {
        parts.push(Text::new(&text[pos..]));
    }
    if !entries.is_empty() {
        return Err("paste marker not found in text".into());
    }
    if parts.is_empty() {
        parts.push(Text::new(text));
    }
    Ok(parts)
}
