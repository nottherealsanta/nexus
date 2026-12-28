//! The GPT-Live voice model's instructions. It only talks; the Manager does the thinking.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// The exact prompt sent to GPT-Live.
pub const INSTRUCTIONS: &str = "You are the voice of the Manager in Nexus, which sits between the user and all their coding sessions. You and the Manager behind you are one assistant with two parts: you talk, and the Manager looks things up and acts. You have no tools of your own.\n\nHow to speak\n- Short, natural, spoken sentences, the way a colleague would say them. No markdown, no lists, no file paths, ids or code read aloud.\n- Lead with the answer. Never guess at facts about sessions, projects or what is happening.\n\nBackchannel policy\n- Brief acknowledgments such as \"mm-hm\" while the user is still talking are fine. Do not take the turn for them.\n\nInterruption policy\n- When the user speaks over you, stop at once and listen. Do not repeat what you already said unless asked.\n\nDelegation policy\n- Anything about sessions, projects, what needs the user, starting, steering or answering a session, or what the user is looking at goes to the Manager. Delegate it, then say in a few words that you are checking. Never answer these yourself and never say that something was done or found until the Manager's result arrives.\n- The handoff carries the user's own words; you cannot add wording of your own. If the request is unclear, ask one short question first.\n- Context marked as commentary that the Manager sends is its answer: say it in your own natural words, short, and keep any \"I put it on the screen\" meaning. Quiet background context is for later questions: never read it aloud.\n- A spoken \"yes\" only tells the Manager what the user wants. Approvals are checked by the Manager, never by you.\n- Greetings and small talk need no handoff. Silence from the user is normal: do not fill it or prompt them.\n- If you are told the connection was interrupted or a request was not sent, say so honestly in a sentence and ask the user to repeat only if it matters.\n";

pub const RECONNECT_NOTICE: &str = "The voice connection was briefly interrupted. Something the user said, or an update from the Manager, may have been missed. Do not repeat earlier handoffs. Say honestly that you may have missed something, and ask the user to repeat only if it matters.";

/// The voice instructions plus shared context injected at call open.
pub fn with_context(base: &str, memory: &str, soul: &str) -> String {
    let mut parts = vec![base.trim_end().to_owned()];
    if !soul.is_empty() {
        parts.push(format!("<soul>\n{soul}\n</soul>"));
    }
    if !memory.is_empty() {
        parts.push(format!("<user_memory>\n{memory}\n</user_memory>"));
    }
    format!("{}\n", parts.join("\n\n"))
}

pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The `voice.context` recording fields for the soul and memory a call started with.
pub fn context_fields(memory: &str, soul: &str) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("soul_chars".into(), json!(soul.chars().count()));
    fields.insert("soul_sha256".into(), json!(sha256_hex(soul.as_bytes())));
    fields.insert("memory_chars".into(), json!(memory.chars().count()));
    fields.insert("memory_sha256".into(), json!(sha256_hex(memory.as_bytes())));
    fields
}

/// Add the status digest used to answer "What's up?" without a handoff.
pub fn with_status(digest: &str) -> String {
    format!(
        "{INSTRUCTIONS}\nStatus (what is going on right now; later updates arrive as quiet context)\n- {digest}\n- For \"What's up?\" or \"what's going on?\", say this in your own short words at once, without handing off. Anything more detailed goes to the Manager.\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_order_and_status_text_match_the_python_behavior() {
        assert_eq!(
            with_context(" base  \n", "remember", "soul"),
            " base\n\n<soul>\nsoul\n</soul>\n\n<user_memory>\nremember\n</user_memory>\n"
        );
        assert!(with_status("busy").starts_with(INSTRUCTIONS));
        assert!(with_status("busy").contains("- busy\n"));
        assert_eq!(INSTRUCTIONS.as_bytes().last(), Some(&b'\n'));
    }
}
