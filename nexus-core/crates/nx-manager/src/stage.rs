//! The stage: the one card the Manager is showing (docs/manager.md 10.4 and 10.7).
//!
//! A card is a typed payload that Core builds and validates and each client draws natively; there is no free HTML.
//! The Manager's `show` tool names *what* to show and Core fills the facts from the source, so a card can never
//! carry words the Manager invented in a session's name. One card at a time: `show` replaces, `clear` removes,
//! and everything is bounded with the clipping stated in the card (`more`, `clipped`).
#![allow(clippy::type_complexity)]

use std::sync::Mutex;

use nx_base::compat::{is_py_space, py_strip};
use nx_base::json::py_dumps;
use serde_json::{Map, Value, json};

use crate::retrieval::lock;

pub const CARD_TYPES: [&str; 10] =
    ["board", "sessions", "approval", "question", "diagram", "excerpt", "note", "markdown", "diff", "choices"];
pub const BOARD_ROWS: usize = 4;
pub const SESSION_ROWS: usize = 8;
pub const TITLE_CHARS: usize = 80;
pub const APPROVAL_SUMMARY_CHARS: usize = 200;
pub const APPROVAL_DETAIL_CHARS: usize = 4000;
pub const QUESTION_CHARS: usize = 600;
pub const OPTION_CHARS: usize = 100;
pub const MAX_OPTIONS: usize = 10;
pub const DIAGRAM_CHARS: usize = 4000;
pub const EXCERPT_CHARS: usize = 1200;
pub const NOTE_CHARS: usize = 1500;
pub const MARKDOWN_CHARS: usize = 8000;
pub const DIFF_CHARS: usize = 12000;
pub const CHOICES_PROMPT_CHARS: usize = 600;
pub const CHOICE_OPTIONS_MIN: usize = 2;
pub const CHOICE_OPTIONS_MAX: usize = 6;

/// The Manager asked for a card Core cannot build; the message goes back to the model.
#[derive(Clone, Debug)]
pub struct CardError(pub String);

impl std::fmt::Display for CardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CardError {}

pub(crate) fn cut(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn chars_len(text: &str) -> usize {
    text.chars().count()
}

/// `text` cut to `limit` characters; the flag says it was cut.
pub fn clip(text: &str, limit: usize) -> (String, bool) {
    let text = py_strip(text);
    if chars_len(text) <= limit {
        return (text.to_owned(), false);
    }
    let kept = cut(text, limit.saturating_sub(1));
    (format!("{}…", kept.trim_end_matches(is_py_space)), true)
}

fn text_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// One numbered row: `{n, session_id, handle, title, project, state, why?}`.
pub fn row(n: usize, session: &Value, why: Option<&str>) -> Value {
    let (title, _) = clip(&text_of(session.get("title")), TITLE_CHARS);
    let field = |key: &str| text_of(session.get(key));
    let state = match session.get("state") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => "unknown".into(),
    };
    let mut out = Map::new();
    out.insert("n".into(), n.into());
    out.insert("session_id".into(), session.get("session_id").cloned().unwrap_or(Value::Null));
    out.insert("handle".into(), session.get("handle").cloned().unwrap_or(Value::Null));
    out.insert("title".into(), title.into());
    out.insert("project".into(), field("project").into());
    out.insert("state".into(), state.into());
    if let Some(why) = why.filter(|w| !w.is_empty()) {
        out.insert("why".into(), clip(why, 120).0.into());
    }
    Value::Object(out)
}

/// Needs you / running / finished. `n` numbers across the whole card, so "2" is one row.
pub fn board(columns: &Value, project: Option<&str>, rows_per_column: usize) -> Value {
    let mut shown = Map::new();
    let mut more = Map::new();
    let mut n = 0;
    for name in ["needs_you", "running", "finished"] {
        let items: &[Value] = columns.get(name).and_then(Value::as_array).map_or(&[], Vec::as_slice);
        let mut rows = Vec::new();
        for item in items.iter().take(rows_per_column) {
            n += 1;
            rows.push(row(n, item, item.get("why").and_then(Value::as_str)));
        }
        shown.insert(name.into(), Value::Array(rows));
        more.insert(name.into(), items.len().saturating_sub(rows_per_column).into());
    }
    let mut payload = Map::new();
    payload.insert("type".into(), "board".into());
    payload.insert("columns".into(), Value::Object(shown));
    payload.insert("more".into(), Value::Object(more));
    if let Some(project) = project.filter(|p| !p.is_empty()) {
        payload.insert("project".into(), project.into());
    }
    Value::Object(payload)
}

pub fn sessions(items: &[Value], limit: usize, more: usize) -> Value {
    let rows: Vec<Value> = items
        .iter()
        .take(limit)
        .enumerate()
        .map(|(i, item)| row(i + 1, item, item.get("why").and_then(Value::as_str)))
        .collect();
    json!({
        "type": "sessions",
        "rows": rows,
        "more": items.len().saturating_sub(limit) + more,
    })
}

fn render_args(args: &Value) -> String {
    if args.as_object().is_none_or(Map::is_empty) {
        return String::new();
    }
    let options = nx_base::json::PyOptions { ensure_ascii: false, indent: Some(2), ..Default::default() };
    py_dumps(args, &options)
}

/// The pending permission request as the user needs to see it: the tool and the exact call.
pub fn approval(session_id: &str, handle: &str, approval_id: &str, request: &Value) -> Value {
    let tool = request.get("tool").and_then(Value::as_str).filter(|t| !t.is_empty()).unwrap_or("tool");
    let empty = Map::new();
    let args = request.get("args").and_then(Value::as_object).unwrap_or(&empty);
    let args_value = Value::Object(args.clone());
    let (summary, detail) = if tool == "bash" && args.get("command").is_some_and(Value::is_string) {
        let command = text_of(args.get("command"));
        let stripped = py_strip(&command);
        let first = stripped.lines().next().unwrap_or("");
        (format!("run: {first}"), command)
    } else if args.get("path").is_some_and(Value::is_string) || args.get("file_path").is_some_and(Value::is_string) {
        let target = args
            .get("path")
            .filter(|v| v.is_truthy_like())
            .or_else(|| args.get("file_path"))
            .cloned()
            .unwrap_or(Value::Null);
        (format!("{tool}: {}", text_of(Some(&target))), render_args(&args_value))
    } else {
        (tool.to_owned(), render_args(&args_value))
    };
    let (summary, summary_cut) = clip(&summary, APPROVAL_SUMMARY_CHARS);
    let (detail, detail_cut) = clip(&detail, APPROVAL_DETAIL_CHARS);
    json!({
        "type": "approval",
        "session_id": session_id,
        "handle": handle,
        "approval_id": approval_id,
        "summary": summary,
        "detail": detail,
        "clipped": summary_cut || detail_cut,
    })
}

trait TruthyLike {
    fn is_truthy_like(&self) -> bool;
}

impl TruthyLike for Value {
    fn is_truthy_like(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0),
            Value::String(s) => !s.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Object(o) => !o.is_empty(),
        }
    }
}

/// The pending `ask`: its first question and that question's option labels.
pub fn question(session_id: &str, handle: &str, request: &Value) -> Result<Value, CardError> {
    let items: Vec<&Map<String, Value>> = request
        .get("questions")
        .and_then(Value::as_array)
        .map(|qs| qs.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default();
    let Some(first) = items.first() else {
        return Err(CardError("that question request has no questions".into()));
    };
    let mut text = text_of(first.get("question"));
    if items.len() > 1 {
        text.push_str(&format!("\n(and {} more question{})", items.len() - 1, if items.len() > 2 { "s" } else { "" }));
    }
    let (text, _) = clip(&text, QUESTION_CHARS);
    let options: Vec<String> = first
        .get("options")
        .and_then(Value::as_array)
        .map(|os| os.iter().filter_map(Value::as_object).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .map(|o| {
            let label = o.get("label").and_then(Value::as_str).filter(|l| !l.is_empty());
            let id = o.get("id").and_then(Value::as_str).unwrap_or("");
            clip(label.unwrap_or(id), OPTION_CHARS).0
        })
        .take(MAX_OPTIONS)
        .collect();
    Ok(json!({"type": "question", "session_id": session_id, "handle": handle, "question": text, "options": options}))
}

/// A Mermaid diagram the Manager wrote. Too long is refused rather than cut: half a diagram is a wrong one.
pub fn diagram(source: Option<&Value>) -> Result<Value, CardError> {
    let Some(source) = source.and_then(Value::as_str) else {
        return Err(CardError("diagram needs a non-empty Mermaid source string".into()));
    };
    let mut cleaned = py_strip(source).to_owned();
    if cleaned.is_empty() {
        return Err(CardError("diagram needs a non-empty Mermaid source string".into()));
    }
    if cleaned.starts_with("```") {
        let lines: Vec<&str> = cleaned.lines().collect();
        let kept = if lines.last().is_some_and(|l| py_strip(l).starts_with("```")) {
            &lines[1..lines.len().saturating_sub(1)]
        } else {
            &lines[1.min(lines.len())..]
        };
        cleaned = py_strip(&kept.join("\n")).to_owned();
    }
    let source = cleaned.as_str();
    let size = chars_len(source);
    if size > DIAGRAM_CHARS {
        return Err(CardError(format!(
            "the diagram is {size} characters; the limit is {DIAGRAM_CHARS}. Draw a smaller one and offer to show the rest"
        )));
    }
    Ok(json!({"type": "diagram", "source": source, "clipped": false}))
}

pub fn excerpt(handle: &str, session_id: &str, text: &str) -> Result<Value, CardError> {
    let (markdown, cut) = clip(text, EXCERPT_CHARS);
    if markdown.is_empty() {
        return Err(CardError("there is no text to excerpt".into()));
    }
    Ok(json!({"type": "excerpt", "handle": handle, "session_id": session_id, "markdown": markdown, "clipped": cut}))
}

fn text_card(markdown: Option<&Value>, what: &str, limit: usize) -> Result<(String, bool), CardError> {
    let Some(text) = markdown.and_then(Value::as_str).filter(|t| !py_strip(t).is_empty()) else {
        return Err(CardError(format!("{what} needs non-empty markdown text")));
    };
    Ok(clip(text, limit))
}

pub fn note(markdown: Option<&Value>) -> Result<Value, CardError> {
    let (text, cut) = text_card(markdown, "note", NOTE_CHARS)?;
    Ok(json!({"type": "note", "markdown": text, "clipped": cut}))
}

/// A markdown card body the Manager wrote, bounded with a clipping flag.
pub fn markdown(markdown: Option<&Value>) -> Result<Value, CardError> {
    let (text, cut) = text_card(markdown, "markdown", MARKDOWN_CHARS)?;
    Ok(json!({"type": "markdown", "markdown": text, "clipped": cut}))
}

/// A unified diff (from a session's changes or the Manager's own text), bounded and clipped.
pub fn diff(
    text: Option<&Value>,
    handle: Option<&str>,
    session_id: Option<&str>,
    path: Option<&str>,
) -> Result<Value, CardError> {
    let Some(text) = text.and_then(Value::as_str).filter(|t| !py_strip(t).is_empty()) else {
        return Err(CardError("diff needs non-empty unified diff text".into()));
    };
    let (body, cut) = clip(text, DIFF_CHARS);
    let mut payload = Map::new();
    payload.insert("type".into(), "diff".into());
    payload.insert("diff".into(), body.into());
    payload.insert("clipped".into(), cut.into());
    for (key, value) in [("handle", handle), ("session_id", session_id), ("path", path)] {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            payload.insert(key.into(), value.into());
        }
    }
    Ok(Value::Object(payload))
}

/// A prompt with 2 to 6 option labels the user picks from.
pub fn choices(prompt: Option<&Value>, options: Option<&Value>) -> Result<Value, CardError> {
    let Some(prompt) = prompt.and_then(Value::as_str).filter(|p| !py_strip(p).is_empty()) else {
        return Err(CardError("choices needs a non-empty prompt".into()));
    };
    let Some(options) = options.and_then(Value::as_array).filter(|o| o.iter().all(Value::is_string)) else {
        return Err(CardError("choices needs a list of option labels".into()));
    };
    let mut labels = Vec::new();
    for option in options {
        let raw = option.as_str().unwrap_or_default();
        let label = raw.split(is_py_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
        if label.is_empty() {
            return Err(CardError("choices options must be non-empty labels".into()));
        }
        labels.push(clip(&label, OPTION_CHARS).0);
    }
    if labels.len() < CHOICE_OPTIONS_MIN || labels.len() > CHOICE_OPTIONS_MAX {
        return Err(CardError(format!("choices needs {CHOICE_OPTIONS_MIN} to {CHOICE_OPTIONS_MAX} options")));
    }
    let (text, _) = clip(prompt, CHOICES_PROMPT_CHARS);
    Ok(json!({"type": "choices", "prompt": text, "options": labels}))
}

/// A built card; `payload` is the exact 10.7 shape plus `id`, `kind`, `focused`, `title?`.
#[derive(Clone, Debug)]
pub struct Card {
    pub payload: Map<String, Value>,
}

impl Card {
    pub fn id(&self) -> &str {
        self.payload.get("id").and_then(Value::as_str).unwrap_or("")
    }

    pub fn type_(&self) -> &str {
        self.payload.get("type").and_then(Value::as_str).unwrap_or("")
    }

    /// Every numbered row of a board or sessions card, in `n` order.
    pub fn rows(&self) -> Vec<Map<String, Value>> {
        let mut rows: Vec<Map<String, Value>> = Vec::new();
        match self.type_() {
            "board" => {
                if let Some(columns) = self.payload.get("columns").and_then(Value::as_object) {
                    for column in columns.values().filter_map(Value::as_array) {
                        rows.extend(column.iter().filter_map(Value::as_object).cloned());
                    }
                }
                rows.sort_by_key(|r| r.get("n").and_then(Value::as_u64).unwrap_or(0));
            }
            "sessions" => {
                if let Some(items) = self.payload.get("rows").and_then(Value::as_array) {
                    rows.extend(items.iter().filter_map(Value::as_object).cloned());
                }
            }
            _ => {}
        }
        rows
    }
}

/// Give a built body its card identity (stable `id`, `kind` and `type`).
pub fn finish(body: Map<String, Value>, focused: bool, title: Option<&Value>) -> Card {
    let mut payload = Map::new();
    payload.insert("id".into(), format!("card_{}", nx_base::ids::token_hex(6)).into());
    payload.insert("kind".into(), body.get("type").cloned().unwrap_or(Value::Null));
    payload.insert("focused".into(), focused.into());
    for (key, value) in body {
        payload.insert(key, value);
    }
    if let Some(title) = title.and_then(Value::as_str).filter(|t| !py_strip(t).is_empty()) {
        payload.insert("title".into(), clip(title, TITLE_CHARS).0.into());
    }
    Card { payload }
}

struct StageInner {
    card: Option<Card>,
    last_card: Option<Map<String, Value>>,
    dismissed: Option<String>,
}

/// The current card, the last dismissed card and what the user did to it. Nothing here is durable.
pub struct Stage {
    publish: Box<dyn Fn(Option<&Map<String, Value>>) + Send + Sync>,
    inner: Mutex<StageInner>,
}

impl Stage {
    pub fn new(publish: impl Fn(Option<&Map<String, Value>>) + Send + Sync + 'static) -> Self {
        Self {
            publish: Box::new(publish),
            inner: Mutex::new(StageInner { card: None, last_card: None, dismissed: None }),
        }
    }

    pub fn show(&self, card: Card) -> Card {
        let mut inner = lock(&self.inner);
        self.dismiss_unlocked(&mut inner);
        inner.card = Some(card.clone());
        (self.publish)(Some(&card.payload));
        card
    }

    fn dismiss_unlocked(&self, inner: &mut StageInner) {
        inner.last_card = None;
        inner.dismissed = None;
    }

    /// Remove the card. Returns whether there was one.
    pub fn clear(&self) -> bool {
        let mut inner = lock(&self.inner);
        self.dismiss_unlocked(&mut inner);
        if inner.card.is_none() {
            return false;
        }
        inner.card = None;
        (self.publish)(None);
        true
    }

    /// The user closed the card. A stale id (an older card) changes nothing.
    /// Drop the card without publishing: the call that showed it is over.
    pub fn forget_card(&self) {
        lock(&self.inner).card = None;
    }

    /// A new call starts with no card and no last card.
    pub fn reset(&self) {
        let mut inner = lock(&self.inner);
        inner.card = None;
        inner.last_card = None;
    }

    pub fn dismiss(&self, card_id: &str) -> bool {
        let mut inner = lock(&self.inner);
        let Some(card) = inner.card.as_ref().filter(|c| c.id() == card_id).cloned() else { return false };
        inner.last_card = Some(card.payload.clone());
        inner.dismissed = Some(format!("{} card", card.type_()));
        inner.card = None;
        (self.publish)(None);
        true
    }

    pub fn take_dismissed(&self) -> Option<String> {
        lock(&self.inner).dismissed.take()
    }

    /// The row the user saw numbered `n` on the current card, if any.
    pub fn row(&self, n: u64) -> Option<Value> {
        let card = lock(&self.inner).card.clone()?;
        card.rows().into_iter().find(|r| r.get("n").and_then(Value::as_u64) == Some(n)).map(Value::Object)
    }

    pub fn payload(&self) -> Option<Map<String, Value>> {
        lock(&self.inner).card.as_ref().map(|c| c.payload.clone())
    }

    pub fn last_payload(&self) -> Option<Map<String, Value>> {
        lock(&self.inner).last_card.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_are_bounded_and_stated() {
        assert_eq!(clip("  hello  ", 5), ("hello".into(), false));
        assert_eq!(clip("abcdef", 4), ("abc…".into(), true));
        let a = approval("s", "h", "ap", &json!({"tool": "bash", "args": {"command": " ls -l\nfoo"}}));
        assert_eq!(a["summary"], "run: ls -l");
        assert_eq!(a["detail"], "ls -l\nfoo");
        assert!(diagram(Some(&json!("```mermaid\ngraph TD\n```"))).unwrap()["source"] == "graph TD");
        assert_eq!(
            choices(Some(&json!("Pick")), Some(&json!(["a", "b", "c"]))).unwrap()["options"].as_array().unwrap().len(),
            3
        );
        assert_eq!(choices(Some(&json!("Pick")), Some(&json!(["a"]))).unwrap_err().0, "choices needs 2 to 6 options");
    }

    #[test]
    fn one_card_at_a_time_with_a_back_dismissal() {
        let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let stage = Stage::new(move |p| sink.lock().unwrap().push(p.is_some()));
        let card =
            finish(json!({"type": "note", "markdown": "x", "clipped": false}).as_object().unwrap().clone(), true, None);
        let shown = stage.show(card.clone());
        assert!(stage.clear());
        assert!(!stage.clear());
        let board = finish(
            json!({"type": "board", "columns": {"needs_you": [], "running": [], "finished": []}, "more": {}})
                .as_object()
                .unwrap()
                .clone(),
            true,
            None,
        );
        stage.show(board);
        assert!(!stage.dismiss(shown.id()));
        assert!(!stage.dismiss("card_stale"));
        stage.show(card);
        assert!(stage.dismiss(shown.id()));
        assert_eq!(stage.take_dismissed().as_deref(), Some("note card"));
        assert_eq!(*seen.lock().unwrap(), vec![true, false, true, true, false]);
    }
}
