//! Durable event identity, cursors and the replay-to-live stream (`eventlog.py`).
//!
//! A cursor is `"<generation>:<event id>"`. [`Stream::open`] builds the session filter and registers the live
//! subscription, reading the durable head in the same step: everything at or below it is replayed from storage
//! in pages, everything after it is already queued, and live events with `id <= head` are skipped.

use std::collections::{HashMap, HashSet, VecDeque};

use base64::Engine;
use nx_types::CoreError;
use serde_json::{Value, json};

use crate::bus::{Bus, Subscription};
use crate::db::Db;
use crate::error::{Error, Result};
use crate::threads::Store;

pub const REPLAY_PAGE: usize = 500;
pub const CURSOR_MAX: usize = 128;

pub fn format_cursor(generation: &str, event_id: i64) -> String {
    format!("{generation}:{event_id}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorKind {
    Invalid,
    Generation,
    Ahead,
    HistoryUnavailable,
}

/// A cursor this log cannot serve, with everything a client needs to resync.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct CursorError {
    pub kind: CursorKind,
    pub message: String,
}

impl CursorError {
    pub fn status(&self) -> u16 {
        match self.kind {
            CursorKind::Invalid => 400,
            CursorKind::Generation | CursorKind::Ahead => 409,
            CursorKind::HistoryUnavailable => 410,
        }
    }

    pub fn code(&self) -> &'static str {
        match self.kind {
            CursorKind::Invalid => "invalid_cursor",
            CursorKind::Generation => "cursor_generation",
            CursorKind::Ahead => "cursor_ahead",
            CursorKind::HistoryUnavailable => "history_unavailable",
        }
    }

    pub fn payload(&self, db: &Db) -> Result<Value> {
        let (head, floor, generation) = (db.log_head()?, db.log_floor()?, db.log_generation());
        Ok(json!({"error": self.message, "code": self.code(), "resync": true, "generation": generation,
                  "head": head, "head_cursor": format_cursor(generation, head), "floor": floor,
                  "floor_cursor": format_cursor(generation, floor)}))
    }

    pub fn into_core(self, db: &Db) -> CoreError {
        match self.payload(db) {
            Ok(payload) => CoreError::Cursor { status: self.status(), message: self.message, payload },
            Err(error) => error.into(),
        }
    }
}

/// The event id a cursor resumes after.
pub fn parse_cursor(text: &str, generation: &str, head: i64, floor: i64) -> Result<i64, CursorError> {
    let length = text.chars().count();
    let shown = if length <= CURSOR_MAX {
        nx_base::compat::py_repr(text)
    } else {
        let quoted: String = nx_base::compat::py_repr(text).chars().take(CURSOR_MAX).collect();
        nx_base::compat::py_repr(&quoted)
    };
    let fail = |kind, message| Err(CursorError { kind, message });
    let parsed = text.split_once(':').filter(|(g, id)| {
        length <= CURSOR_MAX
            && !g.is_empty()
            && g.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !id.is_empty()
            && id.bytes().all(|b| b.is_ascii_digit())
            && (*id == "0" || !id.starts_with('0'))
    });
    let Some((cursor_generation, raw)) = parsed else {
        return fail(
            CursorKind::Invalid,
            format!(
                "cursor {shown} is malformed; expected '<log generation>:<event id>', e.g. {}",
                format_cursor(generation, head)
            ),
        );
    };
    if cursor_generation != generation {
        return fail(
            CursorKind::Generation,
            format!(
                "cursor {shown} belongs to log generation {cursor_generation}, but this database is {generation}; the log was replaced, so reload state and resume from the reported head"
            ),
        );
    }
    // Digits too long for an integer are ahead of any head.
    let id: i64 = raw.parse().unwrap_or(i64::MAX);
    if id > head {
        return fail(
            CursorKind::Ahead,
            format!(
                "cursor {shown} is ahead of this log (head {}); reload state and resume from the reported head",
                format_cursor(generation, head)
            ),
        );
    }
    if id < floor {
        return fail(
            CursorKind::HistoryUnavailable,
            format!(
                "cursor {shown} is older than the retained log (floor {}); reload state and resume from the reported head",
                format_cursor(generation, floor)
            ),
        );
    }
    Ok(id)
}

/// The sessions a filtered stream includes (the root, its descendants and global events), maintained from the
/// log itself.
pub struct SessionFilter {
    pub root_id: String,
    members: HashSet<String>,
    parents: HashMap<String, Option<String>>,
}

impl SessionFilter {
    pub fn new(db: &Db, root_id: &str) -> Result<Self> {
        let (mut members, mut parents) = (HashSet::new(), HashMap::new());
        for (session, parent) in db.tree_members(root_id)? {
            members.insert(session.clone());
            parents.insert(session, parent);
        }
        Ok(Self { root_id: root_id.to_owned(), members, parents })
    }

    /// Update membership from an event, including ones the filter then drops.
    pub fn observe(&mut self, event: &Value) {
        let data = &event["data"];
        let session = event["session_id"].as_str();
        if event["type"] == "session.created"
            && let Some(session) = session
        {
            let parent = data["parent_id"].as_str();
            if session == self.root_id || parent.is_some_and(|p| self.members.contains(p)) {
                self.members.insert(session.to_owned());
                self.parents.insert(session.to_owned(), parent.map(str::to_owned));
            }
        } else if event["type"] == "session.deleted"
            && let Some(gone) = data["id"].as_str()
            && self.members.contains(gone)
        {
            let removed: Vec<String> = self.members.iter().filter(|s| self.within(s, gone)).cloned().collect();
            for session in removed {
                self.members.remove(&session);
                self.parents.remove(&session);
            }
        }
    }

    fn within(&self, session: &str, ancestor: &str) -> bool {
        let mut seen = HashSet::new();
        let mut current = Some(session);
        while let Some(id) = current {
            if !seen.insert(id) {
                break;
            }
            if id == ancestor {
                return true;
            }
            current = self.parents.get(id).and_then(Option::as_deref);
        }
        false
    }

    pub fn matches(&self, event: &Value) -> bool {
        event["session_id"].as_str().is_none_or(|s| self.members.contains(s))
    }
}

type CloseListener = Box<dyn FnOnce() + Send>;

/// One atomic replay-then-live event stream. Closing or dropping it runs the close listeners once.
pub struct Stream {
    store: Store,
    subscription: Subscription,
    /// This subscriber's identity for ephemeral state; a reconnect is a new stream.
    pub stream_id: String,
    pub generation: String,
    pub head: i64,
    pub after: i64,
    filter: Option<SessionFilter>,
    pub replayed: usize,
    pub replay_pages: usize,
    last: i64,
    page: VecDeque<Value>,
    pin: Option<u64>,
    closed: bool,
    listeners: Vec<CloseListener>,
}

fn with_cursor(mut event: Value, generation: &str) -> Value {
    if let Some(id) = event["id"].as_i64() {
        event["cursor"] = format_cursor(generation, id).into();
    }
    event
}

impl Stream {
    /// No `after` means "start now". Callers validate a supplied cursor with [`parse_cursor`].
    pub fn open(store: &Store, bus: &Bus, after: Option<i64>, session_id: Option<&str>) -> Result<Stream> {
        let filter = session_id.map(|id| SessionFilter::new(&store.db(), id)).transpose()?;
        let subscription = bus.open()?;
        let (head, generation) = (subscription.head, subscription.generation.clone());
        let after = after.unwrap_or(head);
        let token = hex_bytes(&nx_base::ids::token_hex(18));
        Ok(Stream {
            pin: (after < head).then(|| store.pin_events(after + 1, head)),
            store: store.clone(),
            subscription,
            stream_id: format!("stream_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(token)),
            generation,
            head,
            after,
            filter,
            replayed: 0,
            replay_pages: 0,
            last: after,
            page: VecDeque::new(),
            closed: false,
            listeners: Vec::new(),
        })
    }

    pub fn close(&mut self) {
        if !std::mem::replace(&mut self.closed, true) {
            self.subscription.close();
            self.unpin();
            for listener in std::mem::take(&mut self.listeners) {
                listener();
            }
        }
    }

    fn unpin(&mut self) {
        if let Some(pin) = self.pin.take() {
            self.store.unpin_events(pin);
        }
    }

    /// Run `listener` once on close; immediately when the stream is already closed.
    pub fn add_close_listener(&mut self, listener: impl FnOnce() + Send + 'static) {
        if self.closed {
            listener();
        } else {
            self.listeners.push(Box::new(listener));
        }
    }

    fn keep(&mut self, event: &Value) -> bool {
        let session = event["session_id"].as_str();
        if self.store.is_hidden(session) && self.filter.as_ref().is_none_or(|f| Some(f.root_id.as_str()) != session) {
            // A hidden session's events stay in the log for the inspector, which asks for it by id.
            return false;
        }
        match &mut self.filter {
            None => true,
            Some(filter) => {
                filter.observe(event);
                filter.matches(event)
            }
        }
    }

    /// The next event, or `None` when the stream is over (which closes it).
    pub async fn next(&mut self) -> Result<Option<Value>> {
        while !self.closed {
            if let Some(row) = self.page.pop_front() {
                let event = with_cursor(row, &self.generation);
                if self.keep(&event) {
                    self.replayed += 1;
                    return Ok(Some(event));
                }
                continue;
            }
            if self.last < self.head {
                let (last, head) = (self.last, self.head);
                let rows = self.store.r(move |db| db.replay(last, head, REPLAY_PAGE)).await?;
                match rows.last().map(|row| row["id"].as_i64()) {
                    Some(id) => {
                        self.last = id.ok_or_else(|| Error::value("event without an id"))?;
                        self.replay_pages += 1;
                        self.page = rows.into();
                    }
                    None => self.last = self.head, // the remaining rows were deleted
                }
                continue;
            }
            // A long-lived live subscriber must not pin history forever.
            self.unpin();
            let Some(event) = self.subscription.get().await else { break };
            if event["type"] == "bus.overflow" {
                self.close();
                return Ok(Some(event));
            }
            if event["id"].as_i64().is_some_and(|id| id <= self.head) {
                continue; // already replayed: the overlap at the handoff
            }
            if self.keep(&event) {
                return Ok(Some(with_cursor(event, &self.generation)));
            }
        }
        self.close();
        Ok(None)
    }
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    hex.as_bytes()
        .chunks(2)
        .filter_map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.close();
    }
}
