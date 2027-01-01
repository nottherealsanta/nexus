//! Starting, continuing and answering a ticket (plans/102-tickets.md): one current session, a new
//! session when the old one is archived, and the brief as the new session's first message.

use std::path::Path;

use nx_types::{CoreError, NewSession, PromptOptions, Project};
use serde_json::{Map, Value, json};

use super::files;
use super::service::TicketService;
use super::tool::render_brief_with_note;

type Result<T> = std::result::Result<T, CoreError>;

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Invalid(message.into())
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn opt_string(map: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => {
            let value = value.trim();
            Ok(if value.is_empty() { None } else { Some(value.to_owned()) })
        }
        Some(_) => Err(invalid(format!("{key} must be a string or null"))),
    }
}

fn opt_text(map: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => {
            if value.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(value.clone()))
            }
        }
        Some(_) => Err(invalid(format!("{key} must be a string or null"))),
    }
}

struct StartRequest {
    agent: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    run_in: Option<String>,
    directory: Option<String>,
    text: Option<String>,
}

impl StartRequest {
    fn parse(body: &Value) -> Result<Self> {
        let map = body.as_object().ok_or_else(|| invalid("body must be a JSON object"))?;
        let run_in = match map.get("run_in") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) if files::RUN_INS.contains(&value.as_str()) => Some(value.clone()),
            Some(_) => return Err(invalid("run_in must be checkout or worktree")),
        };
        Ok(Self {
            agent: opt_string(map, "agent")?,
            model: opt_string(map, "model")?,
            effort: opt_string(map, "effort")?,
            run_in,
            directory: opt_string(map, "directory")?,
            text: opt_text(map, "text")?,
        })
    }
}

struct AnswerRequest {
    option: Option<usize>,
    text: Option<String>,
}

impl AnswerRequest {
    fn parse(body: &Value) -> Result<Self> {
        let map = body.as_object().ok_or_else(|| invalid("body must be a JSON object"))?;
        let option = match map.get("option") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let number = value
                    .as_u64()
                    .filter(|number| *number >= 1)
                    .ok_or_else(|| invalid("option must be a whole number starting at 1"))?;
                Some(number as usize)
            }
        };
        let text = opt_text(map, "text")?;
        if option.is_none() && text.is_none() {
            return Err(invalid("an answer needs option or text"));
        }
        Ok(Self { option, text })
    }
}

fn ticket_value<'a>(detail: &'a Value, key: &str) -> Option<&'a str> {
    detail[key].as_str().filter(|value| !value.trim().is_empty())
}

fn prompt_options(mode: &str) -> PromptOptions {
    PromptOptions { mode: mode.into(), via: Some("ticket".into()), ..Default::default() }
}

/// The user's answer as the session receives it.
fn answer_message(detail: &Value, request: &AnswerRequest) -> Result<String> {
    let id = text(&detail["id"]);
    let kind = text(&detail["needs_you"]["kind"]);
    let option_part = match request.option {
        None => None,
        Some(number) => {
            let options = detail["needs_you"]["options"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            let option = options
                .get(number - 1)
                .ok_or_else(|| invalid(format!("the question has no option {number}")))?;
            Some(format!("{number}. {}", text(option)))
        }
    };
    if kind == "review" {
        let body = request.text.clone().or(option_part).unwrap_or_default();
        return Ok(format!("Sent back: {body}"));
    }
    let head = format!("Answer to {id}:");
    Ok(match (option_part, request.text.clone()) {
        (Some(option), Some(text)) => format!("{head} {option}\n{text}"),
        (Some(option), None) => format!("{head} {option}"),
        (None, Some(text)) => format!("{head}\n{text}"),
        (None, None) => unreachable!("answer requires option or text"),
    })
}

/// The one-line summary for the ticket log; the full answer goes to the session.
fn answer_summary(detail: &Value, request: &AnswerRequest) -> String {
    let option_part = request.option.map(|number| {
        let option = detail["needs_you"]["options"].as_array().and_then(|options| options.get(number - 1));
        format!("{number}. {}", text(option.unwrap_or(&Value::Null)))
    });
    let body = match (option_part, request.text.clone()) {
        (Some(option), Some(text)) => format!("{option} {text}"),
        (Some(option), None) => option,
        (None, Some(text)) => text,
        (None, None) => String::new(),
    };
    body.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct Planned {
    project: Project,
    fields: NewSession,
    note: Option<String>,
    clear_location: bool,
}

async fn plan_new_session(
    service: &TicketService,
    detail: &Value,
    agent: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    run_in: Option<String>,
    directory: Option<String>,
) -> Result<Planned> {
    let core = service.core();
    let id = text(&detail["id"]);
    let project_id = detail["project_id"].as_str().filter(|value| !value.is_empty());
    let project = match project_id {
        Some(pid) => core.project(pid)?,
        None => {
            let dir = directory.as_deref().ok_or_else(|| {
                invalid(format!("ticket {id} has no project; a directory is required to start a new session"))
            })?;
            if !Path::new(dir).is_dir() {
                return Err(invalid(format!("directory does not exist: {dir}")));
            }
            core.open_project(dir, None, false)?
        }
    };
    let never_started = detail["sessions"].as_array().is_none_or(|sessions| sessions.is_empty());
    let agent = agent.or_else(|| ticket_value(detail, "agent").map(str::to_owned));
    let model = model.or_else(|| ticket_value(detail, "model").map(str::to_owned));
    let effort = effort.or_else(|| ticket_value(detail, "effort").map(str::to_owned));
    let run_in = run_in
        .or_else(|| ticket_value(detail, "run_in").map(str::to_owned))
        .unwrap_or_else(|| files::DEFAULT_RUN_IN.to_owned());
    let recorded = ticket_value(detail, "worktree").map(str::to_owned);
    let mut worktree = false;
    let mut note = None;
    let mut clear_location = false;
    let directory = match recorded {
        Some(recorded) if Path::new(&recorded).is_dir() => recorded,
        Some(recorded) => {
            clear_location = true;
            note = Some(format!("The worktree {recorded} is gone; this session starts in the project checkout."));
            project.path.clone()
        }
        None => {
            if never_started && run_in == "worktree" {
                worktree = true;
            }
            if project_id.is_some() { project.path.clone() } else { directory.clone().unwrap_or_else(|| project.path.clone()) }
        }
    };
    let fields = NewSession {
        title: Some(text(&detail["title"]).to_owned()),
        model,
        effort,
        agent,
        directory: Some(directory),
        worktree,
        ..NewSession::default()
    };
    Ok(Planned { project, fields, note, clear_location })
}

fn result(ticket: Value, created: bool) -> Value {
    let session = ticket["session"].clone();
    json!({"ticket": ticket, "session": session, "created": created})
}

impl TicketService {
    /// `POST /api/ticket/{id}/start`: continue the current session, or start a new one.
    pub async fn start_ticket(&self, id: &str, body: &Value) -> Result<Value> {
        let request = StartRequest::parse(body)?;
        let lock = self.ticket_lock(id);
        let _guard = lock.lock().await;
        let detail = self.detail(id)?;
        let core = self.core();
        if let Some(session) = detail["session"].as_object() {
            let sid = session["id"].as_str().unwrap_or_default();
            if session["busy"] == true {
                return Err(CoreError::conflict(format!("ticket {id} has a busy session {sid}")));
            }
            if session["archived"] != true {
                let message = request
                    .text
                    .clone()
                    .unwrap_or_else(|| format!("Continue with {id}."));
                core.prompt(sid, &message, prompt_options("send"))?;
                let ticket = self.record_turn(id, sid, false, None, false, false)?;
                return Ok(result(ticket, false));
            }
        }
        let planned = plan_new_session(
            self,
            &detail,
            request.agent,
            request.model,
            request.effort,
            request.run_in,
            request.directory,
        )
        .await?;
        let session = core.create_session_ready(&planned.project, planned.fields, None, false).await?;
        let mut message = render_brief_with_note(&detail, planned.note.as_deref());
        if let Some(text) = &request.text {
            message.push_str(&format!("\n## Request\n{text}\n"));
        }
        if let Err(error) = core.prompt(&session.id, &message, prompt_options("send")) {
            if let Err(failed) = core.delete_session(&session.id, false).await {
                tracing::error!(
                    "ticket {id} could not remove its new session {} after a refused prompt: {failed}",
                    session.id
                );
            }
            return Err(error);
        }
        let ticket = self.record_turn(id, &session.id, true, None, false, planned.clear_location)?;
        Ok(result(ticket, true))
    }

    /// `POST /api/ticket/{id}/answer`: clear Needs you and continue or start the session with the answer.
    pub async fn answer_ticket(&self, id: &str, body: &Value) -> Result<Value> {
        let request = AnswerRequest::parse(body)?;
        let lock = self.ticket_lock(id);
        let _guard = lock.lock().await;
        let detail = self.detail(id)?;
        let needs = &detail["needs_you"];
        if !needs.is_object() {
            return Err(CoreError::conflict(format!("ticket {id} has no question to answer")));
        }
        if needs["kind"] == "session" {
            return Err(CoreError::conflict(format!(
                "ticket {id} is waiting in its session; answer it in its session"
            )));
        }
        let answer = answer_message(&detail, &request)?;
        let summary = answer_summary(&detail, &request);
        let core = self.core();
        if let Some(session) = detail["session"].as_object() {
            let sid = session["id"].as_str().unwrap_or_default();
            if session["archived"] != true {
                let busy = session["busy"] == true;
                let mode = if busy { "queue" } else { "send" };
                let options = prompt_options(mode);
                if let Err(error) = core.prompt(sid, &answer, options) {
                    if mode == "send" && matches!(error, CoreError::Busy(_) | CoreError::InputBusy(_)) {
                        core.prompt(sid, &answer, prompt_options("queue"))?;
                    } else {
                        return Err(error);
                    }
                }
                let ticket = self.record_turn(id, sid, false, Some(&summary), true, false)?;
                return Ok(result(ticket, false));
            }
        }
        let planned = plan_new_session(self, &detail, None, None, None, None, None).await?;
        let session = core.create_session_ready(&planned.project, planned.fields, None, false).await?;
        let mut message = render_brief_with_note(&detail, planned.note.as_deref());
        message.push_str(&format!("\n## Answer\n{answer}\n"));
        if let Err(error) = core.prompt(&session.id, &message, prompt_options("send")) {
            if let Err(failed) = core.delete_session(&session.id, false).await {
                tracing::error!(
                    "ticket {id} could not remove its new session {} after a refused prompt: {failed}",
                    session.id
                );
            }
            return Err(error);
        }
        let ticket = self.record_turn(id, &session.id, true, Some(&summary), true, planned.clear_location)?;
        Ok(result(ticket, true))
    }
}
