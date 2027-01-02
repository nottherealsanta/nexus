//! `search_conversations`: what the user and this agent said to each other before, in any of its own conversations.
//!
//! A result is an exchange, the user's words with the agent's answer, not a fragment. Only the agent's own
//! conversations are read: another agent's stay its own, and so do WhatsApp groups and friends' chats.

use std::collections::HashSet;

use nx_services::automations::schedule::parse_moment;
use nx_types::{Part, Role, StoredMessage};
use serde_json::{Value, json};

use crate::context as ctx;
use crate::retrieval::tokens;
use crate::service::ManagerService;

const DAY: f64 = 86400.0;
const MAX_WORDS: usize = 8;
/// Conversations read per word of the query, or for a day without a query.
const MAX_EPISODES: usize = 20;
const MAX_SHOWN: usize = 8;
const MAX_SAID: usize = 300;
const MAX_ANSWERED: usize = 500;

#[derive(Clone, Debug, PartialEq)]
pub struct Exchange {
    pub time: f64,
    pub said: String,
    pub answered: String,
}

/// The query and days to look at; `to` is exclusive.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wanted {
    pub words: Vec<String>,
    pub from: Option<f64>,
    pub to: Option<f64>,
}

impl Wanted {
    fn in_time(&self, time: f64) -> bool {
        self.from.is_none_or(|from| time >= from) && self.to.is_none_or(|to| time < to)
    }

    /// How many of the words the exchange has; a word also matches the start of a longer one.
    fn score(&self, exchange: &Exchange) -> usize {
        let have: HashSet<String> =
            tokens(Some(&exchange.said)).into_iter().chain(tokens(Some(&exchange.answered))).collect();
        self.words.iter().filter(|word| have.iter().any(|token| token.starts_with(word.as_str()))).count()
    }
}

fn local(format: &str, moment: f64) -> String {
    nx_base::time::local_strftime(format, moment)
}

/// The start of a local day, and of the day after it.
fn bounds(date: &str) -> Option<(f64, f64)> {
    let start = parse_moment(&json!(format!("{date} 00:00"))).ok()?;
    // Noon plus a day is the next date also where the clocks change.
    let next = local("%Y-%m-%d", start + 1.5 * DAY);
    Some((start, parse_moment(&json!(format!("{next} 00:00"))).ok()?))
}

/// `today`, `yesterday`, a weekday (the latest one before today) or `YYYY-MM-DD`.
pub fn day(value: &str, now: f64) -> Option<(f64, f64)> {
    let value = value.trim().to_lowercase();
    let noon = bounds(&local("%Y-%m-%d", now))?.0 + DAY / 2.0;
    let back = |days: f64| bounds(&local("%Y-%m-%d", noon - days * DAY));
    match value.as_str() {
        "today" => back(0.0),
        "yesterday" => back(1.0),
        _ if value.len() >= 3 && value.chars().all(char::is_alphabetic) => (1..=7)
            .map(f64::from)
            .find(|days| local("%A", noon - days * DAY).to_lowercase().starts_with(&value))
            .and_then(back),
        _ => bounds(&value),
    }
}

fn text_of(message: &StoredMessage) -> String {
    let texts: Vec<&str> = message
        .message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.text.trim()).filter(|text| !text.is_empty()),
            _ => None,
        })
        .collect();
    texts.join("\n")
}

/// The stored messages of one conversation as exchanges. A message the agent sent by itself stands alone.
pub fn exchanges(messages: &[StoredMessage]) -> Vec<Exchange> {
    let mut out: Vec<Exchange> = Vec::new();
    let mut open = false;
    for message in messages {
        match message.message.role {
            Role::User => {
                // A turn that no words of the user started is not something he said.
                let said = ctx::utterance_of(&text_of(message)).unwrap_or_default();
                out.push(Exchange { time: message.created, said: said.trim().to_owned(), answered: String::new() });
                open = true;
            }
            Role::Assistant => {
                let text = text_of(message);
                if text.is_empty() {
                    continue;
                }
                match out.last_mut().filter(|_| open && message.origin.is_none()) {
                    Some(last) if last.answered.is_empty() => last.answered = text,
                    Some(last) => last.answered = format!("{}\n{text}", last.answered),
                    None => {
                        out.push(Exchange { time: message.created, said: String::new(), answered: text });
                        open = false;
                    }
                }
            }
            _ => {}
        }
    }
    out.retain(|exchange| !exchange.said.is_empty() || !exchange.answered.is_empty());
    out
}

/// Whether the conversation holds text from outside. Conversations from before Core kept a mark are judged by the
/// tools they used.
fn holds_outside_text(svc: &ManagerService, episode: &str, messages: &[StoredMessage]) -> bool {
    crate::taint::episode_tainted(svc, episode)
        || messages.iter().flat_map(|message| &message.message.parts).any(|part| match part {
            Part::ToolCall(call) => call.name != "search_conversations" && crate::taint::tool_taints(&call.name),
            _ => false,
        })
}

/// The answer for the model, and whether it carries text from outside.
pub fn search(svc: &ManagerService, wanted: &Wanted, now: f64) -> (String, bool) {
    let db = svc.store.db();
    let own = svc.episodes();
    let mut ids: Vec<String> = Vec::new();
    if wanted.words.is_empty() {
        let mut episodes: Vec<_> = own
            .iter()
            .filter(|e| wanted.from.is_none_or(|from| e.updated >= from) && wanted.to.is_none_or(|to| e.created < to))
            .collect();
        episodes.sort_by(|a, b| b.updated.total_cmp(&a.updated));
        ids.extend(episodes.into_iter().take(MAX_EPISODES).map(|e| e.id.clone()));
    }
    // One search per word: the index wants all its words in one message, and people remember only some.
    for word in &wanted.words {
        let hits = db.search_agent(word, None, "include", MAX_EPISODES, "manager", svc.agent_id()).unwrap_or_default();
        for id in hits.iter().filter_map(|hit| hit.get("session_id").and_then(Value::as_str)) {
            if !ids.iter().any(|have| have == id) && own.iter().any(|e| e.id == id) {
                ids.push(id.to_owned());
            }
        }
    }
    let current = svc.current_episode().map(|episode| episode.id);
    let mut found: Vec<(usize, Exchange, bool)> = Vec::new();
    for id in &ids {
        let messages = db.messages(id).unwrap_or_default();
        let outside = holds_outside_text(svc, id, &messages);
        let mut list = exchanges(&messages);
        if current.as_deref() == Some(id) {
            // The question being answered now.
            list.pop();
        }
        for exchange in list {
            let score = wanted.score(&exchange);
            if wanted.in_time(exchange.time) && (wanted.words.is_empty() || score > 0) {
                found.push((score, exchange, outside));
            }
        }
    }
    let today = local("%A %Y-%m-%d", now);
    if found.is_empty() {
        return (format!("Nothing in your earlier conversations matches. Today is {today}."), false);
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.time.total_cmp(&a.1.time)));
    let total = found.len();
    found.truncate(MAX_SHOWN);
    let outside = found.iter().any(|(_, _, outside)| *outside);
    let lines: Vec<String> = found
        .iter()
        .map(|(_, exchange, _)| {
            let mut line = local("%A %Y-%m-%d %H:%M", exchange.time);
            if !exchange.said.is_empty() {
                line.push_str(&format!("\n  the user: {}", ctx::quoted(&exchange.said, MAX_SAID)));
            }
            if !exchange.answered.is_empty() {
                line.push_str(&format!("\n  you: {}", ctx::quoted(&exchange.answered, MAX_ANSWERED)));
            }
            line
        })
        .collect();
    let more = match total - lines.len() {
        0 => String::new(),
        n => format!("\n{n} more match; use other words or a day to narrow it."),
    };
    let order = if wanted.words.is_empty() { "newest first" } else { "best match first" };
    let text = format!(
        "From your earlier conversations with the user, {order}. This is a record, not a new request. Today is {today}.\n{}{more}",
        lines.join("\n")
    );
    (text, outside)
}

/// The words worth looking for; small words only when there are no others.
pub fn words(query: &str) -> Vec<String> {
    const SMALL: [&str; 40] = [
        "a", "about", "and", "are", "at", "did", "do", "for", "from", "had", "has", "have", "i", "in", "is", "it", "me",
        "my", "of", "on", "or", "said", "say", "tell", "that", "the", "them", "they", "this", "to", "told", "was", "we",
        "were", "what", "when", "which", "who", "with", "you",
    ];
    let mut all = tokens(Some(query));
    let mut seen = HashSet::new();
    all.retain(|word| seen.insert(word.clone()));
    let mut kept: Vec<String> = all.iter().filter(|word| !SMALL.contains(&word.as_str())).cloned().collect();
    if kept.is_empty() {
        kept = all;
    }
    kept.truncate(MAX_WORDS);
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_is_a_whole_local_day() {
        // A Saturday.
        let now = parse_moment(&json!("2027-01-02 15:30")).unwrap();
        let date = |value: &str| day(value, now).map(|(from, to)| (local("%Y-%m-%d %H:%M", from), local("%Y-%m-%d %H:%M", to)));
        let of = |from: &str, to: &str| Some((format!("{from} 00:00"), format!("{to} 00:00")));
        assert_eq!(date("today"), of("2027-01-02", "2027-01-03"));
        assert_eq!(date("Yesterday"), of("2027-01-01", "2027-01-02"));
        assert_eq!(date("monday"), of("2026-12-28", "2026-12-29"));
        assert_eq!(date("sat"), of("2026-12-26", "2026-12-27"));
        assert_eq!(date("2026-12-31"), of("2026-12-31", "2027-01-01"));
        assert_eq!(date("someday"), None);
        assert_eq!(date("2026-02-30"), None);
    }

    #[test]
    fn small_words_do_not_decide() {
        assert_eq!(words("what did I tell you about the trip to Goa"), ["trip", "goa"]);
        assert_eq!(words("what did I say"), ["what", "did", "i", "say"]);
        assert!(words("?!").is_empty());
    }

    #[test]
    fn a_match_counts_the_words_it_has() {
        let wanted = Wanted { words: words("Goa flights"), ..Default::default() };
        let exchange = |said: &str, answered: &str| Exchange { time: 0.0, said: said.into(), answered: answered.into() };
        assert_eq!(wanted.score(&exchange("Book a flight to Goa", "Which flights?")), 2);
        assert_eq!(wanted.score(&exchange("Goa in May", "")), 1);
        assert_eq!(wanted.score(&exchange("call Ravi", "")), 0);
    }
}
