//! Starting, continuing and answering a ticket (plans/102-tickets.md): one current session, a new
//! session when the old one is archived, and the brief as the new session's first message.

use std::path::Path;
use std::sync::Arc;

use nx_types::{CoreApi, CoreError, NewSession, PromptOptions, Project, Session};
use serde_json::{Map, Value, json};

use super::files;
use super::service::{QuestionClear, TicketService};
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

fn new_session_brief_detail(detail: &Value) -> Value {
    let mut brief = detail.clone();
    if let Some(map) = brief.as_object_mut() {
        map.insert("status".into(), json!("in_progress"));
        map.insert("done_at".into(), Value::Null);
        map.insert("archived".into(), Value::Null);
    }
    brief
}

fn answer_question(detail: &Value) -> String {
    let needs = &detail["needs_you"];
    let mut out = format!("{}\n", text(&needs["question"]));
    if let Some(options) = needs["options"].as_array().filter(|o| !o.is_empty()) {
        let recommended = needs["recommended"].as_u64();
        for (index, option) in options.iter().enumerate() {
            let mark = if recommended == Some(index as u64 + 1) { " (recommended)" } else { "" };
            out.push_str(&format!("{}. {}{mark}\n", index + 1, text(option)));
        }
    }
    let images: Vec<&str> =
        needs["images"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if !images.is_empty() {
        out.push_str(&format!("Images: {}\n", images.join(", ")));
    }
    out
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
    let mut earlier: Option<Session> = None;
    let project = match project_id {
        Some(pid) => core.project(pid)?,
        None => match directory.as_deref() {
            Some(dir) => {
                if !Path::new(dir).is_dir() {
                    return Err(invalid(format!("directory does not exist: {dir}")));
                }
                core.open_project(dir, None, false)?
            }
            None => {
                for item in detail["sessions"].as_array().into_iter().flatten().rev() {
                    let Some(sid) = item["id"].as_str() else { continue };
                    if let Ok(session) = core.session(sid) {
                        earlier = Some(session);
                        break;
                    }
                }
                let Some(session) = &earlier else {
                    return Err(invalid(format!(
                        "ticket {id} has no project and no earlier session; a directory is required to start a new \
                         session"
                    )));
                };
                match core.project(&session.project_id) {
                    Ok(project) => project,
                    Err(_) if Path::new(&session.directory).is_dir() => {
                        core.open_project(&session.directory, None, false)?
                    }
                    Err(_) => {
                        return Err(invalid(format!(
                            "ticket {id} has no project and no earlier session; a directory is required to start a \
                             new session"
                        )));
                    }
                }
            }
        },
    };
    let fallback = match &earlier {
        Some(session) if Path::new(&session.directory).is_dir() => session.directory.clone(),
        _ => project.path.clone(),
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
            fallback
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

async fn remove_new_session(core: &Arc<dyn CoreApi>, ticket_id: &str, session_id: &str, why: &str) {
    if let Err(failed) = core.delete_session(session_id, true).await {
        tracing::error!("ticket {ticket_id} could not remove its new session {session_id} after {why}: {failed}");
    }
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
            if self.linked_to_ineligible_session(sid) {
                return Err(CoreError::conflict(format!(
                    "ticket {id} is linked to session {sid}, which cannot use tickets"
                )));
            }
            if session["busy"] == true {
                return Err(CoreError::conflict(format!("ticket {id} has a busy session {sid}")));
            }
            if session["archived"] != true {
                let message = request
                    .text
                    .clone()
                    .unwrap_or_else(|| format!("Continue with {id}."));
                let hold = core.hold_turn(sid);
                core.prompt(sid, &message, prompt_options("send"))?;
                let recorded = self.record_turn(id, sid, false, None, QuestionClear::Never, false);
                drop(hold);
                return Ok(result(recorded?, false));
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
        let brief = new_session_brief_detail(&detail);
        let mut message = render_brief_with_note(&brief, planned.note.as_deref());
        if let Some(text) = &request.text {
            message.push_str(&format!("\n## Request\n{text}\n"));
        }
        let hold = core.hold_turn(&session.id);
        if let Err(error) = core.prompt(&session.id, &message, prompt_options("send")) {
            drop(hold);
            remove_new_session(&core, id, &session.id, "a refused prompt").await;
            return Err(error);
        }
        let recorded = self.record_turn(id, &session.id, true, None, QuestionClear::Never, planned.clear_location);
        drop(hold);
        match recorded {
            Ok(ticket) => Ok(result(ticket, true)),
            Err(error) => {
                remove_new_session(&core, id, &session.id, "a failed record").await;
                Err(error)
            }
        }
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
        let asked = needs["asked"].as_f64();
        let answer = answer_message(&detail, &request)?;
        let summary = answer_summary(&detail, &request);
        let core = self.core();
        if let Some(session) = detail["session"].as_object() {
            let sid = session["id"].as_str().unwrap_or_default();
            if self.linked_to_ineligible_session(sid) {
                return Err(CoreError::conflict(format!(
                    "ticket {id} is linked to session {sid}, which cannot use tickets"
                )));
            }
            if session["archived"] != true {
                if session["busy"] == true {
                    core.prompt(sid, &answer, prompt_options("queue"))?;
                    let ticket = self.record_turn(
                        id,
                        sid,
                        false,
                        Some(&summary),
                        QuestionClear::IfAsked(asked),
                        false,
                    )?;
                    return Ok(result(ticket, false));
                }
                let hold = core.hold_turn(sid);
                if let Err(error) = core.prompt(sid, &answer, prompt_options("send")) {
                    drop(hold);
                    if matches!(error, CoreError::Busy(_) | CoreError::InputBusy(_)) {
                        core.prompt(sid, &answer, prompt_options("queue"))?;
                        let ticket = self.record_turn(
                            id,
                            sid,
                            false,
                            Some(&summary),
                            QuestionClear::IfAsked(asked),
                            false,
                        )?;
                        return Ok(result(ticket, false));
                    }
                    return Err(error);
                }
                let recorded =
                    self.record_turn(id, sid, false, Some(&summary), QuestionClear::Always, false);
                drop(hold);
                return Ok(result(recorded?, false));
            }
        }
        let planned = plan_new_session(self, &detail, None, None, None, None, None).await?;
        let session = core.create_session_ready(&planned.project, planned.fields, None, false).await?;
        let mut brief = new_session_brief_detail(&detail);
        if let Some(map) = brief.as_object_mut() {
            map.insert("needs_you".into(), Value::Null);
        }
        let mut message = render_brief_with_note(&brief, planned.note.as_deref());
        let question = answer_question(&detail);
        message.push_str(&format!("\n## Answer\n{question}{answer}\n"));
        let hold = core.hold_turn(&session.id);
        if let Err(error) = core.prompt(&session.id, &message, prompt_options("send")) {
            drop(hold);
            remove_new_session(&core, id, &session.id, "a refused prompt").await;
            return Err(error);
        }
        let recorded =
            self.record_turn(id, &session.id, true, Some(&summary), QuestionClear::Always, planned.clear_location);
        drop(hold);
        match recorded {
            Ok(ticket) => Ok(result(ticket, true)),
            Err(error) => {
                remove_new_session(&core, id, &session.id, "a failed record").await;
                Err(error)
            }
        }
    }
}
