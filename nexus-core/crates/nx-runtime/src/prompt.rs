//! Prompt, steer, queue, continuation and `_begin_turn`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::time::Instant;

use nx_files::diskspace;
use nx_store::{NewMutation, SessionUpdate};
use nx_types::{CoreError, CoreResult, EventSink, Message, Part, Publish, Role, Session, Text};
use serde_json::{Map, Value, json};

use crate::Runtime;
use crate::turn::{now, text_part};

const TITLE_CHARS: usize = 60;

/// What a turn starts from. `message` is `None` for a continuation, which adds no user message.
pub(crate) struct TurnStart {
    pub message: Option<Message>,
    /// When `_begin_turn` accepted the start, for the scheduling phase.
    pub started_at: Instant,
    pub origin: String,
    pub continuation: Option<Value>,
    pub input_id: Option<String>,
    pub via: Option<String>,
    pub notices: Vec<Map<String, Value>>,
    pub ticket_notice: bool,
}

/// The arguments of `Runtime.prompt`.
#[derive(Default)]
pub struct Prompt {
    pub text: String,
    /// The request's `images` and `pastes` lists, or null.
    pub images: Value,
    pub pastes: Value,
    /// Ready-made text parts from an internal caller; they replace `text` and `pastes`.
    pub parts: Option<Vec<Text>>,
    pub mutation: Option<NewMutation>,
    /// `send` (the default), `steer` or `queue`.
    pub mode: Option<String>,
    pub typed: bool,
    /// Who typed it when that was not the user at a client (`manager`, `browser`, `automation`, `scheduled`).
    pub via: Option<String>,
    pub notices: Vec<Map<String, Value>>,
    pub notice: bool,
    pub ticket_notice: bool,
}

#[derive(Default)]
struct Begin {
    continuation: Option<Value>,
    mutation: Option<NewMutation>,
    input_id: Option<String>,
    via: Option<String>,
    queued: bool,
    notices: Vec<Map<String, Value>>,
    notice: bool,
    ticket_notice: bool,
}

fn has_images(images: &Value) -> bool {
    images.as_array().is_some_and(|list| !list.is_empty())
}

impl Runtime {
    pub(crate) fn check_turn_start(&self, session: &Session, allow_running: bool) -> CoreResult<()> {
        self.check_turn_start_with(session, allow_running, false)
    }

    /// `handing_off` lets the handoff's own model request recheck a session it is still handing off.
    pub(crate) fn check_turn_start_with(
        &self,
        session: &Session,
        allow_running: bool,
        handing_off: bool,
    ) -> CoreResult<()> {
        if diskspace::critical() {
            return Err(disk_full());
        }
        if self.state().handoffs.contains(&session.id) && !handing_off {
            return Err(CoreError::conflict(format!(
                "session {} is being handed off; a new session opens when the summary is ready",
                session.id
            )));
        }
        if let Some(reference) = self.worker_ref(session)? {
            Runtime::guard_worker_model(&reference, session.parent_id.is_some() && session.fork.is_none())?;
        }
        if self.state().closing_sessions.contains(&session.id) {
            return Err(CoreError::conflict("session is being deleted"));
        }
        if session.archived != 0 {
            let root = self.root(session)?;
            return Err(CoreError::conflict(format!(
                "session {} is archived; unarchive its root tree (session {root}) before starting a turn \
                 (nexus session unarchive {root} or POST /api/session/{root}/unarchive)",
                session.id,
                root = root.id
            )));
        }
        if !allow_running && self.has_turn(&session.id) {
            return Err(CoreError::Busy(format!("session {} is already running a turn", session.id)));
        }
        if self.model_ref(&session.id)?.is_none_or(|r| r.is_empty()) {
            return Err(CoreError::Invalid("no model selected; choose one first".into()));
        }
        Ok(())
    }

    /// Record one turn durably, announce it, and start its task. A keyed request is written in the same
    /// transaction as the turn, so a crash leaves either both or neither.
    fn begin_turn(&self, session: &Session, message: Option<Message>, origin: &str, begin: Begin) -> CoreResult<Value> {
        let started_at = Instant::now();
        let session_id = session.id.as_str();
        {
            let mut state = self.state();
            state.errors.remove(session_id);
            state.error_details.remove(session_id);
        }
        if diskspace::critical() {
            return Err(disk_full());
        }
        if origin != "continuation" {
            self.clear_resume_state(session_id)?;
        }
        let mut data = Map::new();
        data.insert("origin".into(), origin.into());
        if begin.notice {
            data.insert("notice".into(), true.into());
        }
        if begin.ticket_notice {
            data.insert("ticket_notice".into(), true.into());
        }
        if let Some(continuation) = &begin.continuation {
            data.insert("continuation".into(), continuation.clone());
        }
        let turn = self.store.db().start_turn(
            session_id,
            None,
            None,
            Some(data),
            begin.mutation,
            begin.input_id.as_deref(),
        )?; // durable before the task exists
        let turn_id = turn["id"].as_str().unwrap_or_default().to_owned();
        if session.parent_id.is_none() {
            let typed_now = origin == "prompt"
                && !(begin.notice || begin.queued)
                && matches!(begin.via.as_deref(), None | Some("scheduled" | "browser"));
            self.checks().turn_started(session, &turn_id, typed_now);
        }
        let mut status = json!({"status": "busy", "turn_id": turn_id, "origin": origin});
        if begin.ticket_notice {
            status["ticket_notice"] = true.into();
        }
        if let Some(continuation) = &begin.continuation {
            status["continuation"] = continuation.clone();
            if !continuation["reconciliation"].is_null() {
                status["reconciled"] = continuation["reconciliation"].clone();
            }
        }
        // Published here, not in the task, so a session is never seen idle between being prompted and running.
        self.publish_session(session_id, "session.status", status);
        // Carry the new turn's `run_started_at` to connected clients without a reload.
        self.publish_updated(session_id)?;
        let parent_idle = session.parent_id.as_ref().filter(|p| !self.has_turn(p)).cloned();
        let start = TurnStart {
            message,
            started_at,
            origin: origin.to_owned(),
            continuation: begin.continuation,
            input_id: begin.input_id,
            via: begin.via,
            notices: begin.notices,
            ticket_notice: begin.ticket_notice,
        };
        self.shared().start_task(session_id, &turn_id, start);
        if let Some(parent) = parent_idle {
            self.publish_session(&parent, "session.status", json!({"status": "busy"}));
        }
        Ok(turn)
    }

    /// Start a turn from user input: clear any hold still present and record the turn under the same gate, so
    /// a finishing turn cannot record a hold on the new running turn.
    fn begin_turn_clearing_rate_hold(
        &self,
        session: &Session,
        message: Option<Message>,
        origin: &str,
        begin: Begin,
    ) -> CoreResult<Value> {
        let _gate = self.rate_hold_gate();
        if self.is_rate_held(&session.id) {
            self.end_rate_hold_locked(&session.id)?;
        }
        self.begin_turn(session, message, origin, begin)
    }

    /// Start a turn with the message, or queue or steer it. Must be called on a Tokio runtime.
    pub fn prompt(&self, session_id: &str, args: Prompt) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        if session.kind == "chat" && args.via.as_deref() != Some("whatsapp") {
            return Err(CoreError::Conflict {
                message: "WhatsApp chat sessions can only be prompted by the channel bridge".into(),
                code: Some("chat_read_only".into()),
                payload: None,
            });
        }
        let mut mode = args.mode.as_deref().unwrap_or("send");
        if !matches!(mode, "send" | "steer" | "queue") {
            return Err(CoreError::Invalid("mode must be send, steer or queue".into()));
        }
        if self.state().closing_sessions.contains(session_id) {
            return Err(CoreError::conflict("session is being deleted"));
        }
        let busy = self.has_turn(session_id);
        if let Some(reference) = self.worker_ref(&session)? {
            Runtime::guard_worker_model(&reference, session.parent_id.is_some())?;
            if has_images(&args.images) {
                return Err(CoreError::Invalid(
                    "External workers accept text-only assignments; images cannot be sent to this CLI transport".into(),
                ));
            }
            if mode == "steer" {
                mode = "queue";
            }
        }
        if mode == "send" || !busy {
            self.check_turn_start(&session, false)?;
        } else if session.archived != 0 {
            return Err(CoreError::conflict("cannot add input to an archived session"));
        }
        let images = nx_tools::images::image_parts(&args.images).map_err(CoreError::Invalid)?;
        let given = args.parts.is_some();
        let text_parts = match args.parts {
            Some(parts) => parts,
            None => nx_tools::pastes::paste_parts(&args.text, &args.pastes).map_err(CoreError::Invalid)?,
        };
        let has_text = given || !args.text.is_empty();
        if !(has_text && text_parts.iter().any(|p| !p.text.trim().is_empty())) && images.is_empty() {
            return Err(CoreError::Invalid("text or images must not be empty".into()));
        }
        let has_image = !images.is_empty();
        let labelled: Vec<Part> = images
            .into_iter()
            .zip('A'..)
            .flat_map(|(image, label)| [text_part(format!("[Image {label}]")), Part::Image(image)])
            .collect();
        let all_parts = |text: &[Text]| -> Vec<Part> {
            text.iter().cloned().map(Part::Text).chain(labelled.iter().cloned()).collect()
        };
        // A user message ends a rate hold: its held reports go in before the message.
        if self.is_rate_held(session_id) {
            self.end_rate_hold(session_id)?;
        }
        if busy || mode != "send" {
            let parts = all_parts(if has_text { &text_parts } else { &[] });
            let message = Message { role: Role::User, parts };
            let parts = message.to_json()["parts"].clone();
            let item = self.inputs.add(session_id, mode, &parts, args.mutation, args.via.as_deref())?;
            self.publish_session(session_id, "input.added", item.clone());
            if mode == "steer" {
                for job in self.jobs.list(Some(&self.root(&session)?.id)) {
                    job.wake();
                }
            }
            if !busy {
                self.inputs.hold(session_id, false)?;
                self.start_input(session_id, &item, false)?;
            }
            return Ok(json!({"input_id": item["id"], "mode": mode, "state": "pending"}));
        }
        if session.kind == "user" && session.title == "New session" {
            let full: String = if has_text {
                text_parts.iter().filter(|p| !given || !p.collapsed).map(|p| p.text.as_str()).collect()
            } else {
                String::new()
            };
            let words = full.split_whitespace().collect::<Vec<_>>().join(" ");
            let quick: String = words.chars().take(TITLE_CHARS).collect();
            let quick = if quick.is_empty() { "Image".to_owned() } else { quick };
            self.update_session(session_id, SessionUpdate { title: Some(quick.clone()), ..Default::default() })?;
            if !full.trim().is_empty()
                && self.background_requests.load(Ordering::Relaxed)
                && let Ok(handle) = tokio::runtime::Handle::try_current()
            {
                let runtime = self.shared();
                let (sid, first) = (session_id.to_owned(), full.clone());
                let task = handle.spawn(async move { runtime.retitle(&sid, &first, &quick).await });
                let mut state = self.state();
                state.background.retain(|handle| !handle.is_finished());
                state.background.push(task);
            }
        }
        let structured = given || has_image || text_parts.iter().any(|p| p.collapsed);
        let parts = if structured { all_parts(&text_parts) } else { vec![text_part(args.text.clone())] };
        let turn = self.begin_turn_clearing_rate_hold(
            &session,
            Some(Message { role: Role::User, parts }),
            "prompt",
            Begin {
                mutation: args.mutation,
                via: args.via,
                notices: args.notices,
                notice: args.notice,
                ticket_notice: args.ticket_notice,
                ..Begin::default()
            },
        )?;
        if args.typed {
            let message = Message { role: Role::User, parts: all_parts(&text_parts) };
            self.store.db().record_prompt(session_id, &message)?;
        }
        Ok(json!({"status": "busy", "turn_id": turn["id"], "origin": "prompt"}))
    }

    /// Interrupt the running turn (as Esc does) and start a turn with this message, which runs first. Pending
    /// steers and queued messages stay and run after it. Idle, this is `send`.
    pub async fn interrupt_prompt(&self, session_id: &str, args: Prompt, suppress_report: bool) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        if session.kind == "chat" {
            return Err(CoreError::conflict("WhatsApp chat sessions cannot be prompted from a client"));
        }
        if self.state().closing_sessions.contains(session_id) {
            return Err(CoreError::conflict("session is being deleted"));
        }
        let args = Prompt { mode: None, ..args };
        if !self.has_turn(session_id) {
            return self.prompt(session_id, args);
        }
        if session.archived != 0 {
            return Err(CoreError::conflict("cannot add input to an archived session"));
        }
        if args.text.trim().is_empty() && !has_images(&args.images) {
            return Err(CoreError::Invalid("text or images must not be empty".into()));
        }
        if self.worker_ref(&session)?.is_some() {
            return Err(CoreError::conflict(
                "External-worker turns cannot be interrupted and replaced; queue the message instead",
            ));
        }
        if suppress_report {
            self.state().notify.shift_remove(session_id);
            self.store.db().set_report_pending(session_id, None)?;
        }
        self.replace_turn(session_id, || self.prompt(session_id, args)).await
    }

    async fn replace_turn(&self, session_id: &str, start: impl FnOnce() -> CoreResult<Value>) -> CoreResult<Value> {
        if self.worker_ref(&self.session(session_id)?)?.is_some() {
            return Err(CoreError::conflict(
                "External-worker turns cannot be interrupted and replaced; queue the message instead",
            ));
        }
        // Hold first: if the turn ends by itself while we cancel, the queue must not start before this message.
        self.inputs.hold(session_id, true)?;
        self.interrupt(session_id, None).await?;
        if self.has_turn(session_id) {
            // Something else (a notice) started a turn in the gap.
            self.interrupt(session_id, None).await?;
        }
        let mut result = match start() {
            Ok(result) => result,
            Err(error) => {
                if !self.inputs.list(Some(session_id), None)?.is_empty() {
                    self.publish_session(session_id, "input.held", json!({"session_id": session_id, "held": true}));
                }
                return Err(error);
            }
        };
        // The new turn is running: the queue now waits for it instead of for the user.
        if self.inputs.held(session_id)? {
            self.hold_inputs(session_id, false);
        }
        result["mode"] = "interrupt".into();
        result["interrupted"] = true.into();
        Ok(result)
    }

    /// `interrupt_prompt` for a message that is already pending, with `parts` replacing its content.
    pub async fn interrupt_input(&self, session_id: &str, input_id: &str, parts: Option<Value>) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        let item = self.inputs.reserve(session_id, input_id)?;
        let result = async {
            if self.worker_ref(&session)?.is_some() {
                return Err(CoreError::conflict(
                    "External-worker turns cannot be interrupted and replaced; queue the message instead",
                ));
            }
            self.check_turn_start(&session, true)?;
            let start = || {
                self.check_turn_start(&self.session(session_id)?, false)?;
                self.inputs.release(input_id); // no await from here until the turn has claimed it
                let updated = match &parts {
                    Some(parts) => Some(self.inputs.update(session_id, input_id, None, Some(parts))?),
                    None => None,
                };
                let started = match self.start_input(session_id, updated.as_ref().unwrap_or(&item), false) {
                    Ok(started) => started,
                    Err(error) => {
                        if updated.is_some() {
                            self.inputs.update(session_id, input_id, None, Some(&item["parts"]))?;
                        }
                        return Err(error);
                    }
                };
                if let Some(updated) = &updated {
                    self.publish_session(session_id, "input.updated", updated.clone());
                }
                let mut result = updated.unwrap_or_else(|| item.clone());
                result["turn_id"] = started["turn_id"].clone();
                Ok(result)
            };
            if self.has_turn(session_id) { self.replace_turn(session_id, start).await } else { start() }
        };
        let running = self.has_turn(session_id);
        let result = result.await;
        self.inputs.release(input_id);
        let mut result = result?;
        if self.inputs.held(session_id)? {
            // Idle with a held queue.
            self.hold_inputs(session_id, false);
        }
        result["held"] = false.into();
        result["mode"] = "interrupt".into();
        result["interrupted"] = running.into();
        Ok(result)
    }

    pub(crate) fn start_input(&self, session_id: &str, item: &Value, queued: bool) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        if self.is_rate_held(session_id) {
            self.end_rate_hold(session_id)?;
        }
        self.check_turn_start(&session, false)?;
        let message = nx_store::inputs::message(item)?;
        let input_id = item["id"].as_str().unwrap_or_default().to_owned();
        let begin = Begin { input_id: Some(input_id), queued, ..Begin::default() };
        let turn = self.begin_turn_clearing_rate_hold(&session, Some(message), "prompt", begin)?;
        Ok(json!({"status": "busy", "turn_id": turn["id"], "input_id": item["id"], "mode": item["mode"],
            "state": "pending"}))
    }

    pub fn release_input(&self, session_id: &str) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        self.check_turn_start(&session, false)?;
        let items = self.inputs.list_read(Some(session_id), None)?;
        let Some(first) = items.first() else { return Err(CoreError::Invalid("no queued input".into())) };
        // Refuses one that is already starting a turn.
        let id = first["id"].as_str().unwrap_or_default().to_owned();
        self.inputs.reserve(session_id, &id)?;
        self.inputs.release(&id);
        self.hold_inputs(session_id, false);
        self.start_input(session_id, first, true)
    }

    pub(crate) fn prompt_notice(
        &self,
        session_id: &str,
        text: &str,
        notices: Vec<Map<String, Value>>,
    ) -> CoreResult<Value> {
        self.prompt(session_id, Prompt { text: text.to_owned(), notices, notice: true, ..Prompt::default() })
    }

    /// A forgotten-update notice: like `prompt_notice`, and its turn does not count as new finished work.
    pub(crate) fn prompt_ticket_notice(
        &self,
        session_id: &str,
        text: &str,
        notices: Vec<Map<String, Value>>,
    ) -> CoreResult<Value> {
        self.prompt(
            session_id,
            Prompt { text: text.to_owned(), notices, notice: true, ticket_notice: true, ..Prompt::default() },
        )
    }

    pub(crate) fn resume_marker(session: &Session) -> Option<Value> {
        let marker: Value = serde_json::from_str(session.resume_marker.as_deref()?).ok()?;
        marker["with"].is_string().then_some(marker)
    }

    fn clear_resume_state(&self, session_id: &str) -> CoreResult<()> {
        let db = self.store.db();
        let ids = db.tree_ids(session_id)?;
        db.clear_resume_markers(session_id)?;
        drop(db);
        let mut state = self.state();
        for id in ids {
            state.resume_waiting.remove(&id);
        }
        Ok(())
    }

    /// Remember a finished-report route in memory and on the child's row across a restart.
    pub(crate) fn route_report(&self, child_id: &str, parent_id: &str) -> CoreResult<()> {
        self.state().notify.insert(child_id.to_owned(), parent_id.to_owned());
        self.store.db().set_report_pending(child_id, Some(parent_id))?;
        Ok(())
    }

    /// Follow the report route a resume marker saved, then drop the marker.
    fn take_marker(&self, session: &Session) -> CoreResult<()> {
        let Some(marker) = Runtime::resume_marker(session) else { return Ok(()) };
        let route = marker["report_to"].as_str().filter(|r| !r.is_empty()).map(str::to_owned);
        if let Some(route) = route.or_else(|| session.parent_id.clone())
            && self.store.db().session(&route)?.is_some()
        {
            self.route_report(&session.id, &route)?;
        }
        self.store.db().clear_resume_marker(&session.id)?;
        Ok(())
    }

    pub(crate) fn resume_marked_session(&self, session: &Session) -> CoreResult<Value> {
        self.take_marker(session)?;
        self.begin_continuation(&self.session(&session.id)?, None, None)
    }

    fn unfinished_turn(&self, session_id: &str) -> CoreResult<Option<String>> {
        Ok(self
            .store
            .db()
            .turns_for_session(session_id)?
            .into_iter()
            .find(|t| t["status"] == "running" || t["recovery"] == "pending")
            .map(|t| t["id"].as_str().unwrap_or_default().to_owned()))
    }

    fn continuation_link(&self, session: &Session) -> CoreResult<Value> {
        let session_id = session.id.as_str();
        if self.worker_ref(session)?.is_some() {
            return Err(worker_continuation());
        }
        self.check_turn_start(session, false)?;
        if let Some(turn) = self.unfinished_turn(session_id)? {
            return Err(unfinished_conflict(session_id, &turn));
        }
        let predecessor = crate::continuation::predecessor(&self.store.db(), session_id)?;
        let reconciliation = crate::continuation::reconcile(&self.store.db(), session_id)?;
        let mut link = json!({"predecessor": predecessor, "reconciliation": null});
        if let Some(repair) = reconciliation {
            // The repair committed in one transaction; announce both stored messages once.
            self.publish_message(session_id, &repair.tool_message)?;
            self.publish_message(session_id, &repair.notice)?;
            link["reconciliation"] = repair.json();
        }
        Ok(link)
    }

    pub(crate) fn begin_continuation(
        &self,
        session: &Session,
        mutation: Option<NewMutation>,
        link: Option<Value>,
    ) -> CoreResult<Value> {
        let link = match link {
            Some(link) => link,
            None => self.continuation_link(session)?,
        };
        let mut response = continuation_response(&link);
        let mutation = mutation.map(|mut mutation| {
            let mut body = response.clone();
            body["idempotency_key"] = mutation.key.clone().into();
            mutation.body = Some(body);
            mutation
        });
        let begin = Begin { continuation: Some(link), mutation, ..Begin::default() };
        let turn = self.begin_turn(session, None, "continuation", begin)?;
        response["turn_id"] = turn["id"].clone();
        Ok(response)
    }

    fn resume_interrupted_descendants(&self, session: &Session, marked: &[Session]) -> CoreResult<()> {
        let marked_ids: HashSet<&str> = marked.iter().map(|c| c.id.as_str()).collect();
        let mut waiting: HashMap<String, HashSet<String>> = HashMap::new();
        for child in marked {
            if let Some(parent) = &child.parent_id
                && (parent == &session.id || marked_ids.contains(parent.as_str()))
            {
                waiting.entry(parent.clone()).or_default().insert(child.id.clone());
            }
        }
        self.state().resume_waiting.extend(waiting.clone());
        for child in marked {
            if !waiting.contains_key(&child.id) {
                self.resume_marked_session(child)?;
            }
        }
        if !waiting.contains_key(&session.id) {
            self.begin_continuation(session, None, None)?;
        }
        Ok(())
    }

    /// Start a turn from the stored context, with no new user message: an explicit client action.
    pub fn continue_session(&self, session_id: &str, mutation: Option<NewMutation>) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        if session.kind == "chat" {
            return Err(CoreError::conflict("WhatsApp chat sessions continue on their own between turns"));
        }
        if self.state().resume_waiting.contains_key(session_id) {
            return Err(CoreError::conflict(format!("session {session_id} is resuming its interrupted sub agents")));
        }
        if self.worker_ref(&session)?.is_some() {
            return Err(worker_continuation());
        }
        self.check_turn_start(&session, false)?;
        if self.is_rate_held(session_id) {
            self.end_rate_hold(session_id)?;
        }
        self.flush_disk_full_prompt(session_id)?;
        let mut unfinished = self.unfinished_turn(session_id)?;
        if let Some(turn) = unfinished.clone()
            && self.state().disk_full_turns.contains(&turn)
        {
            // The disk-full failure could not close or settle the turn; with space free again, do it now.
            let error = json!({"kind": "disk_full", "message": diskspace::turn_message()});
            let db = self.store.db();
            db.finish_turn(&turn, "failed", 0, Some(&error))?;
            db.set_turn_recovery(&turn, "none", true)?;
            let summary = db.turn_summary(&turn)?;
            drop(db);
            self.state().disk_full_turns.remove(&turn);
            if let Some(mut summary) = summary {
                summary["recovery"] = "none".into();
                self.publish_session(session_id, "turn.summary", summary);
            }
            unfinished = self.unfinished_turn(session_id)?;
        }
        if let Some(turn) = unfinished {
            return Err(unfinished_conflict(session_id, &turn));
        }
        if !self.store.db().has_messages(session_id)? {
            return Err(CoreError::Invalid(format!(
                "session {session_id} has no stored messages to continue; send a prompt first \
                 (POST /api/session/{session_id}/prompt or `nexus run --session {session_id} \"…\"`)"
            )));
        }
        let link = self.continuation_link(&session)?;
        let marked: Vec<Session> = self
            .store
            .db()
            .descendants(session_id)?
            .into_iter()
            .filter(|c| Runtime::resume_marker(c).is_some_and(|m| m["with"] == session_id))
            .collect();
        if !marked.is_empty() {
            self.resume_interrupted_descendants(&session, &marked)?;
            let response = continuation_response(&link);
            if let Some(mutation) = mutation {
                let mut body = response.clone();
                body["idempotency_key"] = mutation.key.clone().into();
                let mutation = NewMutation {
                    status: Some(202),
                    body: Some(body),
                    resource: Some(session_id.to_owned()),
                    resolved: Some(now()),
                    ..mutation
                };
                self.record_mutation(mutation)?;
            }
            return Ok(response);
        }
        self.take_marker(&session)?;
        self.begin_continuation(&session, mutation, Some(link))
    }

    pub fn set_background_requests(&self, on: bool) {
        self.background_requests.store(on, Ordering::Relaxed);
    }
}

// -- what a client reads -----------------------------------------------------------------------------------------------

impl Runtime {
    pub async fn turn_summaries(
        &self,
        session_id: &str,
        after: Option<&str>,
        before: Option<&str>,
        limit: usize,
    ) -> CoreResult<Value> {
        let mut page = self.read_db(|db| db.turn_summaries(session_id, after, before, limit))?;
        self.complete_turns(session_id, &mut page["turns"]).await;
        Ok(page)
    }

    /// Everything a client reads to open a session, in one bounded bundle (docs/api.md, Open a session).
    pub async fn open_session(&self, session_id: &str, limit: usize) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        let mut out = Map::new();
        out.insert("session".into(), self.session_json(&session)?);
        out.insert("starting".into(), self.starting_for(&session)?);
        let mut bundle = self.read_db(|db| db.open_bundle(session_id, limit))?;
        self.complete_turns(session_id, &mut bundle["turns"]).await;
        if let Value::Object(bundle) = bundle {
            out.extend(bundle);
        }
        out.insert("approvals".into(), self.pending_approvals(session_id).into());
        out.insert("questions".into(), self.pending_questions(Some(session_id)).into());
        Ok(out.into())
    }

    /// A page of older messages with the turn summaries covering them.
    pub async fn older_history(&self, session_id: &str, before: i64, limit: usize) -> CoreResult<Value> {
        let mut bundle = self.read_db(|db| db.older_bundle(session_id, before, limit))?;
        self.complete_turns(session_id, &mut bundle["turns"]).await;
        Ok(bundle)
    }

    /// The running request's in-memory partial replaces its stored checkpoint, and each turn gets its checks.
    async fn complete_turns(&self, session_id: &str, turns: &mut Value) {
        let Some(turns) = turns.as_array_mut() else { return };
        if let Some(live) = self.state().live_partials.get(session_id) {
            for request in turns.iter_mut().filter_map(|turn| turn["requests"].as_array_mut()).flatten() {
                if request["id"] == live.request_id.as_str() && request["message_id"].is_null() {
                    request["partial"] = live.json();
                }
            }
        }
        self.checks().attach(session_id, turns).await;
    }

    /// A client is showing this session: tell every client, so none keeps it unread. What was seen is stored
    /// for the root; the event itself is live only.
    pub fn mark_seen(&self, session_id: &str) -> CoreResult<()> {
        let root = self.root(&self.session(session_id)?)?;
        if let Some(services) = self.services() {
            services.attention_seen(&root.id);
        }
        let data = json!({"session": session_id, "root": root.id});
        self.bus.publish("session.seen", data, Publish { durable: false, ..Publish::session(session_id) })?;
        Ok(())
    }
}

fn continuation_response(link: &Value) -> Value {
    json!({"status": "busy", "origin": "continuation", "continuation": link, "reconciled": link["reconciliation"]})
}

fn disk_full() -> CoreError {
    CoreError::Conflict { message: diskspace::refusal_message(), code: Some("disk_full".into()), payload: None }
}

fn worker_continuation() -> CoreError {
    CoreError::conflict("External workers cannot continue without a user message; send a follow-up instead")
}

fn unfinished_conflict(session_id: &str, turn: &str) -> CoreError {
    CoreError::conflict(format!(
        "session {session_id} has unfinished durable turn {turn}; restart the daemon so startup recovery \
         reconciles it before continuing"
    ))
}
