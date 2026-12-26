//! `test_search_index_rows`.

use nx_store::{SessionUpdate, Store};
use nx_types::Role;

use crate::common::{Env, env, text};

fn assert_synced(env: &Env) {
    let columns = "rowid, session_id, kind, message_id";
    for (from, to) in [("search_index", "search_index_row"), ("search_index_row", "search_index")] {
        let sql = format!("select count(*) from (select {columns} from {from} except select {columns} from {to})");
        assert_eq!(env.count(&sql), 0, "{from} has rows {to} lacks");
    }
}

fn run_turn(env: &Env, session: &str, user: &str, answer: &str) -> String {
    let db = env.store.db();
    db.append_message(session, &text(Role::User, user), None, &[]).unwrap();
    let turn = env.start_turn(session, None);
    db.save_assistant_message(session, &text(Role::Assistant, answer), &turn, None).unwrap();
    db.finish_turn(&turn, "completed", 1, None).unwrap();
    turn
}

fn hits(store: &Store, word: &str) -> Vec<String> {
    let found = store.db().search(word, None, "include", 30, "user").unwrap();
    found.iter().map(|h| h["kind"].as_str().unwrap().to_owned()).collect()
}

#[test]
fn the_lookup_table_never_diverges() {
    let env = env();
    let db = env.store.db();
    let session = env.session.clone();
    assert_synced(&env);
    db.append_message(&session, &text(Role::User, "first question"), None, &[]).unwrap();
    assert_synced(&env);
    db.update_session(&session, SessionUpdate { title: Some("Beta".into()), ..SessionUpdate::default() }).unwrap();
    assert_synced(&env);
    db.set_topic(&session, "A clear topic", db.last_message_seq(&session).unwrap()).unwrap();
    assert_synced(&env);
    let turn = run_turn(&env, &session, "second question", "The zebra cache is fixed.");
    assert_synced(&env);
    db.set_turn_recovery(&turn, "done", false).unwrap();
    assert_synced(&env);
    assert_eq!(hits(&env.store, "zebra"), ["final_answer"]);
    assert!(!hits(&env.store, "Beta").is_empty());
    db.delete_session(&session).unwrap();
    assert_synced(&env);
    assert!(hits(&env.store, "zebra").is_empty() && hits(&env.store, "Beta").is_empty());

    let doomed = env.new_session("Doomed");
    run_turn(&env, &doomed, "doomed question", "The doomed answer.");
    while db.delete_session_rows(std::slice::from_ref(&doomed), 1000.0).unwrap() {}
    db.delete_project(&env.project.id).unwrap();
    assert_synced(&env);
    assert!(db.session(&doomed).unwrap().is_none() && hits(&env.store, "doomed").is_empty());
}

#[test]
fn an_index_from_before_the_lookup_table_is_backfilled_with_the_same_results() {
    let env = env();
    let session = env.new_session("Zebra notes");
    run_turn(&env, &session, "question about the giraffe", "The zebra answer.");
    let before = env.store.db().search("zebra", None, "include", 30, "user").unwrap();
    assert!(!before.is_empty());
    env.store.close();
    env.sql("drop table search_index_row; update storage_metrics set search_row_ready = 0");
    let store = Store::open(env.dir.path().join("nexus.db")).unwrap();
    assert_eq!(env.count("select search_row_ready from storage_metrics"), 1);
    assert_synced(&env);
    assert_eq!(store.db().search("zebra", None, "include", 30, "user").unwrap(), before);
}
