//! Stage cards (docs/manager.md 10.4 and 10.7): bounded shapes, one card at a time, row numbers the user saw.

use nx_manager::stage::{self, BOARD_ROWS, SESSION_ROWS, Stage};
use serde_json::json;

fn row() -> serde_json::Value {
    json!({"session_id": "ses_1", "handle": "auth-refactor", "title": "Auth refactor",
           "project": "nexus", "state": "working"})
}

#[test]
fn a_board_has_exactly_the_contract_shape_and_numbers_rows_across_columns() {
    let body =
        stage::board(&json!({"needs_you": [row()], "running": [row(), row()], "finished": [row()]}), None, BOARD_ROWS);
    let keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys.len(), 3);
    assert!(keys.contains(&"type") && keys.contains(&"columns") && keys.contains(&"more"));
    assert_eq!(body["type"], "board");
    let columns = body["columns"].as_object().unwrap();
    assert_eq!(columns.len(), 3);
    let numbers: Vec<i64> = ["needs_you", "running", "finished"]
        .iter()
        .flat_map(|name| body["columns"][name].as_array().unwrap().iter().map(|r| r["n"].as_i64().unwrap()))
        .collect();
    assert_eq!(numbers, vec![1, 2, 3, 4]);
    let first = body["columns"]["needs_you"][0].as_object().unwrap();
    let keys: Vec<&str> = first.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["n", "session_id", "handle", "title", "project", "state"]);
    assert_eq!(body["more"], json!({"needs_you": 0, "running": 0, "finished": 0}));
    assert_eq!(stage::board(&json!({}), Some("nexus"), BOARD_ROWS)["project"], "nexus");
}

#[test]
fn a_board_column_is_bounded_and_says_how_many_more() {
    let items: Vec<_> = (0..7)
        .map(|i| {
            let mut r = row();
            r["session_id"] = json!(format!("s{i}"));
            r
        })
        .collect();
    let body = stage::board(&json!({"running": items}), None, BOARD_ROWS);
    assert_eq!(body["columns"]["running"].as_array().unwrap().len(), BOARD_ROWS);
    assert_eq!(body["more"]["running"], 3);
}

#[test]
fn a_sessions_card_is_bounded_and_carries_why() {
    let items: Vec<_> = (0..12)
        .map(|i| {
            let mut r = row();
            r["session_id"] = json!(format!("s{i}"));
            r["why"] = json!("title match");
            r
        })
        .collect();
    let body = stage::sessions(&items, SESSION_ROWS, 0);
    let keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    assert!(keys.contains(&"type") && keys.contains(&"rows") && keys.contains(&"more"));
    assert_eq!(body["rows"].as_array().unwrap().len(), SESSION_ROWS);
    assert_eq!(body["more"], 4);
    assert_eq!(body["rows"][0]["why"], "title match");
    let numbers: Vec<u64> = body["rows"].as_array().unwrap().iter().map(|r| r["n"].as_u64().unwrap()).collect();
    assert_eq!(numbers, (1..=8).collect::<Vec<_>>());
}

#[test]
fn an_approval_card_shows_the_exact_command_from_the_request() {
    let request = json!({"id": "per_1", "tool": "bash", "args": {"command": "alembic upgrade head\nrm -rf /tmp/x"}});
    let body = stage::approval("ses_1", "auth-refactor", "per_1", &request);
    let keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys.len(), 7);
    for k in ["type", "session_id", "handle", "approval_id", "summary", "detail", "clipped"] {
        assert!(keys.contains(&k), "missing {k}");
    }
    assert_eq!(body["detail"], "alembic upgrade head\nrm -rf /tmp/x");
    assert_eq!(body["summary"], "run: alembic upgrade head");
    assert_eq!(body["clipped"], false);
    let long = stage::approval("s", "h", "p", &json!({"tool": "bash", "args": {"command": "x".repeat(9000)}}));
    assert_eq!(long["clipped"], true);
    assert!(long["detail"].as_str().unwrap().chars().count() <= stage::APPROVAL_DETAIL_CHARS);
}

#[test]
fn an_approval_for_another_tool_renders_its_arguments() {
    let body = stage::approval("s", "h", "p", &json!({"tool": "write", "args": {"path": "a.txt", "content": "hi"}}));
    assert_eq!(body["summary"], "write: a.txt");
    assert!(body["detail"].as_str().unwrap().contains("\"content\": \"hi\""));
}

#[test]
fn a_question_card_takes_the_first_question_and_says_how_many_follow() {
    let request = json!({"questions": [
        {"id": "a", "question": "Which db?", "options": [{"id": "pg", "label": "Postgres"}]},
        {"id": "b", "question": "Which region?"}
    ]});
    let body = stage::question("s", "h", &request).unwrap();
    let keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys.len(), 5);
    let text = body["question"].as_str().unwrap();
    assert!(text.starts_with("Which db?"));
    assert!(text.contains("and 1 more question"));
    assert_eq!(body["options"], json!(["Postgres"]));
    assert!(stage::question("s", "h", &json!({"questions": []})).is_err());
}

#[test]
fn a_diagram_is_refused_when_too_long_rather_than_cut_in_half() {
    assert_eq!(
        stage::diagram(Some(&json!("```mermaid\nflowchart TD\n  A --> B\n```"))).unwrap(),
        json!({"type": "diagram", "source": "flowchart TD\n  A --> B", "clipped": false})
    );
    let long = format!("flowchart TD\n{}", "  A --> B\n".repeat(1000));
    let err = stage::diagram(Some(&json!(long))).unwrap_err();
    assert!(err.0.contains("limit"), "{}", err.0);
    assert!(stage::diagram(Some(&json!("  "))).is_err());
}

#[test]
fn an_excerpt_and_a_note_are_clipped_with_a_flag() {
    let body = stage::excerpt("h", "s", &"word ".repeat(1000)).unwrap();
    let keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    assert!(
        keys.contains(&"type")
            && keys.contains(&"handle")
            && keys.contains(&"session_id")
            && keys.contains(&"markdown")
            && keys.contains(&"clipped")
    );
    assert_eq!(body["clipped"], true);
    let markdown = body["markdown"].as_str().unwrap();
    assert!(markdown.chars().count() <= stage::EXCERPT_CHARS && markdown.ends_with('…'));
    assert_eq!(
        stage::note(Some(&json!("short"))).unwrap(),
        json!({"type": "note", "markdown": "short", "clipped": false})
    );
    assert_eq!(stage::note(Some(&json!("x".repeat(5000)))).unwrap()["clipped"], true);
    assert!(stage::note(Some(&json!(""))).is_err());
}

#[test]
fn one_card_at_a_time_and_a_stale_dismiss_changes_nothing() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<bool>::new()));
    let sink = seen.clone();
    let stage = Stage::new(move |card| sink.lock().unwrap().push(card.is_some()));
    let first_body = stage::note(Some(&json!("a"))).unwrap().as_object().unwrap().clone();
    let first = stage.show(stage::finish(first_body, true, Some(&json!("First"))));
    let second_body = stage::note(Some(&json!("b"))).unwrap().as_object().unwrap().clone();
    let second = stage.show(stage::finish(second_body, false, None));
    assert_eq!(*seen.lock().unwrap(), vec![true, true]);
    assert_eq!(first.payload["title"], "First");
    assert!(!second.payload.contains_key("title"));
    assert!(!stage.dismiss(first.id()));
    assert_eq!(stage.payload().unwrap()["id"], second.id());
    assert!(stage.dismiss(second.id()));
    assert!(stage.payload().is_none());
    assert_eq!(*seen.lock().unwrap(), vec![true, true, false]);
    assert_eq!(stage.take_dismissed().as_deref(), Some("note card"));
    assert!(stage.take_dismissed().is_none());
    assert!(!stage.clear());
}

#[test]
fn the_row_a_user_saw_is_found_by_its_number() {
    let stage = Stage::new(|_| {});
    let mut one = row();
    one["session_id"] = json!("a");
    one["handle"] = json!("one");
    let mut two = row();
    two["session_id"] = json!("b");
    two["handle"] = json!("two");
    let body = stage::sessions(&[one, two], SESSION_ROWS, 0);
    stage.show(stage::finish(body.as_object().unwrap().clone(), true, None));
    assert_eq!(stage.row(2).unwrap()["session_id"], "b");
    assert_eq!(stage.row(1).unwrap()["handle"], "one");
    assert!(stage.row(3).is_none());
}
