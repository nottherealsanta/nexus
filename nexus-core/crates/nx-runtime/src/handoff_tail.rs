//! The recent tail a handoff carries verbatim alongside the summary (`handoff_tail.py`).
//!
//! The tail is selected from the end of the old session's live context in units: a user message, or an assistant
//! message together with all its tool results. Units are added from the end while they fit the token budget and
//! at most `max_turns` turns are touched; a partial oldest turn is allowed (the summary precedes it). A call is
//! never separated from its result and a dangling call is never carried. Reasoning parts are dropped from copied
//! assistant messages.

use std::collections::HashSet;

use serde_json::Value;

use nx_types::{Message, Part, Role};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tail {
    pub messages: Vec<Message>,
    /// Turns touched; an incomplete oldest turn counts.
    pub turns: usize,
    pub tokens: usize,
    /// `disabled` or `oversized`.
    pub omitted: Option<&'static str>,
    /// The oldest carried turn is missing its user message.
    pub partial: bool,
    /// Assistant units carried.
    pub steps: usize,
}

fn clean(message: &Message) -> Option<Message> {
    if message.role != Role::Assistant {
        return Some(message.clone());
    }
    let parts: Vec<Part> =
        message.parts.iter().filter(|part| !matches!(part, Part::Reasoning(_))).cloned().collect();
    if parts.len() == message.parts.len() {
        return Some(message.clone());
    }
    (!parts.is_empty()).then_some(Message { role: message.role, parts })
}

fn units(messages: &[Message]) -> Vec<(usize, Vec<Message>)> {
    let mut units = Vec::new();
    let (mut turn, mut index) = (0, 0);
    while index < messages.len() {
        let message = &messages[index];
        match message.role {
            Role::User => {
                turn += 1;
                units.push((turn, vec![message.clone()]));
                index += 1;
            }
            Role::Assistant => {
                let calls: HashSet<&str> = message
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::ToolCall(call) => Some(call.id.as_str()),
                        _ => None,
                    })
                    .collect();
                let mut results = HashSet::new();
                let mut cursor = index + 1;
                while cursor < messages.len() && messages[cursor].role == Role::Tool {
                    for part in &messages[cursor].parts {
                        if let Part::ToolResult(result) = part {
                            results.insert(result.call_id.as_str());
                        }
                    }
                    cursor += 1;
                }
                // A dangling call and its partial results are dropped.
                if calls == results && (!calls.is_empty() || cursor == index + 1) {
                    let cleaned: Vec<Message> = messages[index..cursor].iter().filter_map(clean).collect();
                    if !cleaned.is_empty() {
                        units.push((turn, cleaned));
                    }
                }
                index = cursor;
            }
            Role::Tool => index += 1, // a stray tool result is not a unit
        }
    }
    units
}

/// Up to `max_turns` turns and `max_tokens` tokens of whole units from the end of `messages`.
pub fn select_tail(messages: &[Message], max_turns: i64, max_tokens: i64) -> Tail {
    if max_turns <= 0 || max_tokens <= 0 {
        return Tail { omitted: Some("disabled"), ..Tail::default() };
    }
    let mut chosen: Vec<(usize, Vec<Message>)> = Vec::new();
    let mut seen = HashSet::new();
    let mut tokens = 0;
    for (turn, unit) in units(messages).into_iter().rev() {
        if !seen.contains(&turn) && seen.len() as i64 >= max_turns {
            break;
        }
        let encoded = Value::Array(unit.iter().map(Message::to_json).collect());
        let unit_tokens = nx_llm::counting::estimate_tokens(&encoded, false);
        if (tokens + unit_tokens) as i64 > max_tokens {
            if chosen.is_empty() {
                // the very last unit alone exceeds the budget
                return Tail { tokens: unit_tokens, omitted: Some("oversized"), ..Tail::default() };
            }
            break;
        }
        seen.insert(turn);
        tokens += unit_tokens;
        chosen.push((turn, unit));
    }
    chosen.reverse();
    let partial = chosen.first().is_some_and(|(_, unit)| unit[0].role == Role::Assistant);
    let steps = chosen.iter().filter(|(_, unit)| unit[0].role == Role::Assistant).count();
    let messages = chosen.into_iter().flat_map(|(_, unit)| unit).collect();
    Tail { messages, turns: seen.len(), tokens, omitted: None, partial, steps }
}
