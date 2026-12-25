//! The status digest the Concierge (the voice front end) answers "What's up?" from, without asking the Manager.
//!
//! Same sources as the Manager's `overview` tool (the world rows, the column split and the pending approvals and
//! questions), as a few spoken sentences of at most `MAX_CHARS`. Order: what waits for the user, running, finished
//! in the last day. Core has no unread-notification source (`unread` is client-side), so none is spoken.

use nx_base::compat::{is_py_space, py_strip};

use crate::context::{WorldRow, columns};
use crate::redact::redact;

pub const MAX_CHARS: usize = 600;
pub const MAX_TITLE: usize = 40;
pub const FINISHED_WINDOW: f64 = 24.0 * 3600.0;
pub const LISTED: usize = 3;
/// At most one send per this many seconds.
pub const INTERVAL: f64 = 2.0;
/// Bus events after which the digest may have changed.
pub const WATCHED: [&str; 10] = [
    "session.status", "session.created", "session.updated", "session.deleted", "permission.asked",
    "permission.replied", "question.asked", "question.replied", "manager.speech", "manager.card",
];

fn chars_len(text: &str) -> usize {
    text.chars().count()
}

fn title(text: &str) -> String {
    let flat: String = redact(text)
        .split(is_py_space)
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .replace(['\'', '"'], "");
    let flat = if chars_len(&flat) > MAX_TITLE {
        let cut: String = flat.chars().take(MAX_TITLE - 1).collect();
        format!("{}…", py_strip(&cut))
    } else {
        flat
    };
    format!("'{}'", if flat.is_empty() { "untitled" } else { &flat })
}

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

/// `head` plus as many whole clauses as fit in `limit`; the rest become "and N more".
pub fn join(clauses: &[String], head: &str, limit: usize) -> String {
    for kept in (0..=clauses.len()).rev() {
        let rest = clauses.len() - kept;
        let mut tail = clauses[..kept].join("; ");
        if rest > 0 && kept > 0 {
            tail.push_str(&format!("; and {rest} more"));
        } else if rest > 0 {
            tail.push_str(&format!("{rest} more"));
        }
        let text = if kept > 0 { format!("{head}: {tail}.") } else { format!("{head}.") };
        if chars_len(&text) <= limit {
            return text;
        }
    }
    String::new()
}

pub fn build_digest(rows: &[WorldRow], now: f64, pending: impl Fn(&WorldRow) -> (bool, bool)) -> String {
    let rows: Vec<WorldRow> = rows.iter().filter(|r| !r.archived).cloned().collect();
    let by_column = columns(&rows);
    let pick = |name: &str| by_column.get(name).cloned().unwrap_or_default();
    let needs = pick("needs_you");
    let running = pick("running");
    let finished: Vec<WorldRow> =
        pick("finished").into_iter().filter(|r| now - r.updated <= FINISHED_WINDOW).collect();
    let mut sentences: Vec<String> = Vec::new();
    if !needs.is_empty() {
        let clauses: Vec<String> = needs
            .iter()
            .map(|r| {
                let (approvals, questions) = pending(r);
                let why = if approvals {
                    "is waiting for an approval"
                } else if questions {
                    "asked a question"
                } else {
                    match r.state.as_str() {
                        "blocked" => "is blocked",
                        "failed" => "failed",
                        _ => "needs you",
                    }
                };
                format!("{} {why}", title(&r.title))
            })
            .collect();
        let head = format!("{} need{} you", count(needs.len(), "session"), if needs.len() == 1 { "s" } else { "" });
        sentences.push(join(&clauses, &head, MAX_CHARS));
    }
    if !running.is_empty() {
        sentences.push(format!("{} running.", running.len()));
    }
    if !finished.is_empty() {
        let names: Vec<String> = finished.iter().take(LISTED).map(|r| title(&r.title)).collect();
        let more = finished.len() - names.len();
        sentences.push(format!(
            "{} finished: {}{}",
            finished.len(),
            names.join(", "),
            if more > 0 { format!(", and {more} more") } else { String::new() }
        ));
    }
    if sentences.is_empty() {
        return "Nothing is running and nothing needs you.".into();
    }
    let mut out = String::new();
    for sentence in sentences {
        if sentence.is_empty() {
            continue;
        }
        let extra = usize::from(!out.is_empty());
        if chars_len(&out) + chars_len(&sentence) + extra <= MAX_CHARS {
            out = format!("{out} {sentence}").trim().to_owned();
        }
    }
    out
}
