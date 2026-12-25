//! Prompt, steer, queue, continuation, and bounded session-history reads.
//!
//! Port of `runtime.py`'s `prompt` through `older_history_async`.
use serde_json::{Value, json};
use nx_types::{CoreError, Message, Session};

use crate::Runtime;

type CoreResult<T> = Result<T, CoreError>;

impl Runtime {
    /// Start a turn with text, or queue/steer it. `parts` keeps ready-made labels intact.
    pub fn prompt(
        &self, session_id: &str, text: &str, images: Option<Vec<Value>>, pastes: Option<Vec<Value>>,
        parts: Option<Vec<Value>>, mutation: Option<Value>, mode: &str, typed: bool,
        via: Option<&str>, notices: Vec<Value>, notice: bool,
    ) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        if !matches!(mode, "send" | "steer" | "queue") {
            return Err(CoreError::bad_request("mode must be send, steer or queue"));
        }
        if self.state().closing_sessions.contains(session_id) {
            return Err(CoreError::conflict("session is being deleted"));
        }
        let busy = self.has_turn(session_id);
        let worker = self._worker_ref(&session)?;
        let mode = if worker && mode == "steer" { "queue" } else { mode };
        if mode == "send" || !busy {
            self._check_turn_start(&session, false)?;
        } else if session.archived != 0 {
            return Err(CoreError::conflict("cannot add input to an archived session"));
        }
        if worker && images.as_ref().is_some_and(|v| !v.is_empty()) {
            return Err(CoreError::bad_request("External workers accept text-only assignments; images cannot be sent to this CLI transport"));
        }
        let (text_parts, image_parts, has_text) = self._prompt_parts(text, images, pastes, parts)?;
        if !(has_text && text_parts.iter().any(|part| part.get("text").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty()))) && image_parts.is_empty() {
            return Err(CoreError::bad_request("text or images must not be empty"));
        }
        if busy || mode != "send" {
            let item = self.inputs.add(session_id, mode, &self._prompt_message_parts(&text_parts, has_text, &image_parts)?, mutation.as_ref(), via)?;
            self.bus.publish("input.added", &item, Some(session_id))?;
            if mode == "steer" { self._wake_jobs_for_session(&session)?; }
            if !busy {
                self.inputs.hold(session_id, false)?;
                self._start_input(session_id, &item, false)?;
            }
            return Ok(json!({"input_id": item.get("id"), "mode": mode, "state": "pending"}));
        }
        if session.title == "New session" {
            self._maybe_retitle_prompt(&session, &text_parts, has_text)?;
        }
        let message = self._prompt_message(&text_parts, has_text, &image_parts, parts.is_some())?;
        let turn = self._begin_turn(&session, message, "prompt", mutation, None, None, via, notices, notice, false)?;
        if typed { self.store.record_prompt(session_id, &message)?; }
        Ok(json!({"status":"busy", "turn_id":turn.get("id"), "origin":"prompt"}))
    }

    pub async fn interrupt_prompt(
        &self, session_id: &str, text: &str, images: Option<Vec<Value>>, pastes: Option<Vec<Value>>,
        mutation: Option<Value>, typed: bool, via: Option<&str>, suppress_report: bool,
        start: Option<Box<dyn FnOnce() -> CoreResult<Value> + Send>>,
    ) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        if self.state().closing_sessions.contains(session_id) { return Err(CoreError::conflict("session is being deleted")); }
        let given = start.is_some();
        if !self.has_turn(session_id) {
            return if let Some(start) = start { start() } else {
                self.prompt(session_id, text, images, pastes, None, mutation, "send", typed, via, vec![], false)
            };
        }
        if session.archived != 0 { return Err(CoreError::conflict("cannot add input to an archived session")); }
        if !given && text.trim().is_empty() && images.as_ref().is_none_or(Vec::is_empty) {
            return Err(CoreError::bad_request("text or images must not be empty"));
        }
        if self._worker_ref(&session)? {
            return Err(CoreError::conflict("External-worker turns cannot be interrupted and replaced; queue the message instead"));
        }
        if suppress_report { self._suppress_report_for_interrupt(session_id)?; }
        // Hold first: if the turn ends by itself while we cancel, the queue must not start before this message.
        self.inputs.hold(session_id, true)?;
        self.interrupt(session_id, "interrupt prompt").await?;
        let result = if self.has_turn(session_id) { self.interrupt(session_id, "interrupt prompt").await?; }
        else { false };
        let _ = result;
        let started = if let Some(start) = start { start() } else {
            self.prompt(session_id, text, images, pastes, None, mutation, "send", typed, via, vec![], false)
        };
        let result = match started {
            Ok(value) => value,
            Err(error) => {
                if !self.inputs.list(Some(session_id), None)?.is_empty() {
                    self.bus.publish("input.held", &json!({"session_id":session_id,"held":true}), Some(session_id))?;
                }
                return Err(error);
            }
        };
        if self.inputs.held(session_id)? {
            self.inputs.hold(session_id, false)?;
            self.bus.publish("input.held", &json!({"session_id":session_id,"held":false}), Some(session_id))?;
        }
        let mut result = result;
        if let Some(object) = result.as_object_mut() { object.insert("mode".into(), json!("interrupt")); object.insert("interrupted".into(), json!(true)); }
        Ok(result)
    }

    pub async fn interrupt_input(&self, session_id: &str, input_id: &str, parts: Option<Value>) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        let item = self.inputs.reserve(session_id, input_id)?;
        let running = self.has_turn(session_id);
        let result = async {
            if self._worker_ref(&session)? { return Err(CoreError::conflict("External-worker turns cannot be interrupted and replaced; queue the message instead")); }
            self._check_turn_start(&session, true)?;
            let updated = if let Some(parts) = parts.as_ref() { Some(self.inputs.update(session_id, input_id, None, Some(parts))?) } else { None };
            let selected = updated.as_ref().unwrap_or(&item);
            self.inputs.reserved_remove(input_id);
            let started = self._start_input(session_id, selected, false)?;
            if let Some(updated) = updated.as_ref() { self.bus.publish("input.updated", updated, Some(session_id))?; }
            let mut out = updated.unwrap_or(item);
            out["turn_id"] = started["turn_id"].clone();
            Ok(out)
        }.await;
        self.inputs.reserved_remove(input_id);
        let mut result = result?;
        if self.inputs.held(session_id)? { self.inputs.hold(session_id, false)?; self.bus.publish("input.held", &json!({"session_id":session_id,"held":false}), Some(session_id))?; }
        result["held"] = json!(false); result["mode"] = json!("interrupt"); result["interrupted"] = json!(running);
        Ok(result)
    }

    pub(crate) fn _start_input(&self, session_id: &str, item: &Value, queued: bool) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        self._check_turn_start(&session, false)?;
        let turn = self._begin_turn(&session, self.inputs.message(item)?, "prompt", None, Some(item["id"].as_str().unwrap_or_default().into()), None, None, vec![], false, queued)?;
        Ok(json!({"status":"busy","turn_id":turn.get("id"),"input_id":item.get("id"),"mode":item.get("mode"),"state":"pending"}))
    }

    pub fn release_input(&self, session_id: &str) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        self._check_turn_start(&session, false)?;
        let items = self.inputs.list_read(Some(session_id), None)?;
        let Some(item) = items.first() else { return Err(CoreError::bad_request("no queued input")); };
        self.inputs.check_unclaimed(item["id"].as_str().unwrap_or_default())?;
        self.inputs.hold(session_id, false)?;
        self.bus.publish("input.held", &json!({"session_id":session_id,"held":false}), Some(session_id))?;
        self._start_input(session_id, item, true)
    }

    pub(crate) fn _resume_marker(session: &Session) -> Option<Value> {
        let marker: Value = serde_json::from_str(session.resume_marker.as_deref()?).ok()?;
        (marker.is_object() && marker.get("with").and_then(Value::as_str).is_some()).then_some(marker)
    }

    pub(crate) fn _clear_resume_state(&self, session_id: &str) -> CoreResult<()> {
        let ids = self.store.tree_ids(session_id)?;
        self.store.clear_resume_markers(session_id)?;
        let mut state = self.state();
        for id in ids { state.resume_waiting.remove(&id); }
        Ok(())
    }

    pub(crate) fn _resume_marked_session(&self, session: &Session) -> CoreResult<Value> {
        if let Some(marker) = Self::_resume_marker(session) {
            let route = marker.get("report_to").and_then(Value::as_str).or(session.parent_id.as_deref());
            if let Some(route) = route.filter(|route| self.store.session(route).ok().flatten().is_some()) { self._route_report(&session.id, route)?; }
            self.store.clear_resume_marker(&session.id)?;
        }
        self._begin_continuation(&self.session(&session.id)?, None, None)
    }

    pub(crate) fn _continuation_link(&self, session: &Session) -> CoreResult<Value> {
        if self._worker_ref(session)? { return Err(CoreError::conflict("External workers cannot continue without a user message; send a follow-up instead")); }
        self._check_turn_start(session, false)?;
        let unfinished = self.store.turns_for_session(&session.id)?.into_iter().find(|turn| turn["status"] == "running" || turn["recovery"] == "pending");
        if let Some(turn) = unfinished { return Err(CoreError::conflict(format!("session {} has unfinished durable turn {}; restart the daemon so startup recovery reconciles it before continuing", session.id, turn["id"]))); }
        let mut link = json!({"predecessor":self._predecessor(&session.id)?, "reconciliation":null});
        if let Some(reconciliation) = self._reconcile(&session.id)? {
            self._publish_message(&session.id, &reconciliation["tool_message"])?;
            self._publish_message(&session.id, &reconciliation["notice"])?;
            link["reconciliation"] = reconciliation;
        }
        Ok(link)
    }

    pub(crate) fn _begin_continuation(&self, session: &Session, mutation: Option<Value>, link: Option<Value>) -> CoreResult<Value> {
        let link = match link { Some(link) => link, None => self._continuation_link(session)? };
        let response = json!({"status":"busy","origin":"continuation","continuation":link,"reconciled":link.get("reconciliation")});
        let turn = self._begin_turn(session, self._no_user_message(), "continuation", mutation, None, Some(link), None, vec![], false, false)?;
        let mut out = response; out["turn_id"] = turn["id"].clone(); Ok(out)
    }

    pub(crate) fn _resume_interrupted_descendants(&self, session: &Session, marked: Vec<(Session, Value)>) -> CoreResult<()> {
        let marked_ids: std::collections::HashSet<String> = marked.iter().map(|(child,_)| child.id.clone()).collect();
        let mut waiting: std::collections::HashMap<String,std::collections::HashSet<String>> = Default::default();
        for (child,_) in &marked { if child.parent_id.as_deref() == Some(&session.id) || child.parent_id.as_ref().is_some_and(|id| marked_ids.contains(id)) { if let Some(parent) = &child.parent_id { waiting.entry(parent.clone()).or_default().insert(child.id.clone()); } } }
        { let mut state = self.state(); state.resume_waiting.extend(waiting.clone()); }
        for (child,_) in &marked { if !waiting.values().any(|ids| ids.contains(&child.id)) { self._resume_marked_session(child)?; } }
        if !waiting.contains_key(&session.id) { self._begin_continuation(session, None, None)?; }
        Ok(())
    }

    pub fn continue_session(&self, session_id: &str, mutation: Option<Value>) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        if self.state().resume_waiting.contains_key(session_id) { return Err(CoreError::conflict(format!("session {session_id} is resuming its interrupted sub agents"))); }
        if self._worker_ref(&session)? { return Err(CoreError::conflict("External workers cannot continue without a user message; send a follow-up instead")); }
        self._check_turn_start(&session, false)?;
        self._flush_disk_full_prompt(session_id)?;
        let unfinished = self.store.turns_for_session(session_id)?.into_iter().find(|turn| turn["status"] == "running" || turn["recovery"] == "pending");
        if let Some(turn) = unfinished { return Err(CoreError::conflict(format!("session {session_id} has unfinished durable turn {}; restart the daemon so startup recovery reconciles it before continuing", turn["id"]))); }
        if !self.store.has_messages(session_id)? { return Err(CoreError::bad_request(format!("session {session_id} has no stored messages to continue; send a prompt first (POST /api/session/{session_id}/prompt or `nexus run --session {session_id} \"…\"`)"))); }
        let link = self._continuation_link(&session)?;
        let marked = self.store.descendants(session_id)?.into_iter().filter_map(|child| { let marker = Self::_resume_marker(&child)?; (marker["with"] == session_id).then_some((child,marker)) }).collect::<Vec<_>>();
        if !marked.is_empty() {
            self._resume_interrupted_descendants(&session, marked)?;
            let response = json!({"status":"busy","origin":"continuation","continuation":link,"reconciled":link.get("reconciliation")});
            if let Some(mutation) = mutation { self.record_mutation(&mutation, 202, &response, session_id)?; }
            return Ok(response);
        }
        if let Some(marker) = Self::_resume_marker(&session) {
            let route = marker.get("report_to").and_then(Value::as_str).or(session.parent_id.as_deref());
            if let Some(route) = route.filter(|route| self.store.session(route).ok().flatten().is_some()) { self._route_report(session_id, route)?; }
            self.store.clear_resume_marker(session_id)?;
        }
        self._begin_continuation(&session, mutation, Some(link))
    }

    pub fn turn_summaries(&self, session_id: &str, options: Value) -> CoreResult<Value> {
        let mut page = self.store.turn_summaries(session_id, &options)?;
        self._overlay_live(session_id, page["turns"].as_array_mut().ok_or_else(|| CoreError::internal("turn summaries missing turns"))?);
        Ok(page)
    }

    pub async fn turn_summaries_async(&self, session_id: &str, options: Value) -> CoreResult<Value> {
        let mut page = self.read_session(session_id, move |store| store.turn_summaries(session_id, &options)).await?;
        self._overlay_live(session_id, page["turns"].as_array_mut().ok_or_else(|| CoreError::internal("turn summaries missing turns"))?);
        self.checks_attach(session_id, &mut page["turns"])?;
        Ok(page)
    }

    pub(crate) fn _overlay_live(&self, session_id: &str, turns: &mut [Value]) {
        let live = self._live_partial(session_id);
        if let Some(live) = live { for turn in turns { if let Some(requests)=turn["requests"].as_array_mut() { for request in requests { if request["id"] == live["request_id"] && request["message_id"].is_null() { request["partial"] = live["partial"].clone(); } } } } }
    }

    pub fn open_session(&self, session_id: &str, limit: usize) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        let mut bundle = self.store.open_bundle(session_id, limit)?;
        self._overlay_live(session_id, bundle["turns"].as_array_mut().ok_or_else(|| CoreError::internal("session bundle missing turns"))?);
        Ok(self._open_session_bundle(&session, bundle, false)? )
    }

    pub fn older_history(&self, session_id: &str, before: i64, limit: usize) -> CoreResult<Value> {
        let mut bundle = self.store.older_bundle(session_id, before, limit)?;
        self._overlay_live(session_id, bundle["turns"].as_array_mut().ok_or_else(|| CoreError::internal("history bundle missing turns"))?);
        Ok(bundle)
    }

    pub async fn open_session_async(&self, session_id: &str, limit: usize) -> CoreResult<Value> {
        let mut bundle = self.read_session(session_id, move |store| store.open_bundle(session_id, limit)).await?;
        self._overlay_live(session_id, bundle["turns"].as_array_mut().ok_or_else(|| CoreError::internal("session bundle missing turns"))?);
        self.checks_attach(session_id, &mut bundle["turns"])?;
        Ok(self._open_session_bundle_async(session_id, bundle).await?)
    }

    pub async fn older_history_async(&self, session_id: &str, before: i64, limit: usize) -> CoreResult<Value> {
        let mut bundle = self.read_session(session_id, move |store| store.older_bundle(session_id, before, limit)).await?;
        self._overlay_live(session_id, bundle["turns"].as_array_mut().ok_or_else(|| CoreError::internal("history bundle missing turns"))?);
        Ok(bundle)
    }
}
