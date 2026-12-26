//! `test_store_version` and offline compaction.

use std::path::Path;

use nx_store::db_maintenance::compact_database;
use nx_store::{SCHEMA_VERSION, Store, prepare_database};
use nx_types::Role;
use serde_json::json;

use crate::common::{env, text};

fn backups(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().filter(|e| e.as_ref().unwrap().path().to_string_lossy().ends_with(".bak")).count()
}

/// A database of an earlier schema, left open with its WAL as a crashed daemon would.
fn legacy(path: &Path, version: i64) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(path).unwrap();
    db.query_row("pragma journal_mode = wal", [], |_| Ok(())).unwrap();
    db.execute_batch(
        "create table session (id text primary key, title text); insert into session values ('old', 'kept')",
    )
    .unwrap();
    db.pragma_update(None, "user_version", version).unwrap();
    db
}

fn ids(path: &Path) -> Vec<String> {
    let db = rusqlite::Connection::open(path).unwrap();
    let mut statement = db.prepare("select id from session order by id").unwrap();
    statement.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

#[test]
fn a_current_database_is_reopened_untouched() {
    let env = env();
    env.store.db().append_message(&env.session, &text(Role::User, "hi"), None, &[]).unwrap();
    env.store.close();
    let store = Store::open(env.dir.path().join("nexus.db")).unwrap();
    assert!(store.backup().is_none());
    assert_eq!(store.db().messages(&env.session).unwrap().len(), 1);
    assert_eq!(backups(env.dir.path()), 0);
}

#[test]
fn an_earlier_schema_is_backed_up_with_its_wal_and_each_replacement_keeps_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nexus.db");
    let live = legacy(&path, 0);
    live.execute_batch("insert into session values ('late', 'in the wal')").unwrap();
    let store = Store::open(&path).unwrap();
    let backup = store.backup().unwrap().to_path_buf();
    assert!(backup.to_string_lossy().contains(".v0-"));
    assert!(store.db().projects(false).unwrap().is_empty());
    drop(live);
    store.close();
    assert_eq!((ids(&backup), backups(dir.path())), (vec!["late".into(), "old".into()], 1));

    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(dir.path().join(format!("nexus.db{suffix}")));
    }
    drop(legacy(&path, 0));
    prepare_database(&path).unwrap().unwrap();
    assert_eq!(backups(dir.path()), 2);
}

#[test]
fn unreadable_and_empty_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nexus.db");
    std::fs::File::create(&path).unwrap();
    assert!(prepare_database(&path).unwrap().is_none());
    assert_eq!(backups(dir.path()), 0);
    std::fs::write(&path, b"not a database".repeat(100)).unwrap();
    let backup = prepare_database(&path).unwrap().unwrap();
    assert!(backup.to_string_lossy().contains(".vunreadable-"));
    assert_eq!(std::fs::read(backup).unwrap(), b"not a database".repeat(100));
}

#[test]
fn a_newer_database_is_refused_and_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nexus.db");
    drop(legacy(&path, SCHEMA_VERSION + 1));
    let before = std::fs::read(&path).unwrap();
    assert!(Store::open(&path).err().unwrap().to_string().contains("schema version"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(backups(dir.path()), 0);
    assert!(!dir.path().join("nexus.db.new").exists());
}

/// A build that cannot complete (here: its path is taken by a directory) changes nothing.
#[test]
fn a_failed_build_leaves_the_old_database_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nexus.db");
    drop(legacy(&path, 0));
    let before = std::fs::read(&path).unwrap();
    std::fs::create_dir_all(dir.path().join("nexus.db.new/occupied")).unwrap();
    assert!(prepare_database(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(backups(dir.path()), 0);
}

#[test]
fn offline_compaction_is_a_dry_run_until_applied_and_keeps_a_backup() {
    let env = env();
    env.publish("note", json!({"n": 1}), None);
    env.store.db().append_message(&env.session, &text(Role::User, "canonical"), None, &[]).unwrap();
    let path = env.dir.path().join("nexus.db");
    let generation = env.store.log_generation().to_owned();
    assert!(compact_database(&path, true).is_err(), "refused while a store is open");
    env.store.close();
    drop((env.bus, env.store));

    assert_eq!(compact_database(&path, false).unwrap()["dry_run"], true);
    assert!(!env.dir.path().join("nexus.db.new").exists());
    let done = compact_database(&path, true).unwrap();
    assert_eq!(done["integrity_check"], "ok");
    assert_eq!(done["generation"], generation.as_str());
    assert!(Path::new(done["backup"].as_str().unwrap()).exists());
    let store = Store::open(&path).unwrap();
    assert_eq!(store.db().messages(&env.session).unwrap().len(), 1);
}
