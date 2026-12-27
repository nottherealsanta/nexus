//! A scripted Manager for tests, screenshots and client development (`[manager] model =
//! "mock/manager_demo"`, `mock/scenarios/manager_demo.py`).
//!
//! It reads the user's words from the `<user_said>` block of each turn and answers with real Manager tool
//! calls, so every card, navigation and `via Manager` label is produced by the same code path a real model
//! would drive. It then speaks a short reply built from the tool results, saying plainly when a tool failed.
//!
//! | words contain | does |
//! | --- | --- |
//! | `going on`, `needs me`, `board` | `overview`, then `show` a board card |
//! | `list <words>`, `find <words>` | `find_sessions`, then `show` a sessions card of the matches |
//! | `diagram` | `show` a small flowchart card |
//! | `note` | `show` a note card |
//! | `excerpt <handle>` | `show` an excerpt of that session's last answer |
//! | `approval` | `session_status` of the first session that needs the user, then `show` its approval card |
//! | `question` | the same for a waiting question |
//! | `open the first/second/third one` (or `open 2`) | `navigate` to that row of the card on the stage |
//! | `open <handle>` | `navigate` to that session |
//! | `go back` | `navigate` back |
//! | `what am i looking at` | `current_view` |
//! | `clear`, `close` | `clear_stage` |
//! | `yes`, `approve` | `decide_approval` (allow) for the approval last shown; `no`, `deny` denies |
//! | `start <task> in <project>` | `start_session` |
//! | `tell <handle> <text>` | `send_to_session` |
//! | `stop <handle>` | `interrupt_session` |
//! | anything else | a short spoken line |

use regex::Regex;
use serde_json::{Value, json};

use super::dsl::*;
use crate::util::head;

const HANDLE: &str = r"([a-z0-9][a-z0-9-]*)";

/// The groups of the first match.
fn find<'a>(pattern: &str, text: &'a str) -> Option<Vec<&'a str>> {
    let found = Regex::new(pattern).ok()?.captures(text)?;
    Some(found.iter().skip(1).map(|m| m.map_or("", |m| m.as_str())).collect())
}

fn has(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).is_ok_and(|r| r.is_match(text))
}

/// The first two groups of the last match.
fn last<'a>(pattern: &str, text: &'a str) -> Option<(&'a str, &'a str)> {
    let found = Regex::new(pattern).ok()?.captures_iter(text).last()?;
    Some((found.get(1)?.as_str(), found.get(2)?.as_str()))
}

fn words(ctx: &Ctx<'_>) -> String {
    let text = ctx.last_user_text();
    let said = find(r"(?s)<user_said[^>]*>\n?(.*?)\n?</user_said>", &text).and_then(|g| g.first().copied());
    nx_base::compat::py_strip(said.unwrap_or(&text)).to_lowercase()
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("")
}

/// Speak from what the tools said. A failure is reported as one.
fn reply(ctx: &Ctx<'_>) -> Step {
    let results = ctx.last_results();
    if let Some(failed) = results.iter().find(|r| r.is_error) {
        let text = failed.text.split(". ").next().unwrap_or("");
        let text = head(first_line(text), 160).trim_end_matches('.');
        return say(format!("I could not do that. {text}."));
    }
    let ran = |name: &str| results.iter().any(|r| r.name == name);
    let top = results.first().map_or("", |r| r.text);
    if let Some(decided) = results.iter().find(|r| r.name == "decide_approval") {
        return say(first_line(decided.text));
    }
    if ran("start_session") || ran("send_to_session") || ran("interrupt_session") || ran("current_view") {
        return say(first_line(top));
    }
    if ran("navigate") {
        return say("Opened it.");
    }
    if ran("show") {
        return say("I put it on the screen.");
    }
    if ran("clear_stage") {
        return say("Closed.");
    }
    if ran("find_sessions") {
        if top.contains("AMBIGUOUS") {
            let rest = top.rsplit("Ask the user:").next().unwrap_or("");
            return say(format!("I found a few close matches. {}", first_line(nx_base::compat::py_strip(rest))));
        }
        return say(first_line(top));
    }
    say("Done.")
}

fn one(name: &str, input: Value) -> Step {
    calls(vec![call(name, input)], "")
}

pub(super) fn decide(ctx: &Ctx<'_>) -> Step {
    if ctx.messages.last().is_some_and(|m| m.role == nx_types::Role::Tool) {
        // After an overview/find/status, a card comes next; after the card, speak.
        let results = ctx.last_results();
        let names: Vec<&str> = results.iter().map(|r| r.name).collect();
        let top = results.first().map_or("", |r| r.text);
        if names == ["overview"] && has(r"approval|question", &words(ctx)) {
            let pattern = format!(r"(approval|question) (?:per|qst)_\w+ for {HANDLE}");
            return match last(&pattern, top) {
                Some((_, handle)) => one("session_status", json!({"handle": handle})),
                None => say("Nothing is waiting on you."),
            };
        }
        if names.last() == Some(&"overview") {
            return one("show", json!({"type": "board"}));
        }
        if names == ["find_sessions"] {
            let matches = top.rsplit("matches:").next().unwrap_or("");
            let pattern = format!(r"(?m)^\s*(?:\d+\.\s*)?{HANDLE}: ");
            let handles: Vec<&str> = Regex::new(&pattern)
                .map(|r| r.captures_iter(matches).filter_map(|c| Some(c.get(1)?.as_str())).collect())
                .unwrap_or_default();
            if !handles.is_empty() && !top.contains("AMBIGUOUS") {
                let handles = &handles[..handles.len().min(8)];
                return one("show", json!({"type": "sessions", "handles": handles}));
            }
        }
        if names == ["session_status"] {
            if let Some(found) = find(r"approval (per_\w+) for", top) {
                return one("show", json!({"type": "approval", "approval": found[0]}));
            }
            if let Some(found) = find(r"question (qst_\w+) for", top) {
                return one("show", json!({"type": "question", "question": found[0]}));
            }
        }
        return reply(ctx);
    }

    let words = words(ctx);
    let history: Vec<&str> = ctx.all_results().iter().map(|r| r.text).collect();
    let history = history.join("\n");
    if has(r"going on|needs me|board|status", &words) {
        return one("overview", json!({}));
    }
    if let Some(found) = find(r"(?:list|find|search for)\s+(.+)", &words) {
        return one("find_sessions", json!({"query": found[0]}));
    }
    if words.contains("diagram") {
        let source = "flowchart TD\n  Client --> Core\n  Core --> Store\n  Core --> Provider";
        return one("show", json!({"type": "diagram", "source": source}));
    }
    if has(r"\bnote\b", &words) {
        let markdown = "**Next steps**\n\n- Review the migration\n- Run the tests";
        return one("show", json!({"type": "note", "markdown": markdown}));
    }
    if let Some(found) = find(&format!(r"excerpt\s+{HANDLE}"), &words) {
        return one("show", json!({"type": "excerpt", "handle": found[0]}));
    }
    if has(r"approval|question", &words) {
        return one("overview", json!({}));
    }
    if words.contains("go back") || words.trim_matches([' ', '.', '!']) == "back" {
        return one("navigate", json!({"back": true}));
    }
    if let Some(found) = find(r"open (?:the )?(first|second|third|fourth|fifth|[1-5])(?: one)?\b", &words) {
        let row = match found[0] {
            "first" | "1" => 1,
            "second" | "2" => 2,
            "third" | "3" => 3,
            "fourth" | "4" => 4,
            _ => 5,
        };
        return one("navigate", json!({"row": row}));
    }
    if let Some(found) = find(&format!(r"open\s+{HANDLE}"), &words) {
        return one("navigate", json!({"handle": found[0]}));
    }
    if words.contains("looking at") {
        return one("current_view", json!({}));
    }
    if has(r"\b(clear|close)\b", &words) {
        return one("clear_stage", json!({}));
    }
    let deny = has(r"\b(no|deny|don't)\b", &words);
    if deny || has(r"\b(yes|yeah|approve|allow|go ahead)\b", &words) {
        return match last(&format!(r"approval (per_\w+) for {HANDLE}"), &history) {
            Some((approval, handle)) => {
                one("decide_approval", json!({"handle": handle, "approval": approval, "allow": !deny}))
            }
            None => say("There is nothing waiting that I have shown you."),
        };
    }
    if let Some(found) = find(r"start\s+(.+?)\s+in\s+(\S+)", &words) {
        return one("start_session", json!({"project": found[1], "prompt": found[0]}));
    }
    if let Some(found) = find(&format!(r"tell\s+{HANDLE}\s+(.+)"), &words) {
        return one("send_to_session", json!({"handle": found[0], "text": found[1]}));
    }
    if let Some(found) = find(&format!(r"stop\s+{HANDLE}"), &words) {
        return one("interrupt_session", json!({"handle": found[0]}));
    }
    say("Okay. Ask me what's going on, or to find a session.")
}
