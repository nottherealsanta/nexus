//! Ticket files: Markdown with frontmatter in `<home>/tickets/<ID>.md` (plans/102-tickets.md, docs/tickets.md).
//!
//! Known frontmatter keys and sections are parsed; unknown keys and sections are kept so a hand edit survives Core's
//! next write. A file that does not parse is reported with its error and never overwritten.

use std::collections::HashSet;
use std::path::Path;
use std::time::UNIX_EPOCH;

use indexmap::IndexMap;
use nx_base::time::{local_iso, parse_iso};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::yaml;

pub const LIMIT_TITLE: usize = 120;
pub const LIMIT_NOW: usize = 600;
pub const LIMIT_LOG: usize = 280;
pub const LIMIT_DECISION: usize = 300;
pub const LIMIT_QUESTION: usize = 800;
pub const LIMIT_OPTION: usize = 120;
pub const LIMIT_OPTIONS: usize = 5;
pub const LIMIT_CHECK: usize = 200;
pub const LIMIT_CHECKS: usize = 20;
pub const LIMIT_GOAL: usize = 8_000;
pub const LIMIT_PICTURES: usize = 4;
pub const LIMIT_PICTURE_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_FILE_BYTES: usize = 256 * 1024;

pub const STATUSES: [&str; 3] = ["todo", "in_progress", "done"];
pub const NEEDS_KINDS: [&str; 3] = ["decision", "review", "blocked"];
pub const RUN_INS: [&str; 2] = ["checkout", "worktree"];
pub const DEFAULT_RUN_IN: &str = "checkout";

fn is_known_key(key: &str) -> bool {
    matches!(
        key,
        "id" | "title"
            | "project"
            | "status"
            | "needs_you"
            | "asked"
            | "agent"
            | "model"
            | "effort"
            | "run_in"
            | "plan"
            | "worktree"
            | "branch"
            | "sessions"
            | "created"
            | "updated"
            | "done_at"
            | "archived"
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub text: String,
    pub done: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub date: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LogEntry {
    pub time: String,
    pub by: String,
    pub text: String,
    pub images: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OtherSection {
    pub title: String,
    pub body: String,
}

#[derive(Clone, Debug)]
pub struct Ticket {
    pub id: String,
    pub title: String,
    pub project: Option<String>,
    pub status: String,
    pub needs_you: Option<String>,
    pub asked: Option<f64>,
    pub question: String,
    pub options: Vec<String>,
    /// 1-based option number.
    pub recommended: Option<usize>,
    pub images: Vec<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub run_in: String,
    pub plan: Option<String>,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub sessions: Vec<String>,
    pub created: f64,
    pub updated: f64,
    pub done_at: Option<f64>,
    /// When the user archived it; the status stays as it was.
    pub archived: Option<f64>,
    pub goal: String,
    pub done_when: Vec<Check>,
    pub now: String,
    pub decisions: Vec<Decision>,
    pub log: Vec<LogEntry>,
    pub other: Vec<OtherSection>,
    pub meta: Map<String, Value>,
    pub path: String,
    pub revision: String,
}

impl Ticket {
    pub fn current_session(&self) -> Option<&str> {
        self.sessions.last().map(String::as_str)
    }

    pub fn summary_json(&self) -> Value {
        json!({
            "id": self.id,
            "title": self.title,
            "project_id": self.project,
            "status": self.status,
            "needs_you": self.asked_json(),
            "now": self.now,
            "checks": {
                "done": self.done_when.iter().filter(|c| c.done).count(),
                "total": self.done_when.len(),
            },
        })
    }

    pub fn asked_json(&self) -> Value {
        match &self.needs_you {
            Some(kind) => json!({
                "kind": kind,
                "question": self.question,
                "options": self.options,
                "recommended": self.recommended,
                "images": self.images,
                "asked": self.asked.unwrap_or(self.updated),
            }),
            None => Value::Null,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Problem {
    pub id: String,
    pub title: String,
    pub project: Option<String>,
    pub status: String,
    pub path: String,
    pub error: String,
    pub revision: String,
}

#[derive(Clone, Debug, Default)]
pub struct Found {
    pub tickets: IndexMap<String, Ticket>,
    pub problems: IndexMap<String, Problem>,
}

/// `tickets/` under the home directory.
pub fn tickets_dir() -> Result<std::path::PathBuf, String> {
    Ok(nx_base::paths::home().map_err(|e| e.to_string())?.join("tickets"))
}

pub fn files_dir(root: &Path, id: &str) -> std::path::PathBuf {
    root.join("files").join(id)
}

pub fn revision_of(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn check_id(id: &str) -> Result<(), String> {
    let bad = || "a ticket id is <KEY>-<number>, such as NEX-14".to_owned();
    let (key, number) = id.split_once('-').ok_or_else(bad)?;
    if key.is_empty()
        || !key.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        || !key.chars().next().is_some_and(|c| c.is_ascii_uppercase())
    {
        return Err(bad());
    }
    if number.is_empty()
        || !number.chars().all(|c| c.is_ascii_digit())
        || number.starts_with('0')
        || number.parse::<u64>().ok().is_none_or(|n| n == 0)
    {
        return Err(bad());
    }
    Ok(())
}

pub fn parse_id(id: &str) -> Option<(String, u64)> {
    check_id(id).ok()?;
    let (key, number) = id.split_once('-')?;
    Some((key.to_owned(), number.parse().ok()?))
}

/// A project's key: the first three letters of its name, upper case, with a digit when another project has it.
pub fn derive_key(project_name: Option<&str>, used: &HashSet<String>) -> String {
    let Some(name) = project_name else {
        return "GEN".into();
    };
    let mut base: String =
        name.chars().filter(|c| c.is_ascii_alphabetic()).take(3).map(|c| c.to_ascii_uppercase()).collect();
    if base.is_empty() {
        base = "PRJ".into();
    }
    if !used.contains(&base) && base != "GEN" {
        return base;
    }
    let mut n = 2u64;
    loop {
        let candidate = format!("{base}{n}");
        if !used.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

pub fn check_limit(what: &str, text: &str, limit: usize) -> Result<(), String> {
    if text.chars().count() > limit {
        return Err(format!("{what} is at most {limit} characters"));
    }
    Ok(())
}

pub fn validate_options(options: &[String]) -> Result<(), String> {
    if options.len() > LIMIT_OPTIONS {
        return Err(format!("a question has at most {LIMIT_OPTIONS} options"));
    }
    for option in options {
        check_limit("an option", option, LIMIT_OPTION)?;
    }
    Ok(())
}

pub fn validate_checks(checks: &[Check]) -> Result<(), String> {
    if checks.len() > LIMIT_CHECKS {
        return Err(format!("Done when has at most {LIMIT_CHECKS} items"));
    }
    for check in checks {
        check_limit("a Done when item", &check.text, LIMIT_CHECK)?;
    }
    Ok(())
}

pub fn validate_ticket(ticket: &Ticket) -> Result<(), String> {
    check_limit("title", &ticket.title, LIMIT_TITLE)?;
    check_limit("Now", &ticket.now, LIMIT_NOW)?;
    check_limit("goal", &ticket.goal, LIMIT_GOAL)?;
    check_limit("the question", &ticket.question, LIMIT_QUESTION)?;
    validate_options(&ticket.options)?;
    validate_checks(&ticket.done_when)?;
    for entry in &ticket.log {
        check_limit("a log entry", &entry.text, LIMIT_LOG)?;
    }
    for decision in &ticket.decisions {
        check_limit("a decision", &decision.text, LIMIT_DECISION)?;
    }
    if !STATUSES.contains(&ticket.status.as_str()) {
        return Err("status must be todo, in_progress or done".into());
    }
    if !RUN_INS.contains(&ticket.run_in.as_str()) {
        return Err("run_in must be checkout or worktree".into());
    }
    if let Some(kind) = &ticket.needs_you
        && !NEEDS_KINDS.contains(&kind.as_str())
    {
        return Err("needs_you must be decision, review or blocked".into());
    }
    if ticket.images.len() > LIMIT_PICTURES {
        return Err(format!("a call has at most {LIMIT_PICTURES} pictures"));
    }
    Ok(())
}

/// Split `---` frontmatter from the body without trimming the body's sections.
pub fn split_frontmatter(text: &str) -> Result<(Map<String, Value>, String), String> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let missing = || "missing frontmatter (--- ... ---)".to_owned();
    let rest = text.strip_prefix("---\n").ok_or_else(missing)?;
    let end = rest.find("\n---").ok_or_else(missing)?;
    let after = &rest[end + 4..];
    let body = after.strip_prefix('\n').unwrap_or(after).to_owned();
    let meta = match yaml::safe_load(&rest[..end])? {
        Value::Object(map) => map,
        Value::Null => Map::new(),
        _ => return Err("frontmatter must be a mapping".into()),
    };
    Ok((meta, body))
}

fn timestamp(value: Option<&Value>, key: &str) -> Result<Option<f64>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_f64().map(Some).ok_or_else(|| format!("{key} must be a timestamp")),
        Some(Value::String(text)) => {
            let text = text.trim();
            if text.is_empty() {
                return Ok(None);
            }
            parse_iso(text).map(Some).ok_or_else(|| format!("{key} must be a timestamp"))
        }
        Some(_) => Err(format!("{key} must be a timestamp")),
    }
}

fn optional_string(meta: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match meta.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn sections(body: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut title: Option<String> = None;
    let mut lines: Vec<&str> = Vec::new();
    for line in body.lines() {
        if let Some(rest) = line.strip_prefix("## ") {
            if let Some(t) = title.take() {
                out.push((t, lines.join("\n")));
                lines.clear();
            } else if !lines.join("\n").trim().is_empty() {
                out.push((String::new(), lines.join("\n")));
                lines.clear();
            }
            title = Some(rest.trim().to_owned());
        } else {
            lines.push(line);
        }
    }
    if let Some(t) = title {
        out.push((t, lines.join("\n")));
    } else if !lines.join("\n").trim().is_empty() {
        out.push((String::new(), lines.join("\n")));
    }
    out
}

fn image_name(target: &str) -> Option<String> {
    let target = target.trim();
    let target = target.strip_prefix("files/").unwrap_or(target);
    let name = target.rsplit('/').next()?.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains('\\') {
        return None;
    }
    Some(name.to_owned())
}

/// Remove every `![alt](target)` image from `text`, returning the cleaned text and the image names.
fn take_images(text: &str) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut images = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if text[i..].starts_with("![")
            && let Some(mid) = text[i + 2..].find("](")
        {
            let mid_at = i + 2 + mid;
            if let Some(close) = text[mid_at + 2..].find(')') {
                let close_at = mid_at + 2 + close;
                if let Some(name) = image_name(&text[mid_at + 2..close_at]) {
                    images.push(name);
                }
                i = close_at + 1;
                continue;
            }
        }
        let ch = text[i..].chars().next().expect("char");
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, images)
}

fn parse_checks(body: &str) -> Result<Vec<Check>, String> {
    let mut out = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let rest = line.strip_prefix("- ").ok_or("a Done when line must start with - [ ] or - [x]")?;
        let (done, text) = if let Some(text) = rest.strip_prefix("[x]").or_else(|| rest.strip_prefix("[X]")) {
            (true, text)
        } else if let Some(text) = rest.strip_prefix("[ ]") {
            (false, text)
        } else {
            return Err("a Done when line must start with - [ ] or - [x]".into());
        };
        out.push(Check { text: text.trim().to_owned(), done });
    }
    Ok(out)
}

/// A numbered line, `1. Text`, as its number and text.
fn numbered(line: &str) -> Option<(usize, &str)> {
    let (n, rest) = line.trim().split_once('.')?;
    if n.is_empty() || !n.chars().all(|c| c.is_ascii_digit()) || !rest.starts_with(' ') {
        return None;
    }
    Some((n.parse().ok()?, rest.trim()))
}

/// Where the offered answers begin: the numbered lines at the very end, back to their `1.`. Numbered lines
/// before them belong to the question.
fn options_start(lines: &[String]) -> usize {
    let mut next = None;
    for (at, line) in lines.iter().enumerate().rev() {
        if line.is_empty() {
            continue;
        }
        match numbered(line) {
            Some((1, _)) if next.is_none_or(|n| n == 2) => return at,
            Some((n, _)) if n > 1 && next.is_none_or(|next| next == n + 1) => next = Some(n),
            _ => break,
        }
    }
    lines.len()
}

/// The question as written to the file. One that offers no answers but ends in a numbered list of its own has
/// that list escaped (`1\. Text`), so that reading does not take it for the answers.
fn render_question(question: &str, has_options: bool) -> String {
    let lines: Vec<String> = question.trim().lines().map(str::to_owned).collect();
    let start = if has_options { lines.len() } else { options_start(&lines) };
    let escape = |line: &String| if numbered(line).is_some() { line.replacen('.', "\\.", 1) } else { line.clone() };
    lines.iter().enumerate().map(|(i, l)| if i >= start { escape(l) } else { l.clone() }).collect::<Vec<_>>().join("\n")
}

fn unescape_numbered(line: String) -> String {
    match line.split_once("\\. ") {
        Some((n, rest)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => format!("{n}. {rest}"),
        _ => line,
    }
}

fn parse_needs_you(body: &str) -> (String, Vec<String>, Option<usize>, Vec<String>) {
    let mut question_lines: Vec<String> = Vec::new();
    let mut options: Vec<String> = Vec::new();
    let mut recommended = None;
    let mut images = Vec::new();
    for line in body.lines() {
        let (clean, line_images) = take_images(line);
        images.extend(line_images);
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            if !question_lines.last().is_some_and(|l| l.is_empty()) && !question_lines.is_empty() {
                question_lines.push(String::new());
            }
            continue;
        }
        question_lines.push(trimmed.to_owned());
    }
    for line in question_lines.split_off(options_start(&question_lines)) {
        let Some((_, mut text)) = numbered(&line) else { continue };
        if let Some(stripped) = text.strip_suffix("(recommended)") {
            text = stripped.trim_end();
            recommended = Some(options.len() + 1);
        }
        options.push(text.to_owned());
    }
    let mut question_lines: Vec<String> = question_lines.into_iter().map(unescape_numbered).collect();
    while question_lines.first().is_some_and(|l| l.is_empty()) {
        question_lines.remove(0);
    }
    while question_lines.last().is_some_and(|l| l.is_empty()) {
        question_lines.pop();
    }
    (question_lines.join("\n"), options, recommended, images)
}

fn parse_decisions(body: &str) -> Vec<Decision> {
    let mut out = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("- ") else { continue };
        let (date, text) = match rest.split_once(" · ") {
            Some((date, text)) => (date.trim().to_owned(), text.trim().to_owned()),
            None => (String::new(), rest.trim().to_owned()),
        };
        if !text.is_empty() || !date.is_empty() {
            out.push(Decision { date, text });
        }
    }
    out
}

fn parse_log(body: &str) -> Vec<LogEntry> {
    let mut out = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("- ") else { continue };
        let mut parts = rest.splitn(3, " · ");
        let time = parts.next().unwrap_or_default().trim().to_owned();
        let by = parts.next().unwrap_or("nexus").trim().to_owned();
        let text_part = parts.next().unwrap_or_default();
        let (clean, images) = take_images(text_part);
        let text = clean.trim().to_owned();
        if time.is_empty() && by.is_empty() && text.is_empty() {
            continue;
        }
        out.push(LogEntry { time, by, text, images });
    }
    out
}

/// One ticket from file text; the error is a one-line reason.
pub fn parse_text(text: &str, id: &str, path: &str) -> Result<Ticket, String> {
    check_id(id)?;
    if text.len() > MAX_FILE_BYTES {
        return Err("file is too large".into());
    }
    let (meta, body) = split_frontmatter(text)?;
    if let Some(file_id) = meta.get("id").and_then(Value::as_str) {
        if file_id != id {
            return Err(format!("frontmatter id {file_id} does not match the file name {id}"));
        }
    } else if meta.get("id").is_some_and(|v| !v.is_null()) {
        return Err("id must be a string".into());
    }
    let title = meta.get("title").and_then(Value::as_str).ok_or("a ticket needs a title")?.trim().to_owned();
    if title.is_empty() {
        return Err("a ticket needs a title".into());
    }
    let status = match meta.get("status") {
        None | Some(Value::Null) => "todo".to_owned(),
        Some(Value::String(text)) if STATUSES.contains(&text.as_str()) => text.clone(),
        Some(_) => return Err("status must be todo, in_progress or done".into()),
    };
    let needs_you = match meta.get("needs_you") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if NEEDS_KINDS.contains(&text.as_str()) => Some(text.clone()),
        Some(_) => return Err("needs_you must be decision, review or blocked".into()),
    };
    let project = optional_string(&meta, "project")?;
    let agent = optional_string(&meta, "agent")?;
    let model = optional_string(&meta, "model")?;
    let effort = optional_string(&meta, "effort")?;
    let plan = optional_string(&meta, "plan")?;
    let worktree = optional_string(&meta, "worktree")?;
    let branch = optional_string(&meta, "branch")?;
    let run_in = match meta.get("run_in") {
        None | Some(Value::Null) => DEFAULT_RUN_IN.to_owned(),
        Some(Value::String(text)) if RUN_INS.contains(&text.as_str()) => text.clone(),
        Some(_) => return Err("run_in must be checkout or worktree".into()),
    };
    let sessions = match meta.get("sessions") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            for item in items {
                out.push(item.as_str().ok_or("sessions must be a list of session ids")?.to_owned());
            }
            out
        }
        Some(_) => return Err("sessions must be a list of session ids".into()),
    };
    let asked = timestamp(meta.get("asked"), "asked")?;
    let created = timestamp(meta.get("created"), "created")?.unwrap_or(0.0);
    let updated = timestamp(meta.get("updated"), "updated")?.unwrap_or(0.0);
    let done_at = timestamp(meta.get("done_at"), "done_at")?;
    let archived = timestamp(meta.get("archived"), "archived")?;

    let mut ticket = Ticket {
        id: id.to_owned(),
        title,
        project,
        status,
        needs_you,
        asked,
        question: String::new(),
        options: Vec::new(),
        recommended: None,
        images: Vec::new(),
        agent,
        model,
        effort,
        run_in,
        plan,
        worktree,
        branch,
        sessions,
        created,
        updated,
        done_at,
        archived,
        goal: String::new(),
        done_when: Vec::new(),
        now: String::new(),
        decisions: Vec::new(),
        log: Vec::new(),
        other: Vec::new(),
        meta,
        path: path.to_owned(),
        revision: revision_of(text),
    };

    for (title, content) in sections(&body) {
        match title.as_str() {
            "Goal" => ticket.goal = content.trim().to_owned(),
            "Done when" => ticket.done_when = parse_checks(&content)?,
            "Now" => ticket.now = content.trim().to_owned(),
            "Needs you" => {
                let (question, options, recommended, images) = parse_needs_you(&content);
                ticket.question = question;
                ticket.options = options;
                ticket.recommended = recommended;
                ticket.images = images;
            }
            "Decisions" => ticket.decisions = parse_decisions(&content),
            "Log" => ticket.log = parse_log(&content),
            _ => ticket.other.push(OtherSection { title, body: content.trim_end_matches('\n').to_owned() }),
        }
    }
    validate_ticket(&ticket)?;
    Ok(ticket)
}

pub fn parse_file(path: &Path, id: &str) -> Result<Ticket, String> {
    use std::io::Read;
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut raw))
        .map_err(|e| e.to_string())?;
    if raw.len() > MAX_FILE_BYTES {
        return Err("file is too large".into());
    }
    let text = String::from_utf8(raw).map_err(|e| format!("invalid UTF-8: {e}"))?;
    let mut ticket = parse_text(&text, id, &path.to_string_lossy())?;
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_secs_f64());
    if !ticket.meta.contains_key("created") || ticket.meta.get("created").is_none_or(Value::is_null) {
        ticket.created = mtime;
    }
    if !ticket.meta.contains_key("updated") || ticket.meta.get("updated").is_none_or(Value::is_null) {
        ticket.updated = mtime;
    }
    if ticket.asked.is_none() && ticket.needs_you.is_some() {
        ticket.asked = Some(ticket.updated);
    }
    Ok(ticket)
}

fn yaml_plain_ok(text: &str) -> bool {
    if text.is_empty() || text.trim() != text {
        return false;
    }
    if text.chars().any(|c| c.is_control() || c == '\n' || c == '\t') {
        return false;
    }
    if text.contains(": ")
        || text.contains(" #")
        || text.contains(" #")
        || text.starts_with([
            '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`',
        ])
    {
        return false;
    }
    if text.ends_with(':') {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    if matches!(lower.as_str(), "null" | "true" | "false" | "yes" | "no" | "on" | "off" | "~" | "y" | "n") {
        return false;
    }
    if text.parse::<f64>().is_ok() {
        return false;
    }
    true
}

fn yaml_string(text: &str) -> String {
    if yaml_plain_ok(text) {
        text.to_owned()
    } else {
        serde_json::to_string(text).unwrap_or_else(|_| format!("{text:?}"))
    }
}

fn yaml_key(key: &str) -> String {
    if !key.is_empty()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !key.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        key.to_owned()
    } else {
        serde_json::to_string(key).unwrap_or_else(|_| format!("{key:?}"))
    }
}

fn yaml_inline(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(text) => yaml_string(text),
        Value::Array(items) => format!("[{}]", items.iter().map(yaml_inline).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter().map(|(k, v)| format!("{}: {}", yaml_key(k), yaml_inline(v))).collect::<Vec<_>>().join(", ")
        ),
    }
}

fn yaml_value(value: &Value) -> String {
    match value {
        Value::Number(n) if n.as_f64().is_some() && !n.is_i64() && !n.is_u64() => n.to_string(),
        other => yaml_inline(other),
    }
}

fn iso_or_null(value: f64) -> Value {
    if value > 0.0 { Value::String(local_iso(value, true)) } else { Value::Null }
}

fn render_section(name: &str, body: &str) -> String {
    if body.trim().is_empty() { format!("## {name}\n") } else { format!("## {name}\n{}\n", body.trim_end()) }
}

fn render_images(id: &str, images: &[String]) -> String {
    images.iter().map(|name| format!("![](files/{id}/{name})")).collect::<Vec<_>>().join("\n")
}

/// The whole file from a ticket, keeping unknown frontmatter keys and unknown sections.
pub fn render(ticket: &Ticket) -> String {
    let mut meta: Vec<(String, String)> = Vec::new();
    let push = |meta: &mut Vec<(String, String)>, key: &str, value: Value| {
        meta.push((key.to_owned(), yaml_value(&value)));
    };
    push(&mut meta, "id", Value::String(ticket.id.clone()));
    push(&mut meta, "title", Value::String(ticket.title.clone()));
    push(&mut meta, "project", ticket.project.clone().map_or(Value::Null, Value::String));
    push(&mut meta, "status", Value::String(ticket.status.clone()));
    if let Some(kind) = &ticket.needs_you {
        push(&mut meta, "needs_you", Value::String(kind.clone()));
    }
    if ticket.asked.is_some() {
        push(&mut meta, "asked", iso_or_null(ticket.asked.unwrap_or(0.0)));
    }
    if let Some(agent) = &ticket.agent {
        push(&mut meta, "agent", Value::String(agent.clone()));
    }
    if let Some(model) = &ticket.model {
        push(&mut meta, "model", Value::String(model.clone()));
    }
    if let Some(effort) = &ticket.effort {
        push(&mut meta, "effort", Value::String(effort.clone()));
    }
    push(&mut meta, "run_in", Value::String(ticket.run_in.clone()));
    if let Some(plan) = &ticket.plan {
        push(&mut meta, "plan", Value::String(plan.clone()));
    }
    if let Some(worktree) = &ticket.worktree {
        push(&mut meta, "worktree", Value::String(worktree.clone()));
    }
    if let Some(branch) = &ticket.branch {
        push(&mut meta, "branch", Value::String(branch.clone()));
    }
    push(&mut meta, "sessions", Value::Array(ticket.sessions.iter().cloned().map(Value::String).collect()));
    push(&mut meta, "created", iso_or_null(ticket.created));
    push(&mut meta, "updated", iso_or_null(ticket.updated));
    if let Some(done_at) = ticket.done_at {
        push(&mut meta, "done_at", iso_or_null(done_at));
    }
    if let Some(archived) = ticket.archived {
        push(&mut meta, "archived", iso_or_null(archived));
    }
    for (key, value) in &ticket.meta {
        if !is_known_key(key) {
            meta.push((key.clone(), yaml_value(value)));
        }
    }
    let mut out = String::from("---\n");
    for (key, value) in meta {
        out.push_str(&format!("{}: {value}\n", yaml_key(&key)));
    }
    out.push_str("---\n");
    out.push_str(&render_section("Goal", &ticket.goal));
    let checks = ticket
        .done_when
        .iter()
        .map(|c| format!("- [{}] {}", if c.done { "x" } else { " " }, c.text))
        .collect::<Vec<_>>()
        .join("\n");
    out.push_str(&render_section("Done when", &checks));
    out.push_str(&render_section("Now", &ticket.now));
    if let Some(kind) = &ticket.needs_you {
        let _ = kind;
        let mut parts = Vec::new();
        if !ticket.question.trim().is_empty() {
            parts.push(render_question(&ticket.question, !ticket.options.is_empty()));
        }
        if !ticket.options.is_empty() {
            let options = ticket
                .options
                .iter()
                .enumerate()
                .map(|(i, text)| {
                    let mark = if ticket.recommended == Some(i + 1) { " (recommended)" } else { "" };
                    // One line each: a second line would end the run of answers.
                    format!("{}. {}{mark}", i + 1, text.split_whitespace().collect::<Vec<_>>().join(" "))
                })
                .collect::<Vec<_>>()
                .join("\n");
            parts.push(options);
        }
        if !ticket.images.is_empty() {
            parts.push(render_images(&ticket.id, &ticket.images));
        }
        out.push_str(&render_section("Needs you", &parts.join("\n\n")));
    }
    let decisions = ticket
        .decisions
        .iter()
        .map(|d| if d.date.is_empty() { format!("- {}", d.text) } else { format!("- {} · {}", d.date, d.text) })
        .collect::<Vec<_>>()
        .join("\n");
    out.push_str(&render_section("Decisions", &decisions));
    let log = ticket
        .log
        .iter()
        .map(|entry| {
            let mut line = format!("- {} · {} · {}", entry.time, entry.by, entry.text);
            if !entry.images.is_empty() {
                let images = entry
                    .images
                    .iter()
                    .map(|name| format!("![](files/{}/{name})", ticket.id))
                    .collect::<Vec<_>>()
                    .join(" ");
                if line.ends_with(' ') {
                    line.push_str(&images);
                } else {
                    line.push(' ');
                    line.push_str(&images);
                }
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n");
    out.push_str(&render_section("Log", &log));
    for section in &ticket.other {
        if section.title.is_empty() {
            out.push_str(&format!("{}\n", section.body.trim_end()));
        } else {
            out.push_str(&format!("\n## {}\n", section.title));
            if !section.body.trim().is_empty() {
                out.push_str(&format!("{}\n", section.body.trim_end()));
            }
        }
    }
    out
}

/// Pictures live in `tickets/files/<ID>/`; only a plain file name inside that folder is accepted.
pub fn safe_picture_name(name: &str) -> Result<&str, String> {
    let bad = || "a picture name is a single file name in the ticket's folder".to_owned();
    if name.is_empty() || name == "." || name == ".." || name.starts_with('/') || name.contains(['/', '\\', '\0']) {
        return Err(bad());
    }
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(name),
        _ => Err(bad()),
    }
}

pub fn picture_path(root: &Path, id: &str, name: &str) -> Result<std::path::PathBuf, String> {
    check_id(id)?;
    let name = safe_picture_name(name)?;
    Ok(files_dir(root, id).join(name))
}

pub fn check_picture_size(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > LIMIT_PICTURE_BYTES {
        return Err(format!("a picture is at most 10 MB ({LIMIT_PICTURE_BYTES} bytes)"));
    }
    Ok(())
}

/// Type by content: PNG, JPEG, GIF or WebP, with its file extension.
pub fn picture_extension(bytes: &[u8]) -> Result<&'static str, String> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Ok("png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Ok("jpg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Ok("gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Ok("webp")
    } else {
        Err("a picture must be PNG, JPEG, GIF or WebP".into())
    }
}

pub fn picture_mime(name: &str) -> &'static str {
    match Path::new(name).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => "application/octet-stream",
    }
}

/// A picture's base name without directories and with the extension matching its content.
pub fn picture_file_name(name: &str, bytes: &[u8]) -> Result<String, String> {
    check_picture_size(bytes)?;
    let ext = picture_extension(bytes)?;
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    let base = base.rsplit_once('.').map_or(base, |(stem, _)| stem).trim();
    let stem: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' '))
        .collect::<String>()
        .trim_matches('.')
        .trim()
        .to_owned();
    let stem = if stem.is_empty() { "image".to_owned() } else { stem };
    Ok(format!("{stem}.{ext}"))
}

pub fn unique_name(existing: &HashSet<String>, name: &str) -> String {
    if !existing.contains(name) {
        return name.to_owned();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) => (stem, format!(".{ext}")),
        None => (name, String::new()),
    };
    let mut n = 2u64;
    loop {
        let candidate = format!("{stem}-{n}{ext}");
        if !existing.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}
