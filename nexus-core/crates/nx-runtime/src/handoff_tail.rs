//! Select a recent, provider-valid conversation tail for a handoff.
//!
//! Selection happens in whole units: a user message, or an assistant message with all
//! of its tool results. Reasoning is never copied into a handoff.

use nx_types::{Message, Part, Role};

#[derive(Clone, Debug)]
pub struct Tail {
    pub messages: Vec<Message>,
    /// Number of conversation turns touched; an incomplete oldest turn counts.
    pub turns: usize,
    pub tokens: usize,
    /// `disabled` or `oversized`; absent when a tail was selected.
    pub omitted: Option<&'static str>,
    /// Whether the oldest carried turn has no user message.
    pub partial: bool,
    /// Number of assistant units carried.
    pub steps: usize,
}

#[derive(Clone)]
struct Unit {
    turn: usize,
    messages: Vec<Message>,
    assistant: bool,
}

/// Up to `max_turns` turns and `max_tokens` tokens of whole units from the end.
pub fn select_tail(messages: &[Message], max_turns: usize, max_tokens: usize) -> Tail {
    if max_turns == 0 || max_tokens == 0 {
        return Tail { messages: Vec::new(), turns: 0, tokens: 0, omitted: Some("disabled"), partial: false, steps: 0 };
    }
    let units = units(messages);
    let mut chosen: Vec<(Unit, usize)> = Vec::new();
    let mut seen_turns = std::collections::BTreeSet::new();
    let mut tokens = 0usize;
    for unit in units.iter().rev() {
        if !seen_turns.contains(&unit.turn) && seen_turns.len() >= max_turns { break; }
        let unit_tokens = unit.messages.iter().map(estimate_tokens).sum::<usize>();
        if tokens.saturating_add(unit_tokens) > max_tokens {
            if chosen.is_empty() {
                return Tail { messages: Vec::new(), turns: 0, tokens: 0, omitted: Some("oversized"), partial: false, steps: 0 };
            }
            break;
        }
        tokens += unit_tokens;
        seen_turns.insert(unit.turn);
        chosen.push((unit.clone(), unit_tokens));
    }
    chosen.reverse();
    let partial = chosen.first().and_then(|(unit, _)| unit.messages.first()).is_some_and(|m| m.role == Role::Assistant);
    let steps = chosen.iter().filter(|(unit, _)| unit.assistant).count();
    let copied = chosen.into_iter().flat_map(|(unit, _)| unit.messages).collect();
    Tail { messages: copied, turns: seen_turns.len(), tokens, omitted: None, partial, steps }
}

fn units(messages: &[Message]) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut turn = 0usize;
    let mut index = 0usize;
    while index < messages.len() {
        let message = &messages[index];
        if message.role == Role::User {
            turn += 1;
            units.push(Unit { turn, messages: vec![clean(message.clone())].into_iter().flatten().collect(), assistant: false });
            index += 1;
        } else if message.role == Role::Assistant {
            let calls = message.parts.iter().filter_map(|part| match part {
                Part::ToolCall(call) => Some(call.id.clone()), _ => None,
            }).collect::<std::collections::HashSet<_>>();
            let mut following = Vec::new();
            let mut results = std::collections::HashSet::new();
            let mut cursor = index + 1;
            while cursor < messages.len() && messages[cursor].role == Role::Tool {
                let tool_message = &messages[cursor];
                following.push(tool_message.clone());
                for part in &tool_message.parts {
                    if let Part::ToolResult(result) = part { results.insert(result.call_id.clone()); }
                }
                cursor += 1;
            }
            if calls == results && (!calls.is_empty() || following.is_empty()) {
                let mut copied = Vec::new();
                if let Some(message) = clean(message.clone()) { copied.push(message); }
                for item in following {
                    if let Some(item) = clean(item) { copied.push(item); }
                }
                if !copied.is_empty() { units.push(Unit { turn, messages: copied, assistant: true }); }
                index = cursor;
            } else {
                // Drop dangling calls together with their partial results.
                index = cursor.max(index + 1);
            }
        } else {
            // A stray tool result is not a unit.
            index += 1;
        }
    }
    units
}

fn clean(mut message: Message) -> Option<Message> {
    if message.role != Role::Assistant { return Some(message); }
    message.parts.retain(|part| !matches!(part, Part::Reasoning(_)));
    (!message.parts.is_empty()).then_some(message)
}

fn estimate_tokens(message: &Message) -> usize {
    nx_llm::counting::estimate_tokens(&message.to_json(), false)
}
