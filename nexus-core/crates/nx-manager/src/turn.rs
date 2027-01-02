//! One Manager turn: what began it, what it may do, and how its words become speech.
//!
//! `TurnState` carries the authority of section 9. A turn that begins with the user's own words (`typed` or
//! `speech`) may act; one that does not (a notification `wake`, a `forwarded` message) may only inform and ask.
//! The tools check this in code, so it holds when the prompt fails.

use std::collections::{HashMap, VecDeque};

use nx_base::compat::{is_py_space, py_strip};

use crate::retrieval::Clock;

/// Sources that carry the user's own words. Everything else is informational only.
pub const USER_SOURCES: [&str; 2] = ["typed", "speech"];
/// `late`: a late `ask_agent` answer, with no words of the user.
pub const SOURCES: [&str; 6] = ["typed", "speech", "wake", "forwarded", "photo", "late"];
const MAX_CHUNK_CHARS: usize = 400;

/// For whom the answer of a turn is. Every General agent turn is `owner` today; WhatsApp chat sessions are
/// `others`, and an unknown or missing audience counts as `others`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Audience {
    Owner,
    #[default]
    Others,
}

impl Audience {
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("owner") => Self::Owner,
            _ => Self::Others,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Others => "others",
        }
    }
}

/// What an asked agent is told about the ask: the asking agent and the user's own words that started it.
#[derive(Clone, Debug, PartialEq)]
pub struct AskedBy {
    pub agent_id: String,
    pub agent_name: String,
    pub request: String,
    pub user_words: String,
    pub user_source: String,
    pub ask_id: String,
}

/// The Manager's current turn.
#[derive(Clone, Debug, Default)]
pub struct TurnState {
    pub turn_id: String,
    pub source: String,
    pub heard: String,
    /// For whom the answer is; copied unchanged to every asked turn. Default (missing) is `others`.
    pub audience: Audience,
    /// Agent ids in the request path, starting with the agent this turn belongs to.
    pub chain: Vec<String>,
    /// Authority copied from the asking turn; else the user's own words (`USER_SOURCES`).
    pub granted: bool,
    /// The user's own words of the turn that started the path (verbatim, copied through asks).
    pub user_words: String,
    pub user_source: String,
    /// Set when this turn was asked by another agent.
    pub asked_by: Option<AskedBy>,
    pub ask_reply: Option<std::sync::Arc<crate::peers::AskReply>>,
    /// Utterance counter within the call; an approval must have been shown at a lower index.
    pub index: i64,
    /// User utterance counter (typed or speech; wakes excluded) that never restarts while Core runs.
    pub utterance: u64,
    pub episode_id: Option<String>,
    pub runtime_turn_id: Option<String>,
    /// A tool has changed a session: the turn can no longer be cancelled safely.
    pub acted: bool,
    /// Barge-in: stop speaking, keep working.
    pub muted: bool,
    pub cancelled: bool,
    pub seq: i64,
    pub spoken: Vec<String>,
    pub decisions: u32,
    pub progress_count: u32,
    pub progress_at: f64,
    pub delegation_id: Option<String>,
    pub counts: HashMap<String, u32>,
    /// Tier 1 action Core runs itself.
    pub local: Option<crate::menu::Binding>,
    pub voice_transcript: Option<String>,
    pub voice_hint: Option<String>,
    pub via: Option<String>,
    /// The door of the user's own message that started this turn chain (`whatsapp`), copied through asks.
    pub user_via: Option<String>,
    pub quoted: Option<crate::service::QuotedMessage>,
    pub message: Option<crate::service::MessageKey>,
    pub images: crate::service::AttachedImages,
    pub images_quoted: bool,
    pub voice_note: bool,
    /// The ask that started this turn came from a tainted conversation.
    pub source_tainted: bool,
    /// The ask was let through without a yes only because the target had no privileged toolbox then.
    pub taint_bypass: bool,
}

impl TurnState {
    pub fn new(turn_id: impl Into<String>, source: impl Into<String>, heard: impl Into<String>, index: i64) -> Self {
        let source = source.into();
        let heard = heard.into();
        let granted = USER_SOURCES.contains(&source.as_str());
        Self {
            turn_id: turn_id.into(),
            user_words: heard.clone(),
            user_source: source.clone(),
            source,
            heard,
            index,
            granted,
            ..Self::default()
        }
    }

    /// Whether this turn began from the user's own words (or was asked by a turn that did).
    pub fn authority(&self) -> bool {
        self.granted
    }
}

fn per_turn(kind: &str) -> Option<u32> {
    match kind {
        "start_session" => Some(2),
        "send_to_session" => Some(5),
        "interrupt_session" | "archive" => Some(3),
        "answer_question" | "decide_approval" => Some(1),
        "ask_agent" => Some(5),
        _ => None,
    }
}

const TURN_TOTAL: u32 = 8;
const PER_MINUTE: usize = 12;

fn per_minute(kind: &str) -> Option<usize> {
    match kind {
        "start_session" => Some(6),
        "send_to_session" => Some(10),
        _ => None,
    }
}

/// Caps on acts, per turn and per minute, against a runaway loop or a bad transcript.
pub struct RateLimiter {
    clock: Clock,
    times: VecDeque<(f64, String)>,
}

impl RateLimiter {
    pub fn new(clock: Clock) -> Self {
        Self { clock, times: VecDeque::new() }
    }

    /// A reason this act is refused, or `None`. Does not count it.
    pub fn check(&mut self, turn: &TurnState, kind: &str) -> Option<String> {
        let words = kind.replace('_', " ");
        if let Some(limit) = per_turn(kind)
            && turn.counts.get(kind).copied().unwrap_or(0) >= limit
        {
            return Some(format!("too many {words} acts in one turn (limit {limit}); tell the user and wait"));
        }
        if turn.counts.values().sum::<u32>() >= TURN_TOTAL {
            return Some(format!("too many actions in one turn (limit {TURN_TOTAL}); tell the user and wait"));
        }
        let now = (self.clock)();
        while self.times.front().is_some_and(|(t, _)| now - t > 60.0) {
            self.times.pop_front();
        }
        if let Some(cap) = per_minute(kind)
            && self.times.iter().filter(|(_, k)| k == kind).count() >= cap
        {
            return Some(format!("too many {words} acts in the last minute (limit {cap}); tell the user and wait"));
        }
        (self.times.len() >= PER_MINUTE)
            .then(|| format!("too many actions in the last minute (limit {PER_MINUTE}); tell the user and wait"))
    }

    pub fn count(&mut self, turn: &mut TurnState, kind: &str) {
        *turn.counts.entry(kind.to_owned()).or_insert(0) += 1;
        self.times.push_back(((self.clock)(), kind.to_owned()));
    }
}

/// Feed streamed text; get whole sentences as soon as they end. `flush` returns the rest.
#[derive(Default)]
pub struct SentenceSplitter {
    buffer: String,
}

impl SentenceSplitter {
    pub fn feed(&mut self, text: &str) -> Vec<String> {
        self.buffer.push_str(text);
        let mut parts = split_sentences(&self.buffer);
        let rest = parts.pop().unwrap_or_default(); // the last piece may still be growing
        let out = parts.iter().flat_map(|p| chunks(p)).collect();
        self.buffer = rest;
        out
    }

    pub fn flush(&mut self) -> Vec<String> {
        chunks(&std::mem::take(&mut self.buffer))
    }

    pub fn reset(&mut self) {
        self.buffer.clear();
    }
}

/// `re.split(r"(?<=[.!?…])\s+|\n+", text)`.
fn split_sentences(text: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut previous = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let after_end = matches!(previous, Some('.' | '!' | '?' | '…')) && is_py_space(c);
        if after_end || c == '\n' {
            let mut last = c;
            while let Some(&next) = chars.peek() {
                if !(if after_end { is_py_space(next) } else { next == '\n' }) {
                    break;
                }
                last = next;
                chars.next();
            }
            parts.push(String::new());
            previous = Some(last);
            continue;
        }
        if let Some(part) = parts.last_mut() {
            part.push(c);
        }
        previous = Some(c);
    }
    parts
}

/// The voice stack's `text_chunks`: one sentence at a time, each at most `MAX_CHUNK_CHARS` long.
fn chunks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for sentence in split_sentences(py_strip(text)) {
        let mut sentence: Vec<char> = py_strip(&sentence).chars().collect();
        while sentence.len() > MAX_CHUNK_CHARS {
            let cut = sentence[..MAX_CHUNK_CHARS].iter().rposition(|&c| c == ' ').filter(|&c| c > 0);
            let cut = cut.unwrap_or(MAX_CHUNK_CHARS);
            out.push(sentence[..cut].iter().collect());
            sentence = sentence.split_off(cut).into_iter().skip_while(|&c| is_py_space(c)).collect();
        }
        if !sentence.is_empty() {
            out.push(sentence.into_iter().collect());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn only_the_users_words_give_authority_and_acts_are_capped() {
        assert!(TurnState::new("t", "speech", "", 0).authority());
        assert!(!TurnState::new("t", "wake", "", 0).authority());
        let mut limiter = RateLimiter::new(Arc::new(|| 100.0));
        let mut turn = TurnState::new("t", "typed", "", 0);
        assert_eq!(limiter.check(&turn, "decide_approval"), None);
        limiter.count(&mut turn, "decide_approval");
        assert_eq!(
            limiter.check(&turn, "decide_approval").as_deref(),
            Some("too many decide approval acts in one turn (limit 1); tell the user and wait")
        );
    }

    #[test]
    fn sentences_come_out_as_they_end() {
        let mut splitter = SentenceSplitter::default();
        assert_eq!(splitter.feed("One. Two"), ["One."]);
        assert_eq!(splitter.feed("!\n\nThree"), ["Two!"]);
        assert_eq!(splitter.flush(), ["Three"]);
    }
}
