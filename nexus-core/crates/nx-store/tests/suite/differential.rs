//! The same database read and maintained by both languages: search ranking, export in both formats, the
//! inspector and one retention pass.

use std::collections::HashSet;
use std::path::Path;

use nx_store::Store;
use nx_store::bus::{Bus, QUEUE_MAX};
use nx_store::export::ExportView;
use nx_store::inspector_data::{Query, inspect, record};
use nx_store::retention::{Retention, Settings};
use serde_json::{Value, json};

use crate::interop::{assert_json, python_script};

const NOW: f64 = 2_000_000_000.0;

fn run(args: &[&str], out: &Path) -> Value {
    python_script("differential.py", args, out)
}

/// The export with the time it was made left out.
fn undated(text: &str, generated: f64) -> String {
    let stamp = nx_base::json::py_float_repr(generated);
    let shown = nx_base::time::utc_seconds(generated);
    // Only the header's: a session made in the same second prints the same text.
    text.replacen(&stamp, "GENERATED", 1).replacen(&shown, "GENERATED_AT", 1)
}

#[test]
fn search_export_inspector_and_retention_agree() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("nexus.db");
    let db_arg = database.to_str().unwrap();
    let out = dir.path().join("out.json");
    let ids = run(&["corpus", db_arg, dir.path().to_str().unwrap()], &out);
    let python = run(&["report", db_arg, &ids.to_string()], &out);

    let store = Store::open(&database).unwrap();
    let root = ids["root"].as_str().unwrap();
    {
        let db = store.db();
        for query in ids["queries"].as_array().unwrap() {
            let query = query.as_str().unwrap();
            let found = json!(db.search(query, None, "include", 30, "user").unwrap());
            assert_json(&found, &python["search"][query], query);
        }
        for view in ["Timing", "Conversation", "Steps", "Requests", "Raw", "Questions"] {
            let query = Query { view: view.into(), now: Some(NOW), ..Query::default() };
            assert_json(&inspect(&db, root, query).unwrap(), &python["inspect"][view], view);
        }
        for (wanted, expected) in ids["records"].as_array().unwrap().iter().zip(python["records"].as_array().unwrap()) {
            let (kind, ident) = (wanted[0].as_str().unwrap(), wanted[1].as_str().unwrap());
            assert!(!expected.is_null(), "{kind}");
            assert_json(&record(&db, root, kind, ident).unwrap().unwrap(), expected, kind);
        }
    }
    for format in ["json", "markdown"] {
        let mut view = ExportView::open(&database, root, "tree", &HashSet::new()).unwrap();
        let generated = view.boundary.generated;
        let mut text = String::new();
        view.stream(format, &mut |chunk| {
            text.push_str(chunk);
            Ok(())
        })
        .unwrap();
        let theirs = &python["exports"][format];
        let expected = undated(theirs["text"].as_str().unwrap(), theirs["generated"].as_f64().unwrap());
        let ours = undated(&text, generated);
        let differs = ours.bytes().zip(expected.bytes()).position(|(a, b)| a != b);
        let around = |s: &str| {
            let at = differs.unwrap_or(0);
            String::from_utf8_lossy(&s.as_bytes()[at.saturating_sub(100)..(at + 100).min(s.len())]).into_owned()
        };
        assert!(ours == expected, "{format} at {differs:?}\n{}\n--- python\n{}", around(&ours), around(&expected));
    }
    store.close();
    drop(store);

    // One retention pass on a copy each.
    let copy = dir.path().join("rust.db");
    std::fs::copy(&database, &copy).unwrap();
    let theirs = run(&["retain", db_arg], &out);
    let store = Store::open(&copy).unwrap();
    let bus = Bus::new(Some(store.clone()), QUEUE_MAX);
    let settings = Settings {
        session_idle_seconds: 100_000.0,
        turn_age_seconds: 100_000.0,
        keep_turns_per_session: 10,
        wire_success_seconds: 3600.0,
        wire_failure_seconds: 1e12,
        event_age_seconds: 1e12,
        ..Settings::default()
    };
    let ours = Retention::new(store.clone(), bus, settings).run_once(HashSet::new()).unwrap();
    store.close();

    for key in ["settings", "scheduled", "turns", "mutations", "turn_links", "tool_outputs", "message_images"] {
        assert_json(&ours[key], &theirs[key], key);
    }
    for key in ["removed", "floor", "head", "protected"] {
        assert_json(&ours["events"][key], &theirs["events"][key], key);
    }
    for key in ["expired", "expired_bytes", "wire_bytes", "over_budget"] {
        assert_json(&ours["wire"][key], &theirs["wire"][key], key);
    }
    let compacted = |summary: &Value| {
        let mut list: Vec<String> = summary["compacted"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| format!("{} {}", c["session_id"], c["removed"]))
            .collect();
        list.sort();
        list
    };
    assert_eq!(compacted(&ours), compacted(&theirs));
    // The pass has to have done something for the comparison to mean anything.
    assert!(!compacted(&ours).is_empty() && ours["wire"]["expired"].as_i64() > Some(0), "{ours}");
    assert!(ours["turns"]["turns_removed"].as_i64() > Some(0), "{ours}");
    let rust_rows = run(&["dump", copy.to_str().unwrap()], &out);
    let python_rows = run(&["dump", db_arg], &out);
    for (table, rows) in python_rows.as_object().unwrap() {
        assert_json(&rust_rows[table], rows, table);
    }
}
