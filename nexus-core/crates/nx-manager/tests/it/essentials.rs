use serde_json::Value;

#[test]
fn prompt_definitions_and_redaction_equal_python() {
    if crate::skip() {
        return;
    }
    let expected = crate::python("prompt_redact.py", &[]);
    assert_eq!(nx_manager::prompt::PROMPT, expected["prompt"].as_str().unwrap());
    assert_eq!(serde_json::to_value(nx_manager::tools::definitions()).unwrap(), expected["definitions"]);
    let corpus: Vec<&str> = expected["corpus"].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect();
    let redacted = expected["redacted"].as_array().unwrap();
    for (i, text) in corpus.iter().enumerate() {
        assert_eq!(&nx_manager::redact::redact(text), redacted[i].as_str().unwrap(), "sample {i}: {text:?}");
    }
}

#[test]
fn unified_state_precedence_matches_python() {
    use nx_manager::state::*;
    let mut session = nx_types::Session {
        id: "s1".into(),
        project_id: "p".into(),
        directory: "/".into(),
        title: "t".into(),
        model: String::new(),
        permission: "allow".into(),
        created: 0.0,
        updated: 0.0,
        effort: None,
        agent: "a".into(),
        parent_id: None,
        parent_call_id: None,
        launched_by: "user".into(),
        disabled_tools: "[]".into(),
        archived: 0,
        revision: 0,
        continued_from: None,
        kind: "user".into(),
        topic: None,
        topic_seq: 0,
        fork: None,
        report_to: None,
        report_pending: 0,
        carried_to: None,
        resume_marker: None,
        last_user_message_at: None,
        run_started_at: None,
    };
    let all_clear = SessionFacts {
        pending_approvals: Some(0),
        pending_questions: Some(0),
        escalations: Some(0),
        failed: Some(false),
        busy: Some(false),
        unread: Some(false),
    };
    assert_eq!(session_state(&session, Some(all_clear)).state, IDLE);
    let mut facts = all_clear;
    facts.unread = Some(true);
    assert_eq!(session_state(&session, Some(facts)).state, FINISHED_UNREAD);
    session.archived = 1;
    assert_eq!(session_state(&session, Some(facts)).state, ARCHIVED);
    facts.busy = Some(true);
    assert_eq!(session_state(&session, Some(facts)).state, WORKING);
    facts.failed = Some(true);
    assert_eq!(session_state(&session, Some(facts)).state, FAILED);
    facts.escalations = Some(1);
    assert_eq!(session_state(&session, Some(facts)).state, BLOCKED);
    facts.pending_questions = Some(1);
    assert_eq!(session_state(&session, Some(facts)).state, NEEDS_ANSWER);
    facts.pending_approvals = Some(1);
    let reading = session_state(&session, Some(facts));
    assert_eq!(reading.state, NEEDS_APPROVAL);
    assert!(reading.needs_attention() && reading.exact());
    // A missing source that could outrank the answer is unknown, never idle.
    facts.failed = None;
    facts.pending_approvals = Some(0);
    facts.pending_questions = Some(0);
    facts.escalations = Some(0);
    facts.busy = Some(false);
    assert_eq!(session_state(&session, Some(facts)).state, UNKNOWN);
    let value: Value = reading.as_dict();
    assert_eq!(value["facts"]["pending_approvals"], 1);
    assert_eq!(value["unavailable"], serde_json::json!([]));
}
