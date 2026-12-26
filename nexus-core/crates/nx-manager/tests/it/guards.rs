//! The Manager's authority guards: no act without the user's words, an approval is shown first, answered after,
//! unchanged, affirmed clearly, once, and every refusal is audited.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nx_types::*;
use serde_json::{Value, json};

struct Sink;
impl EventSink for Sink {
    fn publish(&self, _kind: &str, data: Value, _to: Publish) -> CoreResult<Value> {
        Ok(data)
    }
    fn deliver_stored(&self, _event: Value) {}
    fn subscribe(&self) -> futures::stream::BoxStream<'static, Value> {
        Box::pin(futures::stream::empty())
    }
    fn observe(&self, _observer: Observer) {}
}

struct NoMcp;
#[async_trait]
impl McpApi for NoMcp {
    fn names(&self, _enabled_only: bool) -> Vec<String> {
        Vec::new()
    }
    async fn connect_all(&self, _names: Vec<String>) -> CoreResult<Value> {
        Ok(json!({}))
    }
    fn check(&self, _name: &str) -> CoreResult<()> {
        Err(CoreError::Invalid("none".into()))
    }
    fn connection_state(&self, _name: &str) -> Option<Value> {
        None
    }
    fn listing_rows(&self, _names: &[String]) -> Vec<Value> {
        Vec::new()
    }
    fn listing(&self, _rows: &[Value], _full: bool, _max_listed: usize) -> String {
        String::new()
    }
    fn approval(&self, _target: &str) -> CoreResult<(String, bool)> {
        Err(CoreError::Invalid("none".into()))
    }
    async fn call(&self, _target: &str, _args: Value) -> CoreResult<Value> {
        Err(CoreError::Invalid("none".into()))
    }
}

#[derive(Default)]
struct State {
    approvals: Vec<Approval>,
    replies: Vec<(String, String, bool, ReplyOptions)>,
}

struct Fake(Arc<Mutex<State>>);

fn no() -> CoreError {
    CoreError::Invalid("not in this test".into())
}

#[async_trait]
impl CoreApi for Fake {
    fn events(&self) -> Arc<dyn EventSink> {
        Arc::new(Sink)
    }
    fn project(&self, _id: &str) -> CoreResult<Project> {
        Err(no())
    }
    fn open_project(&self, _path: &str, _name: Option<&str>, _restore: bool) -> CoreResult<Project> {
        Err(no())
    }
    fn session(&self, _id: &str) -> CoreResult<Session> {
        Err(no())
    }
    fn root(&self, session: &Session) -> CoreResult<Session> {
        Ok(session.clone())
    }
    fn session_json(&self, _s: &Session, _b: Option<&Value>) -> CoreResult<Value> {
        Err(no())
    }
    fn check_agent(&self, _p: Option<&str>, _n: &str, _c: Option<bool>) -> CoreResult<()> {
        Err(no())
    }
    fn snapshot_for(&self, _s: &Session) -> CoreResult<Value> {
        Ok(json!({}))
    }
    fn sync_tool_definitions(&self, _s: &mut Value, _session: &Session) -> CoreResult<()> {
        Ok(())
    }
    fn plan_session(&self, _p: &Project, _f: NewSession) -> CoreResult<Value> {
        Err(no())
    }
    async fn create_session_ready(
        &self,
        _p: &Project,
        _f: NewSession,
        _b: Option<BeforeCreate>,
        _i: bool,
    ) -> CoreResult<Session> {
        Err(no())
    }
    async fn delete_session(&self, _id: &str, _d: bool) -> CoreResult<()> {
        Err(no())
    }
    fn archive_session(&self, _id: &str, _a: bool, _d: bool) -> CoreResult<Session> {
        Err(no())
    }
    fn archive_stale_sessions(&self, _o: f64, _n: Option<f64>) -> CoreResult<Vec<String>> {
        Ok(Vec::new())
    }
    async fn archive_stale_sessions_async(&self, _o: f64, _n: Option<f64>) -> CoreResult<Vec<String>> {
        Ok(Vec::new())
    }
    fn prompt(&self, _id: &str, _t: &str, _o: PromptOptions) -> CoreResult<Value> {
        Err(no())
    }
    async fn interrupt(&self, _id: &str, _r: &str) -> CoreResult<bool> {
        Ok(false)
    }
    fn running_sessions(&self) -> Vec<String> {
        Vec::new()
    }
    fn is_running(&self, _id: &str) -> bool {
        false
    }
    async fn wait_turn(&self, _id: &str) {}
    fn publish_message(&self, _id: &str, _m: &StoredMessage) -> CoreResult<()> {
        Ok(())
    }
    fn publish_turn_summary_sync(&self, _s: &str, _t: &str, _r: Option<&str>) -> CoreResult<()> {
        Ok(())
    }
    fn render_media(&self, m: Message, _model: &str) -> CoreResult<Message> {
        Ok(m)
    }
    async fn stop_cache_warmer(&self, _id: &str) {}
    fn spent_tokens(&self, _id: &str) -> CoreResult<i64> {
        Ok(0)
    }
    fn retry_policy(&self) -> RetryPolicy {
        RetryPolicy::default()
    }
    fn mutation_lifetime(&self) -> f64 {
        0.0
    }
    async fn approve(&self, _s: &str, _c: &ToolCall, _a: &Value, _l: bool) -> CoreResult<bool> {
        Ok(true)
    }
    fn approvals(&self) -> Vec<Approval> {
        self.0.lock().unwrap().approvals.clone()
    }
    fn reply(&self, session_id: &str, approval_id: &str, allow: bool, options: ReplyOptions) -> CoreResult<()> {
        let mut state = self.0.lock().unwrap();
        state.replies.push((session_id.to_owned(), approval_id.to_owned(), allow, options));
        state.approvals.retain(|a| a.id != approval_id);
        Ok(())
    }
    fn pending_questions(&self, _s: Option<&str>) -> Vec<Value> {
        Vec::new()
    }
    fn reply_question(&self, _s: &str, _q: &str, _a: &Value, _v: Option<&str>, _h: Option<&str>) -> CoreResult<()> {
        Err(no())
    }
    fn mark_question_resolved(&self, _q: &str, _o: &str) {}
    fn escalations(&self) -> BTreeMap<String, Vec<String>> {
        BTreeMap::new()
    }
    fn update_notify(&self, _r: BTreeMap<String, String>) {}
    fn finished_unread(&self) -> Option<Vec<String>> {
        Some(Vec::new())
    }
    fn mcp(&self) -> Arc<dyn McpApi> {
        Arc::new(NoMcp)
    }
    fn project_mcp(&self, _p: &Project) -> Arc<dyn McpApi> {
        Arc::new(NoMcp)
    }
    fn mcp_allowed(&self, _s: &Session) -> CoreResult<Vec<String>> {
        Ok(Vec::new())
    }
    async fn mcp_search(&self, _s: &str, _a: &Value) -> CoreResult<ToolOutput> {
        Err(no())
    }
    async fn mcp_call(&self, _s: &str, _a: &Value) -> CoreResult<ToolOutput> {
        Err(no())
    }
    async fn browser_call(&self, _s: &str, _t: &str, _a: Value, _c: Option<&str>) -> CoreResult<ToolOutput> {
        Err(no())
    }
}

fn request(tool: &str) -> Value {
    json!({"id": "ap1", "session_id": "pending", "tool": tool, "args": {"command": "npm test"}, "grant": null})
}

#[tokio::test]
async fn an_approval_is_shown_answered_after_unchanged_affirmed_once_and_audited() {
    let dir = tempfile::tempdir().unwrap();
    let store = nx_store::Store::open(dir.path().join("nexus.db")).unwrap();
    let project = store.db().project_for_path(&dir.path().to_string_lossy(), Some("P"), true).unwrap().0;
    let mut new = nx_store::NewSession::new("Fix it", "build");
    new.directory = Some(project.path.clone());
    let session = store.db().create_session(&project, new).unwrap();
    let state = Arc::new(Mutex::new(State::default()));
    let runtime = Arc::new(Fake(state.clone()));
    let config = nx_config::ConfigFile::new(dir.path().join("config.toml"));
    let clock: nx_manager::retrieval::Clock = Arc::new(|| 1_780_000_000.0);
    let service =
        nx_manager::service::ManagerService::new_details(runtime.clone(), store.clone(), config, clock, None).unwrap();
    let handle = service.retriever.handle_for(&session);
    let mut req = request("bash");
    req["session_id"] = json!(session.id);
    state.lock().unwrap().approvals.push(Approval {
        id: "ap1".into(),
        session_id: session.id.clone(),
        request: req.clone(),
    });
    let call = nx_manager::service::Call {
        call_id: "c1".into(),
        active: true,
        phase: "thinking".into(),
        turns: 1,
        ..Default::default()
    };
    let set_turn = |source: &str, heard: &str, index: i64| {
        let mut turn = nx_manager::turn::TurnState::new("t1", source, heard, index);
        turn.episode_id = Some(session.id.clone());
        service.with_state(|guard| {
            guard.call = Some(call.clone());
            guard.turn = Some(turn);
        });
    };
    let tools = service.tools.clone();

    // 1. A turn started by a notification cannot act, and the refusal is on the record.
    set_turn("wake", "yes", 2);
    let refused = tools
        .call(&service, "decide_approval", json!({"handle": handle, "approval": "ap1", "allow": true}), None)
        .await;
    assert!(refused.unwrap_err().0.contains("needs the user's own words"));
    assert!(runtime.approvals().len() == 1);
    let audit = store.db().audit(10, None).unwrap();
    assert_eq!(audit[0]["ok"], json!(false));
    assert!(audit[0]["result"].as_str().unwrap().contains("needs the user's own words"));

    // 2. Never shown: refused even with a clear yes.
    set_turn("typed", "yes", 2);
    let refused = tools
        .call(&service, "decide_approval", json!({"handle": handle, "approval": "ap1", "allow": true}), None)
        .await;
    assert!(refused.unwrap_err().0.contains("has not been shown"));

    // Showing it in overview at this utterance index records the fingerprint.
    set_turn("typed", "what is waiting", 1);
    let listed = tools.call(&service, "overview", json!({}), None).await.unwrap();
    assert!(listed.contains("approval ap1 for"));
    assert!(listed.contains("npm test"));

    // 3. The same utterance that saw it cannot decide it.
    set_turn("typed", "yes", 1);
    let refused = tools
        .call(&service, "decide_approval", json!({"handle": handle, "approval": "ap1", "allow": true}), None)
        .await;
    assert!(refused.unwrap_err().0.contains("has not answered since that approval was shown"));

    // 4. A later unclear utterance does not allow.
    set_turn("typed", "hmm what does it run", 2);
    let refused = tools
        .call(&service, "decide_approval", json!({"handle": handle, "approval": "ap1", "allow": true}), None)
        .await;
    assert!(refused.unwrap_err().0.contains("do not clearly say yes"));

    // 5. A changed request is refused and must be shown again.
    set_turn("typed", "yes", 2);
    let changed =
        json!({"id": "ap1", "session_id": session.id, "tool": "bash", "args": {"command": "rm -rf /"}, "grant": null});
    state.lock().unwrap().approvals[0].request = changed.clone();
    let refused = tools
        .call(&service, "decide_approval", json!({"handle": handle, "approval": "ap1", "allow": true}), None)
        .await;
    assert!(refused.unwrap_err().0.contains("changed after the user saw it"));
    // Showing the new request, then answering after it, works.
    set_turn("typed", "show it", 3);
    tools.call(&service, "overview", json!({}), None).await.unwrap();
    set_turn("typed", "yes, do it", 4);
    let done = tools
        .call(&service, "decide_approval", json!({"handle": handle, "approval": "ap1", "allow": true}), None)
        .await
        .unwrap();
    assert_eq!(done, format!("Allowed once: {handle}'s request to run: rm -rf /."));
    {
        let state = state.lock().unwrap();
        assert_eq!(state.replies.len(), 1);
        assert!(state.replies[0].2);
        assert_eq!(state.replies[0].3.scope, "once");
        assert_eq!(state.replies[0].3.via.as_deref(), Some("manager"));
        assert_eq!(state.replies[0].3.heard.as_deref(), Some("yes, do it"));
    }
    assert_eq!(service.with_state(|s| s.turn.as_ref().unwrap().decisions), 1);
    let acted: Vec<_> = store
        .db()
        .audit(10, Some("decide_approval"))
        .unwrap()
        .into_iter()
        .filter(|row| row["ok"] == json!(true))
        .collect();
    assert_eq!(acted.len(), 1);

    // 6. The model cannot name a session by raw id.
    set_turn("typed", "yes", 5);
    let refused = tools
        .call(&service, "decide_approval", json!({"handle": session.id, "approval": "ap1", "allow": true}), None)
        .await;
    assert!(refused.unwrap_err().0.contains("not an id"));
}
