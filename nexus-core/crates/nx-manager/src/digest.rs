//! The status digest the Concierge (the voice front end) answers "What's up?" from, without asking the Manager.
//!
//! Same sources as the Manager's `overview` tool (the world rows, the column split and the pending approvals and
//! questions), as a few spoken sentences of at most `MAX_CHARS`. Order: what waits for the user, running, finished
//! in the last day. Core has no unread-notification source (`unread` is client-side), so none is spoken.

use nx_base::compat::{is_py_space, py_strip};
use futures::stream::BoxStream;
use futures::StreamExt;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio_util::sync::CancellationToken;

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
            "{} finished: {}{}.",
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

pub type WatcherSend =
    Arc<dyn Fn(String, Option<usize>) -> Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync>;
pub type WatcherBuild = Arc<dyn Fn() -> Option<String> + Send + Sync>;
pub type WatcherPending = Arc<dyn Fn() -> usize + Send + Sync>;

/// Calls `send(text, pending_count)` with the digest on start and after relevant changes: debounced, only when
/// it changed. `pending` makes it also send when only the presented-item count changed.
pub struct DigestWatcher {
    build: WatcherBuild,
    pending: Option<WatcherPending>,
    send: WatcherSend,
    stream: Mutex<Option<BoxStream<'static, serde_json::Value>>>,
    interval: f64,
    last: Mutex<Option<String>>,
    last_pending: Mutex<Option<usize>>,
    sent_at: Mutex<Option<Instant>>,
    stop: CancellationToken,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl DigestWatcher {
    /// `stream` must be subscribed before the first digest so no change is missed.
    pub fn new(
        build: WatcherBuild,
        pending: Option<WatcherPending>,
        send: WatcherSend,
        stream: BoxStream<'static, serde_json::Value>,
        initial: Option<String>,
        interval: f64,
    ) -> Self {
        let sent_at = initial.as_ref().map(|_| Instant::now());
        Self {
            build,
            pending,
            send,
            stream: Mutex::new(Some(stream)),
            interval,
            last: Mutex::new(initial),
            last_pending: Mutex::new(None),
            sent_at: Mutex::new(sent_at),
            stop: CancellationToken::new(),
            task: Mutex::new(None),
        }
    }

    pub fn start(self: &Arc<Self>) {
        let this = Arc::clone(self);
        let handle = tokio::spawn(async move { this.run().await });
        *crate::retrieval::lock(&self.task) = Some(handle);
    }

    pub async fn stop(&self) {
        self.stop.cancel();
        let task = crate::retrieval::lock(&self.task).take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    async fn push(&self) {
        let Some(text) = (self.build)() else { return };
        let count = self.pending.as_ref().map(|pending| pending());
        let changed = {
            let mut last = crate::retrieval::lock(&self.last);
            let mut last_pending = crate::retrieval::lock(&self.last_pending);
            let changed = last.as_deref() != Some(text.as_str()) || (self.pending.is_some() && *last_pending != count);
            if changed {
                *last = Some(text.clone());
                *last_pending = count;
            }
            changed
        };
        if !changed {
            return;
        }
        *crate::retrieval::lock(&self.sent_at) = Some(Instant::now());
        (self.send)(text, count).await;
    }

    async fn run(&self) {
        if crate::retrieval::lock(&self.last).is_none() {
            self.push().await;
        }
        // The stream is owned by the watcher once it starts.
        let Some(mut stream) = crate::retrieval::lock(&self.stream).take() else { return };
        loop {
            let event = tokio::select! {
                () = self.stop.cancelled() => return,
                event = stream.next() => event,
            };
            let Some(event) = event else { return };
            if !event.get("type").and_then(serde_json::Value::as_str).is_some_and(|kind| WATCHED.contains(&kind)) {
                continue;
            }
            let wait = crate::retrieval::lock(&self.sent_at).map_or(0.0, |sent| {
                self.interval - sent.elapsed().as_secs_f64()
            });
            if wait > 0.0 {
                tokio::select! {
                    () = self.stop.cancelled() => return,
                    () = tokio::time::sleep(std::time::Duration::from_secs_f64(wait)) => {}
                }
                // Events that arrived during the wait fold into one send.
                while matches!(
                    tokio::time::timeout(std::time::Duration::ZERO, stream.next()).await,
                    Ok(Some(_))
                ) {}
            }
            self.push().await;
        }
    }
}
