//! Handoffs: the summary, the continuation session, child carry and automatic handoff (`runtime.py`).
//!
//! The summary and the continuation's first messages are written without yielding between the new session's
//! creation and its first message (`create_session_ready(inline=True)`): no client may see a continuation empty.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use nx_types::{CoreError, CoreResult, EventSink, Message, NewSession, Part, Publish, Session, Text};

use crate::common::{config_values, internal, now};
use crate::handoff_tail::select_tail;
use crate::{InboxItem, Runtime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HandoffRunState {
    Running,
    Stopping,
    Committing,
    Completed,
    Stopped,
    Failed,
}

/// The live control for one handoff attempt; the durable row is the truth after restart.
pub struct HandoffRun {
    pub id: String,
    pub session_id: String,
    pub reason: String,
    pub started_at: f64,
    pub stop_requested: AtomicBool,
    pub provider: CancellationToken,
    state: Mutex<HandoffRunState>,
    done: watch::Sender<bool>,
}

impl HandoffRun {
    pub(crate) fn new(id: String, session_id: String, reason: String, started_at: f64) -> Self {
        let (done, _) = watch::channel(false);
        Self {
            id,
            session_id,
            reason,
            started_at,
            stop_requested: AtomicBool::new(false),
            provider: CancellationToken::new(),
            state: Mutex::new(HandoffRunState::Running),
            done,
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HandoffRunState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn status(&self) -> HandoffRunState {
        *self.state()
    }

    pub(crate) fn is_final(&self) -> bool {
        matches!(self.status(), HandoffRunState::Completed | HandoffRunState::Stopped | HandoffRunState::Failed)
    }

    /// Mark the attempt as stopping; `Some(true)` when it was running, `Some(false)` when already stopping,
    /// `None` when it is already final or committing.
    pub(crate) fn request_stop(&self) -> Option<bool> {
        let mut state = self.state();
        match *state {
            HandoffRunState::Running => {
                *state = HandoffRunState::Stopping;
                self.stop_requested.store(true, Ordering::Release);
                Some(true)
            }
            HandoffRunState::Stopping => {
                self.stop_requested.store(true, Ordering::Release);
                Some(false)
            }
            _ => None,
        }
    }

    pub(crate) fn cancel_provider(&self) {
        self.provider.cancel();
    }

    /// Atomically move to the commit phase unless a stop already won the race.
    pub(crate) fn begin_commit(&self) -> Result<(), HandoffStop> {
        let mut state = self.state();
        if self.stop_requested.load(Ordering::Acquire) || *state != HandoffRunState::Running {
            return Err(HandoffStop);
        }
        *state = HandoffRunState::Committing;
        Ok(())
    }

    pub(crate) fn finish(&self, state: HandoffRunState) {
        debug_assert!(matches!(state, HandoffRunState::Completed | HandoffRunState::Stopped | HandoffRunState::Failed));
        *self.state() = state;
        self.done.send_replace(true);
    }

    pub(crate) async fn wait(&self) {
        let mut done = self.done.subscribe();
        if *done.borrow() {
            return;
        }
        let _ = done.wait_for(|finished| *finished).await;
    }
}

/// Internal control-flow signal: a stop arrived before the new session committed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HandoffStop;

fn stop_conflict() -> CoreError {
    CoreError::Conflict { message: "handoff was stopped".into(), code: Some("handoff_stopped".into()), payload: None }
}

fn is_handoff_stopped(error: &CoreError) -> bool {
    matches!(error, CoreError::Conflict { code: Some(code), .. } if code == "handoff_stopped")
}

fn cancelled_error() -> CoreError {
    CoreError::Internal("CancelledError".into())
}

fn check_cancelled(cancel: Option<&CancellationToken>) -> CoreResult<()> {
    match cancel {
        Some(token) if token.is_cancelled() => Err(cancelled_error()),
        _ => Ok(()),
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_fork(session: &Session) -> bool {
    session.fork.as_deref().is_some_and(|fork| !fork.is_empty())
}

fn set_carried_to(path: &Path, session_id: &str, to: Option<&str>) -> CoreResult<()> {
    let conn = Connection::open(path).map_err(internal)?;
    conn.busy_timeout(Duration::from_secs(5)).map_err(internal)?;
    conn.execute("update session set carried_to = ? where id = ?", params![to, session_id]).map_err(internal)?;
    Ok(())
}

fn set_parent(path: &Path, session_id: &str, to: &str) -> CoreResult<()> {
    let conn = Connection::open(path).map_err(internal)?;
    conn.busy_timeout(Duration::from_secs(5)).map_err(internal)?;
    conn.execute("update session set parent_id = ? where id = ?", params![to, session_id]).map_err(internal)?;
    Ok(())
}

fn candidate_cutoff(path: &Path, session: &Session) -> CoreResult<f64> {
    let conn = Connection::open(path).map_err(internal)?;
    conn.busy_timeout(Duration::from_secs(5)).map_err(internal)?;
    let started: Option<f64> = conn
        .query_row(
            "select started from turn_request where session_id = ? order by started desc, rowid desc limit 1 offset 49",
            [&session.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(internal)?;
    Ok(started.unwrap_or(session.created))
}

#[derive(Clone)]
pub(crate) struct Candidate {
    id: String,
    agent: String,
    title: String,
    state: String,
    child: Session,
    priority: i64,
}

impl Candidate {
    fn value(&self) -> Value {
        json!({
            "id": self.id, "agent": self.agent, "title": self.title, "state": self.state,
            "priority": self.priority,
        })
    }
}

fn carry_entry(child: &Session, state: &str) -> String {
    let agent = if is_fork(child) { "fork" } else { child.agent.as_str() };
    let collapsed = collapse(&child.title);
    let title = if collapsed.is_empty() { "(untitled)".to_owned() } else { collapsed };
    format!("{} ({agent}, \"{title}\", {state})", child.id)
}

impl Runtime {
    /// Switches a continuation keeps: explicit ones that still name something.
    pub fn handoff_disabled(&self, project: &nx_types::Project, session: &Session) -> CoreResult<Vec<String>> {
        let snapshot = self.snapshot_for(session)?;
        let unavailable: std::collections::HashSet<String> =
            snapshot["mcp"]["unavailable"].as_object().into_iter().flat_map(|map| map.keys().cloned()).collect();
        let mut keep: Vec<String> = session.disabled();
        keep.sort();
        let prefix = nx_mcp::DISABLED_PREFIX;
        keep.retain(|entry| !(entry.starts_with(prefix) && unavailable.contains(&entry[prefix.len()..])));
        let valid: std::collections::HashSet<String> =
            self.switchable(Some(project.path.as_str()), Some(project.id.as_str()))?.into_iter().collect();
        Ok(keep.into_iter().filter(|entry| valid.contains(entry)).collect())
    }

    /// Write the summary, then start a new session of the same agent that begins with it.
    pub async fn handoff(&self, session_id: &str, reason: &str) -> CoreResult<Value> {
        self.handoff_with(session_id, reason, false, None).await
    }

    async fn handoff_with(
        &self,
        session_id: &str,
        reason: &str,
        allow_running: bool,
        cancel: Option<&CancellationToken>,
    ) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        if self.worker_ref(&session)?.is_some() {
            return Err(CoreError::conflict(
                "External workers cannot hand off CLI-owned context; start a new sub agent instead",
            ));
        }
        if is_fork(&session) {
            return Err(CoreError::Invalid("a fork cannot be handed off".into()));
        }
        if session.parent_id.is_some() && self.depth(&session)? > 2 {
            return Err(CoreError::Invalid(
                "only a root session or a named sub agent up to depth 2 can be handed off".into(),
            ));
        }
        if self.state().handoffs.contains(session_id) {
            return Err(CoreError::Busy(format!("session {session_id} is already being handed off")));
        }
        self.check_turn_start_with(&session, allow_running, false)?;
        if self.store.db().messages(session_id)?.is_empty() {
            return Err(CoreError::Invalid("this session has no context to hand off".into()));
        }
        let is_child = session.parent_id.is_some();
        let parent = match &session.parent_id {
            Some(parent_id) if is_child => Some(self.session(parent_id)?),
            _ => None,
        };
        let handoff_id = nx_base::ids::new_id("hnd");
        let started_at = now();
        let controller =
            Arc::new(HandoffRun::new(handoff_id.clone(), session_id.to_owned(), reason.to_owned(), started_at));
        {
            let mut state = self.state();
            state.handoff_runs.insert(handoff_id.clone(), controller.clone());
            state.handoffs.insert(session_id.to_owned());
        }
        if let Err(error) = self.store.db().start_handoff(&handoff_id, session_id, reason, started_at) {
            self.state().handoffs.remove(session_id);
            self.state().handoff_runs.remove(&handoff_id);
            return Err(error.into());
        }
        if let Err(error) = self
            .bus
            .apublish(
                "session.handoff_started",
                json!({"session_id": session_id, "handoff_id": handoff_id, "reason": reason, "started_at": started_at}),
                Publish::session(session_id),
            )
            .await
        {
            self.state().handoffs.remove(session_id);
            self.state().handoff_runs.remove(&handoff_id);
            return Err(error);
        }
        let mut created: Option<Session> = None;
        let result = self
            .run_handoff(
                &session,
                &handoff_id,
                reason,
                is_child,
                parent.as_ref(),
                &controller,
                &mut created,
                allow_running,
                cancel,
            )
            .await;
        let outcome = match result {
            Ok(value) => Ok(value),
            Err(error) if is_handoff_stopped(&error) => match self.settle_handoff_stopped(&controller).await {
                Ok(()) => Err(error),
                Err(settle) => Err(settle),
            },
            Err(error) => {
                let message = error.message().to_owned();
                match self.fail_handoff(&controller, &message, created.as_ref()).await {
                    Ok(()) => Err(error),
                    Err(failed) => Err(failed),
                }
            }
        };
        self.state().handoffs.remove(session_id);
        self.state().handoff_runs.remove(&handoff_id);
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_handoff(
        &self,
        session: &Session,
        handoff_id: &str,
        reason: &str,
        is_child: bool,
        parent: Option<&Session>,
        controller: &Arc<HandoffRun>,
        created: &mut Option<Session>,
        allow_running: bool,
        cancel: Option<&CancellationToken>,
    ) -> CoreResult<Value> {
        check_cancelled(cancel)?;
        let session_id = session.id.as_str();
        let settings = config_values()?["context"].clone();
        let old_messages: Vec<Message> =
            self.store.db().messages(session_id)?.into_iter().map(|stored| stored.message).collect();
        let tail = select_tail(
            &old_messages,
            settings["handoff_tail_turns"].as_i64().unwrap_or(3),
            settings["handoff_tail_tokens"].as_i64().unwrap_or(20_000),
        );
        let candidates = self.handoff_candidates(session)?;
        let listed: Vec<Candidate> = candidates.iter().take(30).cloned().collect();
        let listed_values: Vec<Value> = listed.iter().map(Candidate::value).collect();
        let instruction =
            nx_llm::oneshot::handoff_instruction(&listed_values, if tail.messages.is_empty() { 0 } else { tail.turns });
        let (provider, request) = self.oneshot_request(session, &instruction, None, None)?;
        let asking = nx_llm::oneshot::ask(provider.as_ref(), request);
        let result = match cancel {
            Some(token) => tokio::select! {
                biased;
                _ = controller.provider.cancelled() => return Err(stop_conflict()),
                _ = token.cancelled() => return Err(cancelled_error()),
                result = asking => result.map_err(|error| CoreError::Upstream(error.to_string()))?,
            },
            None => tokio::select! {
                biased;
                _ = controller.provider.cancelled() => return Err(stop_conflict()),
                result = asking => result.map_err(|error| CoreError::Upstream(error.to_string()))?,
            },
        };
        self.record_oneshot(session_id, "handoff", &result);
        if controller.stop_requested.load(Ordering::Acquire) {
            return Err(stop_conflict());
        }
        check_cancelled(cancel)?;
        self.check_turn_start_with(&self.session(session_id)?, allow_running, true)?;
        if controller.stop_requested.load(Ordering::Acquire) {
            return Err(stop_conflict());
        }
        check_cancelled(cancel)?;
        let text = result["text"].as_str().unwrap_or_default();
        let parsed = if candidates.is_empty() {
            nx_llm::oneshot::Handoff {
                summary: nx_base::compat::py_strip(text).to_owned(),
                selected: Vec::new(),
                ignored: Vec::new(),
                explicit: true,
            }
        } else {
            let ids: Vec<String> = listed.iter().map(|item| item.id.clone()).collect();
            nx_llm::oneshot::parse_handoff(text, &ids)
        };
        let project = self.project(&session.project_id)?;
        let before_controller = controller.clone();
        let before_create: nx_types::BeforeCreate =
            Box::new(move || before_controller.begin_commit().map_err(|_| stop_conflict()));
        let fields = NewSession {
            title: Some(session.title.clone()),
            model: Some(session.model.clone()).filter(|m| !m.is_empty()),
            permission: Some(session.permission.clone()),
            effort: session.effort.clone(),
            agent: Some(session.agent.clone()),
            parent: if is_child { parent.cloned() } else { None },
            parent_call_id: None,
            launched_by: Some(if is_child { session.launched_by.clone() } else { "user".into() }),
            disabled_tools: Some(self.handoff_disabled(&project, session)?),
            directory: Some(session.directory.clone()),
            continued_from: Some(session_id.to_owned()),
            worktree: false,
        };
        let new_session = match cancel {
            Some(token) => tokio::select! {
                biased;
                _ = token.cancelled() => return Err(cancelled_error()),
                result = self.create_session_ready(&project, fields, Some(before_create), true) => result?,
            },
            None => self.create_session_ready(&project, fields, Some(before_create), true).await?,
        };
        *created = Some(new_session.clone());
        check_cancelled(cancel)?;
        let new_id = new_session.id.as_str();
        if is_child && let Some(carried_to) = &session.carried_to {
            set_carried_to(self.store.path(), new_id, Some(carried_to.as_str()))?;
        }
        let (block, interrupts) =
            self.apply_handoff_carry(session_id, new_id, &listed, &parsed, !candidates.is_empty()).await?;
        check_cancelled(cancel)?;
        let mut summary_text = format!("[Handoff from session {session_id}]\n\n{}", parsed.summary);
        if !block.is_empty() {
            summary_text.push_str("\n\n");
            summary_text.push_str(&block);
        }
        let mut summary_notices: Vec<Value> = Vec::new();
        if tail.messages.is_empty() && tail.omitted == Some("oversized") {
            summary_notices.push(json!({
                "kind": "handoff_tail", "from": session_id, "turns": 0, "omitted": "oversized",
                "tokens": tail.tokens, "limit": settings["handoff_tail_tokens"],
            }));
        }
        let message = Message::new(nx_types::Role::User, vec![Part::Text(Text::new(summary_text))]);
        let stored = self.store.db().append_handoff(new_id, &message, &summary_notices)?;
        self.publish_message(new_id, &stored)?;
        for (index, message) in tail.messages.iter().enumerate() {
            let mut marker = json!({"kind": "handoff_tail", "from": session_id, "turns": tail.turns,
                "steps": tail.steps});
            if tail.partial {
                marker["partial"] = true.into();
            }
            let notices: Vec<Value> = if index == 0 { vec![marker] } else { Vec::new() };
            let copied = self.store.db().append_message(new_id, message, Some("handoff_tail"), &notices)?;
            self.publish_message(new_id, &copied)?;
        }
        if is_child {
            let _lock = self.report_lock.lock().await;
            let old = self.store.db().session(session_id)?;
            let mut route = self.state().notify.shift_remove(session_id);
            if let Some(old) = old.as_ref()
                && (old.report_pending != 0 || old.report_to.is_some())
            {
                if route.is_none() {
                    route = old.report_to.clone();
                }
                self.store.db().set_report_pending(session_id, None)?;
            }
            if let Some(route) = route.filter(|route| !route.is_empty()) {
                self.route_report(new_id, &route)?;
            }
        }
        let data = json!({"from": session_id, "to": new_id, "reason": reason, "usage": result["usage"],
            "handoff_id": handoff_id});
        check_cancelled(cancel)?;
        self.bus.apublish("session.handoff", data.clone(), Publish::session(session_id)).await?;
        check_cancelled(cancel)?;
        for child_id in &interrupts {
            self.interrupt(child_id, Some("not carried across handoff")).await?;
        }
        check_cancelled(cancel)?;
        let started = if is_child {
            self.prompt(
                new_id,
                crate::prompt::Prompt {
                    text: "Continue the task from the handoff above.".into(),
                    ..Default::default()
                },
            )
            .map(|_| ())
        } else {
            self.continue_session(new_id, None).map(|_| ())
        };
        if let Err(error) = started {
            match &error {
                CoreError::Busy(_) | CoreError::Conflict { .. } | CoreError::Invalid(_) => {
                    self.bus
                        .apublish(
                            "session.handoff_failed",
                            json!({"session_id": new_id, "reason": reason, "handoff_id": handoff_id,
                                "error": format!("the new session did not start: {error}")}),
                            Publish::session(new_id),
                        )
                        .await?;
                }
                _ => return Err(error),
            }
        }
        // Python does these without yielding; here another thread must not see an idle session with a running handoff.
        self.store.db().update_handoff(handoff_id, "completed", None, Some(now()), Some(new_id), None)?;
        self.state().handoffs.remove(session_id);
        if let Some(services) = self.services()
            && let Err(error) = services.ticket_handoff(session_id, new_id)
        {
            tracing::warn!("ticket handoff link {session_id} -> {new_id}: {error:?}");
        }
        // Its running jobs now count on the continuation, so the old row must drop them.
        if self.jobs.running().iter().any(|job| matches!(self.job_session(job), Ok(Some(id)) if id == new_id)) {
            self.publish_running_shells(session_id);
        }
        self.flush_deferred_reports(session_id).await?;
        controller.finish(HandoffRunState::Completed);
        let mut out = data.as_object().cloned().unwrap_or_default();
        out.insert("session".into(), self.session_json(&new_session)?);
        out.insert("summary".into(), result["text"].clone());
        Ok(Value::Object(out))
    }

    pub(crate) async fn settle_handoff_stopped(&self, controller: &HandoffRun) -> CoreResult<()> {
        if controller.is_final() {
            return Ok(());
        }
        let stopped_at = now();
        self.state().handoffs.remove(&controller.session_id);
        self.store.db().update_handoff(&controller.id, "stopped", Some(stopped_at), Some(stopped_at), None, None)?;
        self.bus
            .apublish(
                "session.handoff_stopped",
                json!({"handoff_id": controller.id, "started_at": controller.started_at,
                    "stopped_at": stopped_at}),
                Publish::session(&controller.session_id),
            )
            .await?;
        self.flush_deferred_reports(&controller.session_id).await?;
        controller.finish(HandoffRunState::Stopped);
        Ok(())
    }

    pub(crate) async fn fail_handoff(
        &self,
        controller: &HandoffRun,
        error: &str,
        created: Option<&Session>,
    ) -> CoreResult<()> {
        if controller.is_final() {
            return Ok(());
        }
        let error = if error.is_empty() { "error" } else { error };
        self.state().handoffs.remove(&controller.session_id);
        self.store.db().update_handoff(
            &controller.id,
            "failed",
            None,
            Some(now()),
            created.map(|session| session.id.as_str()),
            Some(error),
        )?;
        self.bus
            .apublish(
                "session.handoff_failed",
                json!({"session_id": controller.session_id, "reason": controller.reason, "error": error,
                    "handoff_id": controller.id}),
                Publish::session(&controller.session_id),
            )
            .await?;
        self.flush_deferred_reports(&controller.session_id).await?;
        controller.finish(HandoffRunState::Failed);
        Ok(())
    }

    /// Return the public representation of a persisted handoff row.
    pub fn handoff_truth(&self, row: &Value) -> CoreResult<Value> {
        let status = row["status"].as_str().unwrap_or_default();
        match status {
            "completed" => {
                let mut payload = json!({"id": row["id"], "status": "completed"});
                if let Some(to_session) = row["to_session_id"].as_str().filter(|id| !id.is_empty())
                    && let Some(session) = self.store.db().session(to_session)?
                {
                    payload["session"] = self.session_json(&session)?;
                }
                Ok(payload)
            }
            "failed" => {
                let mut payload = json!({"id": row["id"], "status": "failed"});
                if let Some(error) = row.get("error").filter(|error| truthy(Some(error))) {
                    payload["error"] = error.clone();
                }
                Ok(payload)
            }
            _ => Ok(json!({"id": row["id"], "status": "stopped"})),
        }
    }

    /// Cancel one user-started handoff before it commits, or report how it already ended.
    pub async fn stop_handoff(&self, session_id: &str, handoff_id: &str) -> CoreResult<Value> {
        self.session(session_id)?;
        let Some(row) = self.store.db().handoff(handoff_id)? else {
            return Err(CoreError::NotFound(format!("no handoff {handoff_id} on session {session_id}")));
        };
        if row.get("session_id").and_then(Value::as_str) != Some(session_id) {
            return Err(CoreError::NotFound(format!("no handoff {handoff_id} on session {session_id}")));
        }
        if row.get("reason").and_then(Value::as_str) != Some("user") {
            return Err(CoreError::Conflict {
                message: "automatic handoffs cannot be stopped".into(),
                code: Some("handoff_auto".into()),
                payload: None,
            });
        }
        let status = row.get("status").and_then(Value::as_str).unwrap_or_default();
        if status == "removed" {
            return Ok(json!({"id": handoff_id, "status": "stopped"}));
        }
        if matches!(status, "stopped" | "completed" | "failed") {
            return self.handoff_truth(&Value::Object(row));
        }
        let controller = self.state().handoff_runs.get(handoff_id).cloned();
        let Some(controller) = controller else {
            let stopped_at = now();
            let fields = json!({"handoff_id": handoff_id}).as_object().cloned().unwrap_or_default();
            if !self.store.db().has_event("session.handoff_stopped", &fields, Some(session_id))? {
                self.bus
                    .apublish(
                        "session.handoff_stopped",
                        json!({"handoff_id": handoff_id, "started_at": row.get("started_at"), "stopped_at": stopped_at}),
                        Publish::session(session_id),
                    )
                    .await?;
            }
            self.store.db().update_handoff(handoff_id, "stopped", Some(stopped_at), Some(stopped_at), None, None)?;
            self.state().handoffs.remove(session_id);
            return Ok(json!({"id": handoff_id, "status": "stopped"}));
        };
        if controller.request_stop() == Some(true) {
            let updated = self.store.db().update_handoff(handoff_id, "stopping", None, None, None, None);
            let published = if updated.is_ok() {
                self.bus
                    .apublish(
                        "session.handoff_stopping",
                        json!({"handoff_id": handoff_id}),
                        Publish::session(session_id),
                    )
                    .await
            } else {
                Ok(Value::Null)
            };
            controller.cancel_provider();
            updated?;
            published?;
        }
        controller.wait().await;
        let Some(final_row) = self.store.db().handoff(handoff_id)? else {
            return Ok(json!({"id": handoff_id, "status": "stopped"}));
        };
        self.handoff_truth(&Value::Object(final_row))
    }

    /// Forget a stopped handoff; completed/failed/running ones cannot be removed.
    pub fn remove_handoff(&self, session_id: &str, handoff_id: &str) -> CoreResult<Value> {
        self.session(session_id)?;
        let Some(row) = self.store.db().handoff(handoff_id)? else {
            return Err(CoreError::NotFound(format!("no handoff {handoff_id} on session {session_id}")));
        };
        if row.get("session_id").and_then(Value::as_str) != Some(session_id) {
            return Err(CoreError::NotFound(format!("no handoff {handoff_id} on session {session_id}")));
        }
        if row.get("reason").and_then(Value::as_str) != Some("user") {
            return Err(CoreError::Conflict {
                message: "automatic handoffs cannot be removed".into(),
                code: Some("handoff_auto".into()),
                payload: None,
            });
        }
        let status = row.get("status").and_then(Value::as_str).unwrap_or_default();
        if status == "removed" {
            return Ok(json!({"id": handoff_id, "status": "removed"}));
        }
        if status != "stopped" {
            return Err(CoreError::Conflict {
                message: "only a stopped handoff can be removed".into(),
                code: Some("handoff_not_stopped".into()),
                payload: None,
            });
        }
        let fields = json!({"handoff_id": handoff_id}).as_object().cloned().unwrap_or_default();
        if !self.store.db().has_event("session.handoff_removed", &fields, Some(session_id))?
            && let Err(error) = self.bus.publish(
                "session.handoff_removed",
                json!({"handoff_id": handoff_id}),
                Publish::session(session_id),
            )
        {
            tracing::warn!("publishing handoff removal: {error}");
        }
        self.store.db().update_handoff(handoff_id, "removed", None, Some(now()), None, None)?;
        Ok(json!({"id": handoff_id, "status": "removed"}))
    }

    /// Owned children worth offering the model at a handoff, most important first.
    pub(crate) fn handoff_candidates(&self, session: &Session) -> CoreResult<Vec<Candidate>> {
        let cutoff = candidate_cutoff(self.store.path(), session)?;
        let mut items: Vec<Candidate> = Vec::new();
        for child in self.owned_children(&session.id)? {
            let running = self.has_turn(&child.id);
            let pending = child.report_pending != 0 || self.state().notify.contains_key(&child.id);
            let active =
                self.store.db().last_activity(&child.id)?.filter(|at| *at != 0.0).unwrap_or(child.updated) >= cutoff;
            if !(running || pending || active) {
                continue;
            }
            let state = if running {
                "running"
            } else if pending {
                "idle, report pending"
            } else {
                "idle"
            };
            let agent = if is_fork(&child) { "fork".to_owned() } else { child.agent.clone() };
            let collapsed = collapse(&child.title);
            let title = if collapsed.is_empty() { "(untitled)".to_owned() } else { collapsed };
            items.push(Candidate {
                id: child.id.clone(),
                agent,
                title,
                state: state.into(),
                priority: if running {
                    0
                } else if pending {
                    1
                } else {
                    2
                },
                child,
            });
        }
        items.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| b.child.updated.total_cmp(&a.child.updated))
                .then_with(|| a.child.created.total_cmp(&b.child.created))
        });
        Ok(items)
    }

    /// Move carried routes, record carries, clear dropped reports and name children to interrupt.
    pub(crate) async fn apply_handoff_carry(
        &self,
        old_id: &str,
        new_id: &str,
        listed: &[Candidate],
        parsed: &nx_llm::oneshot::Handoff,
        had_candidates: bool,
    ) -> CoreResult<(String, Vec<String>)> {
        let is_root = self.store.db().session(old_id)?.is_some_and(|session| session.parent_id.is_none());
        if is_root {
            self.kernels.move_shared(old_id, new_id).await;
        }
        if !had_candidates {
            return Ok((String::new(), Vec::new()));
        }
        let candidate_ids: std::collections::HashSet<&str> = listed.iter().map(|item| item.id.as_str()).collect();
        let mut carried_lines: Vec<String> = Vec::new();
        let mut not_carried_lines: Vec<String> = Vec::new();
        let mut ignored = parsed.ignored.clone();
        let mut interrupts: Vec<String> = Vec::new();
        let defaulted = !parsed.explicit;
        {
            let _lock = self.report_lock.lock().await;
            let children = self.owned_children(old_id)?;
            let by_id: std::collections::HashSet<&str> = children.iter().map(|child| child.id.as_str()).collect();
            let deferred: std::collections::HashSet<String> =
                self.state().deferred_reports.get(old_id).into_iter().flatten().cloned().collect();
            let chosen: std::collections::HashSet<String> = if defaulted {
                children
                    .iter()
                    .filter(|child| {
                        self.has_turn(&child.id)
                            || child.report_pending != 0
                            || self.state().notify.contains_key(&child.id)
                    })
                    .map(|child| child.id.clone())
                    .collect()
            } else {
                let mut chosen = std::collections::HashSet::new();
                for child_id in &parsed.selected {
                    if by_id.contains(child_id.as_str()) {
                        chosen.insert(child_id.clone());
                    } else if !ignored.contains(child_id) {
                        ignored.push(child_id.clone());
                    }
                }
                chosen
            };
            for child in &children {
                let running = self.has_turn(&child.id) && !deferred.contains(&child.id);
                let pending = child.report_pending != 0 || self.state().notify.contains_key(&child.id);
                let offered = candidate_ids.contains(child.id.as_str());
                if chosen.contains(&child.id) {
                    set_carried_to(self.store.path(), &child.id, Some(new_id))?;
                    if is_root {
                        set_parent(self.store.path(), &child.id, new_id)?;
                    }
                    if pending {
                        self.route_report(&child.id, new_id)?;
                    }
                    let state = if running {
                        "running"
                    } else if pending {
                        "idle, report pending"
                    } else {
                        "idle"
                    };
                    carried_lines.push(carry_entry(child, state));
                } else {
                    if child.carried_to.is_some() {
                        set_carried_to(self.store.path(), &child.id, None)?;
                    }
                    if running || pending || offered {
                        if pending || running {
                            self.state().notify.shift_remove(&child.id);
                            self.store.db().set_report_pending(&child.id, None)?;
                        }
                        let state = if running {
                            interrupts.push(child.id.clone());
                            "running → interrupted"
                        } else if pending {
                            "idle → report dropped"
                        } else {
                            "idle"
                        };
                        not_carried_lines.push(carry_entry(child, state));
                    }
                }
            }
        }
        let mut lines: Vec<String> = Vec::new();
        if defaulted {
            lines.push(
                "Carry line missing or unparsable: carried every running sub agent and every sub agent with an \
                 undelivered report."
                    .into(),
            );
        }
        if carried_lines.is_empty() {
            lines.push("Sub agents carried: none".into());
        } else {
            lines.push(format!("Sub agents carried: {}", carried_lines.join(", ")));
        }
        if !not_carried_lines.is_empty() {
            lines.push(format!("Not carried: {}", not_carried_lines.join(", ")));
        }
        if !ignored.is_empty() {
            lines.push(format!("Ignored (not a candidate): {}", ignored.join(", ")));
        }
        Ok((lines.join("\n"), interrupts))
    }

    /// Automatic handoff after a turn leaves the session near the window limit; never raises for a busy session.
    pub async fn auto_handoff(&self, session_id: &str) -> bool {
        self.auto_handoff_with(session_id, false, None).await
    }

    /// A named child's automatic handoff runs inside its own turn task, so that turn's registration is allowed.
    pub(crate) async fn auto_handoff_current(&self, session_id: &str, cancel: &CancellationToken) -> bool {
        self.auto_handoff_with(session_id, true, Some(cancel)).await
    }

    async fn auto_handoff_with(
        &self,
        session_id: &str,
        allow_running: bool,
        cancel: Option<&CancellationToken>,
    ) -> bool {
        let settings = match config_values() {
            Ok(values) => values["context"].clone(),
            Err(error) => {
                tracing::warn!("automatic handoff of {session_id}: {error}");
                return false;
            }
        };
        let session = match self.store.db().session(session_id) {
            Ok(Some(session)) => session,
            Ok(None) => return false,
            Err(error) => {
                tracing::warn!("automatic handoff of {session_id}: {error}");
                return false;
            }
        };
        if session.archived != 0
            || session.kind != "user"
            || session.fork.as_deref().is_some_and(|fork| !fork.is_empty())
            || self.state().handoffs.contains(session_id)
        {
            return false;
        }
        let is_child = session.parent_id.is_some();
        if is_child && !matches!(self.depth(&session), Ok(depth) if depth <= 2) {
            return false;
        }
        let model = match self.session_json(&session) {
            Ok(json) => json["model"].as_str().map(str::to_owned),
            Err(error) => {
                tracing::warn!("automatic handoff of {session_id}: {error}");
                return false;
            }
        };
        let Some(model) = model else { return false };
        let used = match self.measured_input(session_id, &model) {
            Ok(Some(used)) => used,
            Ok(None) => return false,
            Err(error) => {
                tracing::warn!("automatic handoff of {session_id}: {error}");
                return false;
            }
        };
        if is_child {
            let tokens = settings["child_handoff_tokens"].as_f64().unwrap_or(0.0);
            let percent = settings["child_handoff_percent"].as_f64().unwrap_or(0.0);
            if !(tokens != 0.0 && used as f64 >= tokens) {
                if percent == 0.0 {
                    return false;
                }
                let Some(window) = self.window_for(&model).await.filter(|window| *window > 0) else {
                    return false;
                };
                if (used as f64) * 100.0 < percent * window as f64 {
                    return false;
                }
            }
        } else {
            let percent = settings["handoff_percent"].as_f64().unwrap_or(0.0);
            if percent == 0.0 {
                return false;
            }
            let Some(window) = self.window_for(&model).await.filter(|window| *window > 0) else {
                return false;
            };
            if (used as f64) * 100.0 < percent * window as f64 {
                return false;
            }
        }
        match self.handoff_with(session_id, "auto", allow_running, cancel).await {
            Ok(_) => true,
            Err(
                CoreError::Busy(_)
                | CoreError::Conflict { .. }
                | CoreError::NotFound(_)
                | CoreError::Upstream(_)
                | CoreError::Invalid(_),
            ) => false,
            Err(CoreError::Internal(message)) if message == "CancelledError" => false,
            Err(error) => {
                tracing::warn!("automatic handoff of {session_id} failed: {error}");
                false
            }
        }
    }

    /// Give the continuation what reached a session as it handed off: notices and queued messages.
    pub(crate) fn move_to_continuation(&self, session_id: &str, leftover: Vec<InboxItem>) -> CoreResult<()> {
        let Some(head) = self.continuation_head(session_id)? else { return Ok(()) };
        if head.id == session_id {
            return Ok(());
        }
        for item in leftover {
            let (text, notices): (String, Vec<Map<String, Value>>) = match item {
                InboxItem::Text(text) => (text, Vec::new()),
                InboxItem::Notice(notice) => {
                    let metadata = notice.metadata.into_iter().collect::<Vec<_>>();
                    (notice.text, metadata)
                }
            };
            self.notify_session(&head.id, &text, notices, true)?;
        }
        let moved = self.inputs.list(Some(session_id), None)?;
        if moved.is_empty() {
            return Ok(());
        }
        self.inputs.transfer(session_id, &head.id)?;
        for item in &moved {
            self.bus.publish("input.removed", item.clone(), Publish::session(session_id))?;
            let id = item["id"].as_str().unwrap_or_default();
            let updated = self.inputs.get(&head.id, id)?;
            self.bus.publish("input.added", updated, Publish::session(&head.id))?;
        }
        let queued = self.inputs.queued(&head.id)?;
        if let Some(first) = queued.first()
            && !self.has_turn(&head.id)
        {
            self.start_input(&head.id, first, true)?;
        }
        Ok(())
    }
}
