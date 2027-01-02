//! The `ticket` control tool (plans/102-tickets.md): list, read the brief, create, take, update and ask.
//!
//! It changes only ticket files and starts no agent, so it never waits for approval. `id` defaults to the
//! session's current ticket; `update` validates every field and picture before writing anything.

use std::path::Path;

use nx_base::time::local_strftime;
use nx_types::{CoreError, Session, ToolError, ToolSpec};
use serde_json::{Map, Value, json};

use super::files::{self, Decision, LogEntry};
use super::service::{self, TicketService};

pub const NAME: &str = "ticket";
pub const ACTIONS: [&str; 6] = ["list", "get", "create", "take", "update", "ask"];

const DESCRIPTION: &str = "These are Nexus's own tickets (the user's board in Nexus), not Jira, Linear or GitHub \
ones. Tickets are for work that spans sessions or needs the user's decision; an ordinary chat or a small fix gets \
none. `list` (status?, scope? project|global|all), `get` (id?), `create` (title, goal, done_when?, \
scope?), `take` (id: link this session, move to In progress), `update` (now?, log?, decision?, done_when?, check?, \
images?, plan?), `ask` (kind, question, options?, recommended?, images?). `id` defaults to this session's ticket. \
Only the user moves a ticket to Done: ask for a review instead. Keep Now and the log short and current; ask through \
the ticket and end the turn.";

pub fn definition() -> ToolSpec {
    ToolSpec {
        name: NAME.into(),
        description: DESCRIPTION.into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ACTIONS},
                "id": {"type": "string", "description": "Ticket id; defaults to this session's ticket"},
                "status": {"type": "string", "enum": ["todo", "in_progress", "done"],
                           "description": "list: filter by status; update: new status (done is refused)"},
                "scope": {"type": "string", "enum": ["project", "global", "all"],
                          "description": "list: project (default), global or all; create: project (default) or global"},
                "title": {"type": "string", "description": "create: ticket title"},
                "goal": {"type": "string", "description": "create: what the user asked for"},
                "done_when": {"type": "array", "items": {"type": "string"},
                              "description": "Checklist items, in order"},
                "now": {"type": "string", "description": "update: where it stands and the next step"},
                "log": {"type": "string", "description": "update: append one log entry"},
                "decision": {"type": "string", "description": "update: append one decision"},
                "check": {"type": "array", "items": {"type": "integer"},
                          "description": "update: 1-based checklist item numbers to mark done"},
                "images": {"type": "array", "items": {"type": "string"},
                           "description": "Picture paths, relative to the session directory or absolute"},
                "plan": {"type": "string", "description": "update: plan file path; empty clears it"},
                "kind": {"type": "string", "enum": ["decision", "review", "blocked"],
                         "description": "ask: why the ticket needs the user"},
                "question": {"type": "string", "description": "ask: the question for the user"},
                "options": {"type": "array", "items": {"type": "string"}, "description": "ask: the choices"},
                "recommended": {"type": "integer", "description": "ask: 1-based recommended option"},
            },
            "required": ["action"],
            "additionalProperties": false,
        }),
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn heading(detail: &Value) -> String {
    format!("{} [{}]: {}", text(&detail["id"]), text(&detail["status"]), text(&detail["title"]))
}

fn ticket_line(detail: &Value) -> String {
    if let Some(error) = detail["error"].as_str().filter(|e| !e.is_empty()) {
        return format!("- {} [error] {}", text(&detail["id"]), one_line(error));
    }
    let needs = detail["needs_you"]
        .get("kind")
        .and_then(Value::as_str)
        .map(|kind| format!(" · needs you: {kind}"))
        .unwrap_or_default();
    format!("- {} [{}]{needs}: {}", text(&detail["id"]), text(&detail["status"]), text(&detail["title"]))
}

/// The brief: a ticket with its last 20 log entries, path, sessions and the rules to follow.
pub fn render_brief(detail: &Value) -> String {
    render_brief_with_note(detail, None)
}

/// The brief with an optional note for a new session, such as a recorded worktree that is gone.
pub fn render_brief_with_note(detail: &Value, note: Option<&str>) -> String {
    let mut out = format!("# {}: {}\n", text(&detail["id"]), text(&detail["title"]));
    if let Some(error) = detail["error"].as_str().filter(|e| !e.is_empty()) {
        out.push_str(&format!("Error: {error}\n"));
    }
    let archived = if detail["archived"].is_null() { "" } else { " (archived by the user)" };
    out.push_str(&format!("Status: {}{archived}\n", text(&detail["status"])));
    if let Some(project) = detail["project_name"].as_str().filter(|p| !p.is_empty()) {
        out.push_str(&format!("Project: {project}\n"));
    }
    if !detail["now"].as_str().unwrap_or_default().trim().is_empty() {
        out.push_str(&format!("\nNow:\n{}\n", detail["now"].as_str().unwrap_or_default()));
    }
    if let Some(items) = detail["done_when"].as_array().filter(|items| !items.is_empty()) {
        let done = detail["checks"]["done"].as_u64().unwrap_or(0);
        out.push_str(&format!("\nDone when ({done}/{}):\n", items.len()));
        for item in items {
            let mark = if item["done"] == true { "x" } else { " " };
            out.push_str(&format!("- [{mark}] {}\n", text(&item["text"])));
        }
    }
    if !detail["goal"].as_str().unwrap_or_default().trim().is_empty() {
        out.push_str(&format!("\nGoal:\n{}\n", detail["goal"].as_str().unwrap_or_default()));
    }
    let needs = &detail["needs_you"];
    if needs.is_object() {
        let kind = text(&needs["kind"]);
        out.push_str(&format!("\nNeeds you ({kind}):\n{}\n", text(&needs["question"])));
        if let Some(options) = needs["options"].as_array().filter(|o| !o.is_empty()) {
            let recommended = needs["recommended"].as_u64();
            for (index, option) in options.iter().enumerate() {
                let mark = if recommended == Some(index as u64 + 1) { " (recommended)" } else { "" };
                out.push_str(&format!("{}. {}{mark}\n", index + 1, text(option)));
            }
        }
        let images: Vec<&str> = needs["images"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !images.is_empty() {
            out.push_str(&format!("Images: {}\n", images.join(", ")));
        }
    }
    if let Some(plan) = detail["plan"].as_str().filter(|p| !p.is_empty()) {
        out.push_str(&format!("Plan: {plan}\n"));
    }
    let worktree = detail["worktree"].as_str().filter(|w| !w.is_empty());
    let branch = detail["branch"].as_str().filter(|b| !b.is_empty());
    if worktree.is_some() || branch.is_some() {
        if let Some(worktree) = worktree {
            out.push_str(&format!("Worktree: {worktree}\n"));
        }
        if let Some(branch) = branch {
            out.push_str(&format!("Branch: {branch}\n"));
        }
    }
    if let Some(note) = note.filter(|note| !note.trim().is_empty()) {
        out.push_str(&format!("Note: {}\n", note.trim()));
    }
    if let Some(sessions) = detail["sessions"].as_array().filter(|s| !s.is_empty()) {
        let ids: Vec<&str> = sessions.iter().filter_map(|s| s["id"].as_str()).collect();
        out.push_str(&format!("Sessions: {}\n", ids.join(", ")));
    }
    if let Some(decisions) = detail["decisions"].as_array().filter(|d| !d.is_empty()) {
        out.push_str("\nDecisions:\n");
        for decision in decisions {
            let date = decision["date"].as_str().unwrap_or_default();
            let body = decision["text"].as_str().unwrap_or_default();
            if date.is_empty() {
                out.push_str(&format!("- {body}\n"));
            } else {
                out.push_str(&format!("- {date} · {body}\n"));
            }
        }
    }
    let log = detail["log"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if !log.is_empty() {
        let start = log.len().saturating_sub(20);
        let shown = &log[start..];
        out.push_str(&format!("\nLog (last {} of {}):\n", shown.len(), log.len()));
        for entry in shown {
            out.push_str(&format!("- {} · {} · {}", text(&entry["time"]), text(&entry["by"]), text(&entry["text"])));
            let images: Vec<&str> =
                entry["images"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            if !images.is_empty() {
                out.push_str(&format!(" [images: {}]", images.join(", ")));
            }
            out.push('\n');
        }
    } else {
        out.push_str("\nLog: none\n");
    }
    if let Some(other) = detail["other"].as_str().filter(|o| !o.trim().is_empty()) {
        out.push_str(&format!("\nOther:\n{}\n", other.trim_end()));
    }
    out.push_str(&format!("\nFile: {}\n", text(&detail["path"])));
    out.push_str(
        "\nRules:\n- Keep Now and the log short and current.\n- Ask through the ticket with `ticket` and end \
        the turn.\n- Ask for a review when done; only the user moves a ticket to Done.\n",
    );
    out
}

/// `get`'s brief for one ticket.
pub fn brief(service: &TicketService, id: &str) -> Result<String, CoreError> {
    let detail = service.detail(id)?;
    Ok(render_brief(&detail))
}

fn fail(error: CoreError) -> ToolError {
    ToolError::new(error.message().trim_matches(['\'', '"']).to_owned())
}

fn resolve_id(service: &TicketService, session: &Session, args: &Value) -> Result<String, ToolError> {
    match &args["id"] {
        Value::String(id) if !id.trim().is_empty() => Ok(id.trim().to_owned()),
        Value::Null => service
            .ticket_for_session(&session.id)
            .and_then(|ticket| ticket["id"].as_str().map(str::to_owned))
            .ok_or_else(|| ToolError::new("no ticket id given and this session has no ticket; take a ticket first")),
        Value::String(_) => Err(ToolError::new("id must not be empty")),
        _ => Err(ToolError::new("id must be a string")),
    }
}

fn read_images(directory: &str, args: &Value) -> Result<Vec<(String, Vec<u8>)>, CoreError> {
    let images = match args.get("images") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(CoreError::Invalid("images must be a list of paths".into())),
    };
    if images.len() > files::LIMIT_PICTURES {
        return Err(CoreError::Invalid(format!("a call has at most {} pictures", files::LIMIT_PICTURES)));
    }
    let mut out = Vec::new();
    for item in images {
        let path_text = item
            .as_str()
            .filter(|p| !p.trim().is_empty())
            .ok_or_else(|| CoreError::Invalid("an image path must be a non-empty string".into()))?;
        let path = {
            let path = Path::new(path_text);
            if path.is_absolute() { path.to_path_buf() } else { Path::new(directory).join(path) }
        };
        let meta = std::fs::metadata(&path)
            .map_err(|e| CoreError::Invalid(format!("cannot read picture {path_text}: {e}")))?;
        if !meta.is_file() {
            return Err(CoreError::Invalid(format!("picture {path_text} is not a regular file")));
        }
        if meta.len() as usize > files::LIMIT_PICTURE_BYTES {
            return Err(CoreError::Invalid(format!(
                "a picture is at most 10 MB ({} bytes)",
                files::LIMIT_PICTURE_BYTES
            )));
        }
        let bytes =
            std::fs::read(&path).map_err(|e| CoreError::Invalid(format!("cannot read picture {path_text}: {e}")))?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "image".into());
        files::picture_file_name(&name, &bytes).map_err(CoreError::Invalid)?;
        out.push((name, bytes));
    }
    Ok(out)
}

fn list_sync(service: &TicketService, session: &Session, args: &Value) -> Result<String, CoreError> {
    let status = match &args["status"] {
        Value::Null => None,
        Value::String(status) if status.is_empty() => None,
        Value::String(status) if files::STATUSES.contains(&status.as_str()) => Some(status.clone()),
        _ => return Err(CoreError::Invalid("status must be todo, in_progress or done".into())),
    };
    let scope = match &args["scope"] {
        Value::Null => "project",
        Value::String(scope) if scope.is_empty() => "project",
        Value::String(scope) if matches!(scope.as_str(), "project" | "global" | "all") => scope.as_str(),
        _ => return Err(CoreError::Invalid("scope must be project, global or all".into())),
    };
    let project = match scope {
        "project" => Some(session.project_id.as_str()),
        "global" => Some("global"),
        _ => None,
    };
    let mut rows = service.listing(project)?;
    // The user put these away.
    rows.retain(|row| row["archived"].is_null());
    if status.is_some() {
        rows.retain(|row| row["status"].as_str() == status.as_deref());
    }
    if rows.is_empty() {
        return Ok("No tickets.".into());
    }
    Ok(rows.iter().map(ticket_line).collect::<Vec<_>>().join("\n"))
}

fn create_sync(service: &TicketService, session: &Session, args: &Value) -> Result<String, CoreError> {
    let title = args["title"]
        .as_str()
        .filter(|title| !title.trim().is_empty())
        .ok_or_else(|| CoreError::Invalid("title is required".into()))?;
    let goal = args["goal"]
        .as_str()
        .filter(|goal| !goal.trim().is_empty())
        .ok_or_else(|| CoreError::Invalid("goal is required".into()))?;
    let scope = match &args["scope"] {
        Value::Null => "project",
        Value::String(scope) if scope.is_empty() => "project",
        Value::String(scope) if matches!(scope.as_str(), "project" | "global") => scope.as_str(),
        _ => return Err(CoreError::Invalid("scope must be project or global".into())),
    };
    let mut body = Map::new();
    body.insert("title".into(), title.into());
    body.insert("goal".into(), goal.into());
    body.insert("project".into(), if scope == "project" { json!(session.project_id) } else { Value::Null });
    if let Some(done_when) = args.get("done_when").filter(|value| !value.is_null()) {
        body.insert("done_when".into(), done_when.clone());
    }
    let detail = service.create(&Value::Object(body))?;
    Ok(format!(
        "Created {} [{}]: {}\nFile: {}",
        text(&detail["id"]),
        text(&detail["status"]),
        text(&detail["title"]),
        text(&detail["path"])
    ))
}

fn update_sync(service: &TicketService, session: &Session, args: &Value) -> Result<String, CoreError> {
    let id = resolve_id(service, session, args).map_err(|e| CoreError::Invalid(e.0))?;
    let map = args.as_object().ok_or_else(|| CoreError::Invalid("arguments must be a JSON object".into()))?;
    let fields = ["now", "log", "decision", "done_when", "check", "images", "plan", "status"];
    if !fields.iter().any(|key| map.contains_key(*key)) {
        return Err(CoreError::Invalid(
            "update needs at least one of: now, log, decision, done_when, check, images, plan".into(),
        ));
    }
    let optional_text = |key: &str| -> Result<Option<String>, CoreError> {
        match map.get(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(CoreError::Invalid(format!("{key} must be a string"))),
        }
    };
    let status = match map.get("status") {
        None => None,
        Some(Value::String(status)) if status == "done" => {
            return Err(CoreError::Invalid("only the user moves a ticket to Done; ask for a review instead".into()));
        }
        Some(Value::String(status)) if matches!(status.as_str(), "todo" | "in_progress") => Some(status.clone()),
        Some(_) => return Err(CoreError::Invalid("status must be todo, in_progress or done".into())),
    };
    let now = optional_text("now")?;
    let log = optional_text("log")?;
    let decision = optional_text("decision")?;
    let done_when = match map.get("done_when") {
        None | Some(Value::Null) => None,
        Some(value) => Some(service::parse_done_when(value).map_err(CoreError::Invalid)?),
    };
    let check = match map.get("check") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let numbers: Vec<&Value> = match value {
                Value::Array(items) => items.iter().collect(),
                _ => return Err(CoreError::Invalid("check must be a list of checklist item numbers".into())),
            };
            if numbers.is_empty() {
                return Err(CoreError::Invalid("at least one checklist item number is required".into()));
            }
            let mut out = Vec::new();
            for number in numbers {
                let number = number
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| CoreError::Invalid("check item numbers start at 1".into()))?;
                out.push(number as usize);
            }
            Some(out)
        }
    };
    let plan = match map.get("plan") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(plan)) => Some(if plan.trim().is_empty() { None } else { Some(plan.clone()) }),
        Some(_) => return Err(CoreError::Invalid("plan must be a string or null".into())),
    };
    let pictures = read_images(&session.directory, args)?;
    let session_id = session.id.clone();
    service.edit(&id, &pictures, move |ticket, _service, now_at, names| {
        if let Some(text) = now {
            ticket.now = text;
        }
        if let Some(items) = done_when {
            ticket.done_when = items;
        }
        if let Some(numbers) = check {
            for number in numbers {
                let index =
                    number.checked_sub(1).ok_or_else(|| CoreError::Invalid(format!("no checklist item {number}")))?;
                let item = ticket
                    .done_when
                    .get_mut(index)
                    .ok_or_else(|| CoreError::Invalid(format!("no checklist item {number}")))?;
                item.done = true;
            }
        }
        if let Some(text) = decision {
            if text.trim().is_empty() {
                return Err(CoreError::Invalid("decision text is required".into()));
            }
            files::check_limit("a decision", &text, files::LIMIT_DECISION).map_err(CoreError::Invalid)?;
            ticket.decisions.push(Decision { date: local_strftime("%Y-%m-%d", now_at), text });
        }
        if let Some(status) = status {
            ticket.status = status;
            ticket.done_at = None;
            ticket.archived = None;
        }
        if log.is_some() || !names.is_empty() {
            let text = log.unwrap_or_default();
            files::check_limit("a log entry", &text, files::LIMIT_LOG).map_err(CoreError::Invalid)?;
            ticket.log.push(LogEntry {
                time: local_strftime("%Y-%m-%d %H:%M", now_at),
                by: session_id,
                text,
                images: names.to_vec(),
            });
        }
        if let Some(plan) = plan {
            ticket.plan = plan;
        }
        Ok(())
    })?;
    let detail = service.detail(&id)?;
    Ok(format!("Updated {}.", heading(&detail)))
}

fn ask_sync(service: &TicketService, session: &Session, args: &Value) -> Result<String, CoreError> {
    let id = resolve_id(service, session, args).map_err(|e| CoreError::Invalid(e.0))?;
    let kind = args["kind"]
        .as_str()
        .filter(|kind| files::NEEDS_KINDS.contains(kind))
        .ok_or_else(|| CoreError::Invalid("kind must be decision, review or blocked".into()))?
        .to_owned();
    let question = args["question"]
        .as_str()
        .filter(|question| !question.trim().is_empty())
        .ok_or_else(|| CoreError::Invalid("question is required".into()))?
        .to_owned();
    files::check_limit("the question", &question, files::LIMIT_QUESTION).map_err(CoreError::Invalid)?;
    let options: Vec<String> = match args.get("options") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            for item in items {
                let option =
                    item.as_str().ok_or_else(|| CoreError::Invalid("options must be a list of strings".into()))?;
                out.push(option.to_owned());
            }
            out
        }
        Some(_) => return Err(CoreError::Invalid("options must be a list of strings".into())),
    };
    files::validate_options(&options).map_err(CoreError::Invalid)?;
    let recommended = match args.get("recommended") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let number = value
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or_else(|| CoreError::Invalid("recommended must be one of the options".into()))?
                as usize;
            if number > options.len() {
                return Err(CoreError::Invalid("recommended must be one of the options".into()));
            }
            Some(number)
        }
    };
    let pictures = read_images(&session.directory, args)?;
    service.edit(&id, &pictures, move |ticket, _service, now_at, names| {
        ticket.status = "in_progress".into();
        ticket.done_at = None;
        ticket.needs_you = Some(kind);
        ticket.archived = None;
        ticket.asked = Some(now_at);
        ticket.question = question;
        ticket.options = options;
        ticket.recommended = recommended;
        ticket.images = names.to_vec();
        Ok(())
    })?;
    let detail = service.detail(&id)?;
    let question = text(&detail["needs_you"]["question"]);
    let kind = text(&detail["needs_you"]["kind"]);
    Ok(format!(
        "Needs you is set on {} ({kind}): {question}\nend your turn now; the user's answer will continue the work.",
        text(&detail["id"])
    ))
}

fn execute_sync(service: &TicketService, session: &Session, args: &Value) -> Result<String, CoreError> {
    match args["action"].as_str().unwrap_or_default() {
        "list" => list_sync(service, session, args),
        "get" => {
            let id = resolve_id(service, session, args).map_err(|e| CoreError::Invalid(e.0))?;
            brief(service, &id)
        }
        "create" => create_sync(service, session, args),
        "update" => update_sync(service, session, args),
        "ask" => ask_sync(service, session, args),
        _ => Err(CoreError::Invalid(format!("action must be one of: {}", ACTIONS.join(", ")))),
    }
}

/// The location facts of a session directory: a linked worktree and branch, or no worktree in the project
/// checkout.
fn linked_location(state: Option<&Value>) -> (Option<String>, Option<String>) {
    let Some(state) = state else { return (None, None) };
    let worktree = state["worktree"].as_str().filter(|w| !w.is_empty());
    let main = state["repository"].as_str().or_else(|| state["main"].as_str()).filter(|m| !m.is_empty());
    let branch = state["branch"].as_str().filter(|b| !b.is_empty());
    match (worktree, main) {
        (Some(worktree), Some(main)) => {
            let worktree = nx_types::resolve_path(Path::new(worktree)).to_string_lossy().into_owned();
            let main = nx_types::resolve_path(Path::new(main)).to_string_lossy().into_owned();
            if worktree != main { (Some(worktree), branch.map(str::to_owned)) } else { (None, None) }
        }
        _ => (None, None),
    }
}

/// The tool's result text.
pub async fn run(service: &TicketService, session: &Session, args: &Value) -> Result<String, ToolError> {
    if session.kind != "user" || session.parent_id.is_some() {
        return Err(ToolError::new("the ticket tool is only available in root sessions"));
    }
    let Some(action) = args["action"].as_str().filter(|action| ACTIONS.contains(action)) else {
        return Err(ToolError::new(format!("action must be one of: {}", ACTIONS.join(", "))));
    };
    if action == "take" {
        let id = args["id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| ToolError::new("id is required for take"))?
            .trim()
            .to_owned();
        let state = nx_files::worktrees::git_state(Path::new(&session.directory)).await;
        let (worktree, branch) = linked_location(state.as_ref());
        let (service, session_id) = (service.clone(), session.id.clone());
        let detail = tokio::task::spawn_blocking(move || {
            service.take(&id, &session_id)?;
            service.set_directory_fact(&session_id, worktree.as_deref(), branch.as_deref())?;
            service.detail(&id)
        })
        .await
        .map_err(|e| ToolError::new(e.to_string()))?
        .map_err(fail)?;
        return Ok(format!("Took {}.", heading(&detail)));
    }
    let (service, session, args) = (service.clone(), session.clone(), args.clone());
    tokio::task::spawn_blocking(move || execute_sync(&service, &session, &args))
        .await
        .map_err(|e| ToolError::new(e.to_string()))?
        .map_err(fail)
}
