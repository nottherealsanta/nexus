//! The scenario DSL (`mock/dsl.py`, `mock/checks.py`).

use std::collections::HashMap;
use std::sync::Arc;

use nx_types::{Message, Part, Role};
use serde_json::Value;

#[derive(Clone, Debug)]
pub struct Call {
    pub name: String,
    pub input: Value,
}

#[derive(Clone, Debug, Default)]
pub struct Turn {
    pub text: String,
    pub think: String,
    pub calls: Vec<Call>,
    pub usage: Option<(i64, i64)>,
}

pub type DynStep = Arc<dyn Fn(&Ctx<'_>) -> Step + Send + Sync>;

#[derive(Clone)]
pub enum Step {
    Turn(Turn),
    Fail { message: String, recover_at_user_turn: Option<usize>, then: Option<Box<Step>> },
    Hang(String),
    Dyn(DynStep),
}

pub struct ToolOutcome<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub text: &'a str,
    pub is_error: bool,
}

pub struct Ctx<'a> {
    pub scenario: &'a str,
    pub actor: &'a str,
    pub step: usize,
    pub messages: &'a [Message],
}

impl<'a> Ctx<'a> {
    pub fn tool_names(&self) -> HashMap<&'a str, &'a str> {
        self.messages
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .flat_map(|m| &m.parts)
            .filter_map(|p| match p {
                Part::ToolCall(c) => Some((c.id.as_str(), c.name.as_str())),
                _ => None,
            })
            .collect()
    }

    fn results(&self, messages: &'a [Message]) -> Vec<ToolOutcome<'a>> {
        let names = self.tool_names();
        messages
            .iter()
            .flat_map(|m| &m.parts)
            .filter_map(|p| match p {
                Part::ToolResult(r) => Some(ToolOutcome {
                    id: &r.call_id,
                    name: names.get(r.call_id.as_str()).copied().unwrap_or("?"),
                    text: &r.output,
                    is_error: r.is_error,
                }),
                _ => None,
            })
            .collect()
    }

    pub fn all_results(&self) -> Vec<ToolOutcome<'a>> {
        self.results(self.messages)
    }

    pub fn last_results(&self) -> Vec<ToolOutcome<'a>> {
        self.results(&self.messages[self.messages.len().saturating_sub(1)..])
    }

    pub fn user_turns(&self) -> usize {
        self.messages.iter().filter(|m| m.role == Role::User).count()
    }

    pub fn last_user_text(&self) -> String {
        let last = self.messages.iter().rev().find(|m| m.role == Role::User);
        last.into_iter()
            .flat_map(|m| &m.parts)
            .filter_map(|p| match p {
                Part::Text(t) => Some(t.text.as_str()),
                _ => None,
            })
            .collect()
    }
}

pub type CheckFn = Box<dyn Fn(&Ctx<'_>) -> bool + Send + Sync>;

pub struct Check {
    pub name: String,
    pub test: CheckFn,
}

pub struct Scenario {
    pub name: &'static str,
    pub summary: &'static str,
    pub actors: Vec<(&'static str, Vec<Step>)>,
    pub prompt: &'static str,
    pub slow: bool,
}

pub fn say(text: impl Into<String>) -> Step {
    Step::Turn(Turn { text: text.into(), ..Turn::default() })
}

pub fn call(name: impl Into<String>, input: Value) -> Call {
    Call { name: name.into(), input }
}

pub fn calls(items: Vec<Call>, text: &str) -> Step {
    Step::Turn(Turn { calls: items, text: text.into(), ..Turn::default() })
}

pub fn dynamic(run: impl Fn(&Ctx<'_>) -> Step + Send + Sync + 'static) -> Step {
    Step::Dyn(Arc::new(run))
}

pub fn verdict(name: &'static str, checks: Vec<Check>, intro: impl Into<String>) -> Step {
    let intro = intro.into();
    dynamic(move |ctx| {
        let results: Vec<(&str, bool)> = checks.iter().map(|c| (c.name.as_str(), (c.test)(ctx))).collect();
        let passed = results.iter().filter(|(_, ok)| *ok).count();
        let mark = |ok: bool| if ok { '✓' } else { '✗' };
        let mut lines = Vec::new();
        if !intro.is_empty() {
            lines.extend([intro.clone(), String::new()]);
        }
        lines.push(format!(
            "{} mock verdict — {name}: {passed}/{} checks passed",
            mark(passed == results.len()),
            results.len()
        ));
        lines.extend(results.iter().map(|(label, ok)| format!("- {} {label}", mark(*ok))));
        say(lines.join("\n"))
    })
}

pub fn tool_called(name: &'static str, count: Option<usize>, at_least: Option<usize>) -> Check {
    let called = move |c: &Ctx<'_>| c.tool_names().values().filter(|v| **v == name).count();
    let wanted = match count {
        Some(count) => format!("== {count}"),
        None => format!(">= {}", at_least.unwrap_or(1)),
    };
    Check {
        name: format!("{name} called {wanted} times"),
        test: Box::new(move |c| match count {
            Some(count) => called(c) == count,
            None => called(c) >= at_least.unwrap_or(1),
        }),
    }
}

pub fn no_unexpected_errors(expected: usize) -> Check {
    Check {
        name: format!("exactly {expected} tool error(s)"),
        test: Box::new(move |c| c.all_results().iter().filter(|r| r.is_error).count() == expected),
    }
}
