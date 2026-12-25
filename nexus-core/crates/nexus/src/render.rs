//! Rendering the daemon's event stream for the terminal (`cli.Renderer`).

use std::fs::File;
use std::io::Write;
use std::sync::Mutex;

use serde_json::Value;

pub const DISPLAY_RESULT_LINES: usize = 40;
pub const WIRE_TYPES: [&str; 3] = ["wire_request", "wire_response", "wire_event"];

pub const DIM: &str = "\x1b[2m";
pub const BOLD: &str = "\x1b[1m";
pub const CYAN: &str = "\x1b[36m";
pub const GREEN: &str = "\x1b[32m";
pub const YELLOW: &str = "\x1b[33m";
pub const RED: &str = "\x1b[31m";
pub const RESET: &str = "\x1b[0m";

pub struct Renderer {
    pub wire: bool,
    pub wire_file: Mutex<Option<File>>,
    mode: Mutex<String>,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn shown(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

fn field(value: &Value, key: &str) -> String {
    value.get(key).map(shown).unwrap_or_else(|| "None".into())
}

impl Renderer {
    pub fn new(wire: bool, wire_file: Option<File>) -> Self {
        Renderer {
            wire,
            wire_file: Mutex::new(wire_file),
            mode: Mutex::new(String::new()),
        }
    }

    pub fn print(&self, line: &str) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }

    pub fn print_end(&self, line: &str, end: &str) {
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "{line}{end}");
        let _ = out.flush();
    }

    pub fn brk(&self) {
        let mode = {
            let mut guard = self.mode.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_empty() {
                None
            } else {
                *guard = String::new();
                Some(())
            }
        };
        if mode.is_some() {
            self.print(RESET);
        }
    }

    pub fn event(&self, event: &Value) {
        let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
        let empty = Value::Object(Default::default());
        let data = event.get("data").filter(|d| d.is_object()).unwrap_or(&empty);
        if WIRE_TYPES.contains(&kind) {
            let mut guard = self.wire_file.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(file) = guard.as_mut() {
                let line = nx_base::json::py_dumps(data, &nx_base::json::PyOptions::default());
                let _ = writeln!(file, "{line}");
                let _ = file.flush();
            }
        }
        match kind {
            "wire_request" => {
                if self.wire {
                    self.brk();
                    self.print(&format!(
                        "{CYAN}→ {} {}{RESET}",
                        text(data, "method"),
                        text(data, "url")
                    ));
                    if let Some(Value::Object(headers)) = data.get("headers") {
                        for (key, value) in headers {
                            self.print(&format!("{CYAN}  {key}: {}{RESET}", shown(value)));
                        }
                    }
                    let body = data.get("body").cloned().unwrap_or(Value::Null);
                    self.print(&format!(
                        "{CYAN}{}{RESET}",
                        nx_base::json::py_dumps(&body, &nx_base::json::PyOptions::default().indented(2))
                    ));
                }
            }
            "wire_response" => {
                if self.wire {
                    self.print(&format!("{CYAN}← HTTP {}{RESET}", field(data, "status")));
                }
            }
            "wire_event" => {
                if self.wire {
                    self.brk();
                    let inner = data.get("data").cloned().unwrap_or(Value::Null);
                    self.print(&format!(
                        "{CYAN}← {} {}{RESET}",
                        text(data, "name"),
                        nx_base::json::py_dumps(&inner, &nx_base::json::PyOptions::compact())
                    ));
                }
            }
            "reasoning_delta" => {
                if self.wire {
                    return;
                }
                {
                    let mode = self.mode.lock().unwrap_or_else(|e| e.into_inner());
                    if *mode != "reasoning" {
                        drop(mode);
                        self.brk();
                        self.print_end(&format!("{DIM}thinking: "), "");
                        *self.mode.lock().unwrap_or_else(|e| e.into_inner()) = "reasoning".into();
                    }
                }
                self.print_end(text(data, "text"), "");
            }
            "text_delta" => {
                if self.wire {
                    return;
                }
                {
                    let mode = self.mode.lock().unwrap_or_else(|e| e.into_inner());
                    if *mode != "text" {
                        drop(mode);
                        self.brk();
                        *self.mode.lock().unwrap_or_else(|e| e.into_inner()) = "text".into();
                    }
                }
                self.print_end(text(data, "text"), "");
            }
            "usage" => {
                self.brk();
                self.print(&format!(
                    "{DIM}tokens  in {} (cached {}) · out {} (reasoning {}){RESET}",
                    field(data, "input_tokens"),
                    field(data, "cached_input_tokens"),
                    field(data, "output_tokens"),
                    field(data, "reasoning_tokens")
                ));
            }
            "done" => {
                let stop = text(data, "stop");
                if stop != "end_turn" && stop != "tool_calls" {
                    let detail = data.get("detail").and_then(Value::as_str).unwrap_or("");
                    self.print(&format!("{YELLOW}stopped: {stop} {detail}{RESET}"));
                }
            }
            "step_start" => {
                let step = data.get("step").and_then(Value::as_i64).unwrap_or(0);
                if step > 1 {
                    self.print(&format!("{DIM}— step {step} —{RESET}"));
                }
            }
            "tool_start" => {
                self.brk();
                let call = data.get("call").cloned().unwrap_or(Value::Null);
                self.print(&format!(
                    "{BOLD}▸ {}{RESET} {DIM}{}{RESET}",
                    text(&call, "name"),
                    text(&call, "id")
                ));
                let args = data.get("args");
                if args.is_none_or(Value::is_null) {
                    self.print(&format!(
                        "  {RED}invalid JSON arguments:{RESET} {}",
                        field(&call, "arguments")
                    ));
                }
                if let Some(Value::Object(map)) = args {
                    for (key, value) in map {
                        let rendered = match value {
                            Value::String(s) => s.clone(),
                            other => nx_base::json::py_dumps(other, &nx_base::json::PyOptions::default()),
                        };
                        let lines: Vec<&str> = rendered.split('\n').collect();
                        self.print(&format!("  {DIM}{key}:{RESET} {}", lines.first().copied().unwrap_or("")));
                        for line in lines.iter().skip(1) {
                            self.print(&format!("    {line}"));
                        }
                    }
                }
            }
            "tool_end" => {
                let result = data.get("result").cloned().unwrap_or(Value::Null);
                let output = text(&result, "output");
                let lines: Vec<&str> = output.split('\n').collect();
                let label = if result.get("is_error").and_then(Value::as_bool).unwrap_or(false) {
                    format!("{RED}error{RESET}")
                } else {
                    "result".into()
                };
                self.print(&format!(
                    "  ↳ {label} {DIM}({} lines, {} chars){RESET}",
                    lines.len(),
                    output.chars().count()
                ));
                for line in lines.iter().take(DISPLAY_RESULT_LINES) {
                    self.print(&format!("    {DIM}{line}{RESET}"));
                }
                if lines.len() > DISPLAY_RESULT_LINES {
                    self.print(&format!(
                        "    {YELLOW}[display clipped: {} more lines sent to the model]{RESET}",
                        lines.len() - DISPLAY_RESULT_LINES
                    ));
                }
            }
            "turn_end" => {
                self.brk();
                if text(data, "stop") == "max_steps" {
                    self.print(&format!(
                        "{YELLOW}stopped after {} steps (limit){RESET}",
                        field(data, "steps")
                    ));
                }
            }
            "session.status"
                if data.get("status").and_then(Value::as_str) == Some("busy")
                    && data.get("origin").and_then(Value::as_str) == Some("continuation") =>
            {
                self.brk();
                let predecessor = data
                    .get("continuation")
                    .and_then(|c| c.get("predecessor"))
                    .cloned()
                    .unwrap_or(Value::Null);
                if let Some(turn_id) = predecessor.get("turn_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    let mut where_ = format!("turn {turn_id}");
                    if let Some(request_id) =
                        predecessor.get("request_id").and_then(Value::as_str).filter(|s| !s.is_empty())
                    {
                        where_.push_str(&format!(" · request {request_id}"));
                    }
                    if let Some(status) = predecessor.get("status").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        where_.push_str(&format!(" · {status}"));
                    }
                    self.print(&format!("{CYAN}⌁ manual continuation of {where_}{RESET}"));
                } else {
                    self.print(&format!("{CYAN}⌁ manual continuation; no durable preceding turn to link{RESET}"));
                }
                let calls = data
                    .get("reconciled")
                    .and_then(|r| r.get("calls"))
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0);
                if calls > 0 {
                    self.print(&format!(
                        "{YELLOW}  reconciled {calls} unresolved tool call(s) before sending{RESET}"
                    ));
                }
            }
            "session.error" => {
                self.brk();
                self.print(&format!("{RED}{}{RESET}", text(data, "message")));
                if let Some(body) = data.get("body").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    self.print(&format!("{DIM}{body}{RESET}"));
                }
            }
            "retry_scheduled" => {
                self.brk();
                let status = match data.get("status").filter(|v| !v.is_null()) {
                    Some(v) => format!(" · HTTP {}", shown(v)),
                    None => String::new(),
                };
                let reason = text(data, "reason").chars().take(200).collect::<String>();
                let delay = data.get("delay").and_then(Value::as_f64).unwrap_or(0.0);
                self.print(&format!(
                    "{YELLOW}provider retry {}/{} in {delay:.1}s{status}: {reason}{RESET}",
                    field(data, "next_attempt"),
                    field(data, "max_attempts")
                ));
            }
            "retry_started" => {
                self.brk();
                self.print(&format!("{CYAN}provider retry {} starting{RESET}", field(data, "attempt")));
            }
            "retry_exhausted" => {
                self.brk();
                let reason = text(data, "reason").chars().take(200).collect::<String>();
                self.print(&format!(
                    "{RED}provider retries exhausted after {} attempt(s): {reason}{RESET}",
                    field(data, "attempts")
                ));
            }
            "question.replied" => {
                self.brk();
                if data.get("outcome").and_then(Value::as_str) == Some("answered") {
                    self.print(&format!("{DIM}question answered{RESET}"));
                } else {
                    let reason = data.get("reason").and_then(Value::as_str).unwrap_or("no answer");
                    self.print(&format!("{YELLOW}question cancelled: {reason}{RESET}"));
                }
            }
            "session.workspace_tools" => {
                self.brk();
                self.print(&format!("{CYAN}⌂ workspace control tools activated{RESET}"));
            }
            "session.message_tool" => {
                self.brk();
                self.print(&format!("{CYAN}✉ message_session exposed{RESET}"));
            }
            "session.directory_changed" => {
                self.brk();
                let branch = data
                    .get("branch")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|b| format!(" · branch {b}"))
                    .unwrap_or_default();
                self.print(&format!(
                    "{CYAN}⌂ directory {} → {}{branch}{RESET}",
                    text(data, "from"),
                    text(data, "to")
                ));
            }
            "worktree.created" | "worktree.deleted" => {
                self.brk();
                let verb = if kind == "worktree.created" { "created" } else { "deleted" };
                let branch = data
                    .get("branch")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|b| format!(" on branch {b}"))
                    .unwrap_or_default();
                self.print(&format!(
                    "{CYAN}⌂ worktree {verb} {}{branch} (session directory unchanged){RESET}",
                    text(data, "path")
                ));
            }
            "bus.overflow" => {
                self.brk();
                let where_ = match data.get("dropped_after").filter(|v| !v.is_null()) {
                    Some(after) => format!(" after event {}", shown(after)),
                    None => String::new(),
                };
                self.print(&format!(
                    "{RED}event stream overflowed{where_}; reconnect from the last applied cursor to catch up{RESET}"
                ));
            }
            _ => {}
        }
    }
}
