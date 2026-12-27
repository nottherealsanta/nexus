use std::collections::HashMap;
use std::sync::Arc;

use nx_manager::retrieval::{Find, RankingContext, Retriever};
use serde_json::{Value, json};

#[test]
fn ranking_equals_python_on_one_database() {
    if crate::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let db = root.join("nexus.db");
    let expected = crate::python("retrieval.py", &[&db, &root]);
    let store = nx_store::Store::open(&db).unwrap();
    let now = expected["now"].as_f64().unwrap();
    let retriever = Retriever::new(store, Some(Arc::new(move || now)), None);
    let strings = |v: &Value| v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_owned()).collect();
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let states: HashMap<String, String> =
        expected["states"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), text(v).unwrap())).collect();
    let context = &expected["context"];
    for (case, answer) in expected["queries"].as_array().unwrap().iter().zip(expected["answers"].as_array().unwrap()) {
        let mut find = Find {
            query: text(&case["query"]).unwrap_or_default(),
            project: text(&case["project"]),
            state: text(&case["state"]),
            since: case["since"].as_f64(),
            include_archived: case["include_archived"].as_bool().unwrap_or(true),
            widen: case["widen"].as_bool().unwrap_or(true),
            ..Find::default()
        };
        if let Some(limit) = case["limit"].as_i64() {
            find.limit = limit;
        }
        if case["states"] == true {
            find.states = Some(states.clone());
        }
        if case["context"] == true {
            find.context = RankingContext {
                needs_attention: strings(&context["needs_attention"]),
                on_screen_session: text(&context["on_screen_session"]),
                on_screen_project: text(&context["on_screen_project"]),
                recently_discussed: strings(&context["recently_discussed"]),
                project_in_focus: text(&context["project_in_focus"]),
            };
        }
        let got = match retriever.find_sessions(&find) {
            Ok(result) => json!({"result": result.as_dict(true), "lines": result.describe_lines()}),
            Err(error) => json!({"error": error.to_string()}),
        };
        assert_eq!(
            serde_json::to_string_pretty(&got).unwrap(),
            serde_json::to_string_pretty(answer).unwrap(),
            "case {case}"
        );
    }
}
