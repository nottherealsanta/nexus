//! The Concierge's status digest: content, order and the clause-boundary cap.

use nx_manager::context::WorldRow;
use nx_manager::digest::{build_digest, MAX_CHARS};

fn row(id: &str, title: &str, state: &str, updated: f64) -> WorldRow {
    WorldRow {
        session_id: id.to_owned(),
        handle: id.to_owned(),
        title: title.to_owned(),
        project: "nexus".to_owned(),
        state: state.to_owned(),
        updated,
        archived: false,
        why: None,
    }
}

#[test]
fn digest_orders_waiting_running_and_finished() {
    let now = 1_800_000_000.0;
    let mut rows = vec![
        row("approval", "wake word", "needs_approval", now),
        row("question", "rail diamond", "needs_answer", now - 1.0),
        row("run0", "run 0", "working", now),
        row("run1", "run 1", "working", now - 1.0),
        row("run2", "run 2", "working", now - 2.0),
        row("done", "LFM server", "idle", now),
    ];
    rows.reverse();
    let text = build_digest(&rows, now, |r| match r.session_id.as_str() {
        "approval" => (true, false),
        "question" => (false, true),
        _ => (false, false),
    });
    assert_eq!(
        text,
        "2 sessions need you: 'wake word' is waiting for an approval; 'rail diamond' asked a question. \
         3 running. 1 finished: 'LFM server'."
    );
}

#[test]
fn digest_is_capped_at_a_clause_boundary() {
    let now = 1_800_000_000.0;
    let mut rows: Vec<WorldRow> = (0..40)
        .map(|i| row(&format!("q{i}"), &format!("a long session title number {i}"), "needs_answer", now - i as f64))
        .collect();
    rows.push(row("done", "done one", "idle", now));
    let text = build_digest(&rows, now, |_| (false, true));
    assert!(text.chars().count() <= MAX_CHARS);
    assert!(text.starts_with("40 sessions need you: "));
    assert!(text.contains("and "));
    assert!(text.ends_with("more."));
    assert!(!text.contains("finished"));
}

#[test]
fn digest_when_quiet() {
    assert_eq!(build_digest(&[], 0.0, |_| (false, false)), "Nothing is running and nothing needs you.");
}
