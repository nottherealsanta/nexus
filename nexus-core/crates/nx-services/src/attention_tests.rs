use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use nx_types::{Approval, CoreApi, NewSession, Project, Session};
use serde_json::{Value, json};

use super::attention::{Attention, HELD, MAX_REASON, RECOVERY_REASON, STATES};
use crate::db::Sqlite;
use crate::testing::{TestCore, TestEvents, TestHome, TestMcp};

struct Env {
    _home: TestHome,
    core: Arc<TestCore>,
    attention: Arc<Attention>,
    project: Project,
    db_path: std::path::PathBuf,
}

impl Env {
    async fn new() -> Self {
        let home = TestHome::new().await;
        let db_path = home.dir.path().join("nexus.db");
        let store = nx_store::Store::open(&db_path).unwrap();
        let events = TestEvents::new();
        let core = TestCore::new(store, events.clone(), Arc::new(TestMcp::default()));
        let repo = home.dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let project = core.open_project(&repo.to_string_lossy()).unwrap();
        let attention = Attention::new(core.clone(), core.store.clone(), events).unwrap();
        Self { _home: home, core, attention, project, db_path }
    }

    fn new_session(&self, title: &str, fields: NewSession) -> Session {
        self.core.insert_session(&self.project, title, fields)
    }

    fn raw(&self) -> Sqlite {
        Sqlite::open_raw(&self.db_path).unwrap()
    }

    fn restart(&self) -> Arc<Attention> {
        let store = nx_store::Store::open(&self.db_path).unwrap();
        Attention::new(self.core.clone(), store, TestEvents::new()).unwrap()
    }

    async fn run(&self, session: &Session) {
        let turn = self.core.store.db().start_turn(&session.id, None, None, None, None, None).unwrap();
        let turn_id = turn["id"].as_str().unwrap().to_owned();
        self.core.store.db().finish_turn(&turn_id, "completed", 0, None).unwrap();
        self.core
            .events()
            .publish(
                "session.status",
                json!({"status": "idle", "turn_id": turn_id, "origin": "prompt"}),
                nx_types::Publish::session(session.id.clone()),
            )
            .unwrap();
        self.attention.settle_all().await;
    }

    fn finish(&self, session: &Session, status: &str, error: Option<Value>) -> String {
        let turn = self.core.store.db().start_turn(&session.id, None, None, None, None, None).unwrap();
        let turn_id = turn["id"].as_str().unwrap().to_owned();
        self.core.store.db().finish_turn(&turn_id, status, 0, error.as_ref()).unwrap();
        turn_id
    }

    fn state(&self, session: &Session) -> Option<Value> {
        self.attention.peek(&session.id)
    }
}

fn plain(title: &str) -> NewSession {
    NewSession { title: Some(title.into()), ..NewSession::default() }
}

#[tokio::test]
async fn finished_is_seen_by_every_client_and_survives_restart() {
    let env = Env::new().await;
    let session = env.new_session("s", plain("s"));
    env.run(&session).await;
    let value = env.state(&session).expect("finished");
    assert_eq!(value["state"], "finished");
    assert_eq!(value["reason"], "finished");
    assert_eq!(value["session_id"], session.id.as_str());
    assert!(env.attention.held().contains(&session.id));
    assert_eq!(env.attention.unseen_ids(None), vec![session.id.clone()]);
    let restarted = env.restart();
    assert_eq!(restarted.peek(&session.id), Some(value.clone()));
    env.attention.seen(std::slice::from_ref(&session.id));
    env.attention.settle().await;
    assert_eq!(env.state(&session), None);
    assert_eq!(env.restart().peek(&session.id), None);
    env.attention.seen(&[]);
}

#[tokio::test]
async fn failed_but_not_after_a_user_interrupt_and_seen_all() {
    let env = Env::new().await;
    let failed = env.new_session("failed", plain("failed"));
    env.finish(&failed, "failed", Some(json!({"message": "boom"})));
    let interrupted = env.new_session("interrupted", plain("interrupted"));
    env.finish(&interrupted, "interrupted", Some(json!({"message": "interrupted by the user"})));
    let restarted = env.new_session("restarted", plain("restarted"));
    env.finish(&restarted, "interrupted", Some(json!({"message": RECOVERY_REASON})));
    env.core
        .events()
        .publish("session.updated", json!({"id": failed.id}), nx_types::Publish::session(failed.id.clone()))
        .unwrap();
    env.attention.settle_all().await;
    assert_eq!(env.state(&failed).unwrap()["state"], "failed");
    assert_eq!(env.state(&failed).unwrap()["reason"], "boom");
    assert_eq!(env.state(&interrupted), None);
    assert_eq!(env.state(&restarted), None);
    let unseen = env.attention.unseen_ids(None);
    assert_eq!(unseen, vec![failed.id.clone()]);
    assert_eq!(env.attention.unseen_ids(Some(&["other".into()])), Vec::<String>::new());
    env.attention.seen(std::slice::from_ref(&failed.id));
    env.attention.settle().await;
    assert_eq!(env.state(&failed), None);
    assert!(env.attention.unseen_ids(None).is_empty());
}

#[tokio::test]
async fn waiting_outranks_and_comes_from_a_sub_agent() {
    let env = Env::new().await;
    let root = env.new_session("root", plain("root"));
    let mut child_fields = plain("child");
    child_fields.parent = Some(root.clone());
    let child = env.new_session("child", child_fields);
    env.run(&root).await;
    assert_eq!(env.state(&root).unwrap()["state"], "finished");
    env.attention.seen(std::slice::from_ref(&root.id));
    env.attention.settle().await;
    assert_eq!(env.state(&root), None);

    env.core.state.lock().unwrap().approvals.push(Approval {
        id: "per1".into(),
        session_id: child.id.clone(),
        request: json!({"tool": "bash"}),
    });
    env.core
        .events()
        .publish("permission.asked", json!({"id": "per1"}), nx_types::Publish::session(child.id.clone()))
        .unwrap();
    env.attention.settle().await;
    let value = env.state(&root).unwrap();
    assert_eq!(value["state"], "waiting");
    assert_eq!(value["reason"], "approval: bash");
    assert_eq!(value["session_id"], child.id.as_str());
    assert_eq!(env.state(&child), None);
    env.core.state.lock().unwrap().approvals.clear();

    env.core.state.lock().unwrap().questions.push(json!({"id": "q1", "session_id": child.id}));
    env.core
        .events()
        .publish("question.asked", json!({"id": "q1"}), nx_types::Publish::session(child.id.clone()))
        .unwrap();
    env.attention.settle().await;
    assert_eq!(env.state(&root).unwrap()["reason"], "question");
    env.core.state.lock().unwrap().questions.clear();

    env.core.state.lock().unwrap().escalations.insert(child.id.clone(), vec!["needed".into()]);
    env.core
        .events()
        .publish("session.updated", json!({"id": root.id}), nx_types::Publish::session(root.id.clone()))
        .unwrap();
    env.attention.settle().await;
    assert_eq!(env.state(&root).unwrap()["reason"], "blocked sub agent: needed");
    env.core.state.lock().unwrap().escalations.clear();
}

#[tokio::test]
async fn only_the_newest_continuation_carries_it() {
    let env = Env::new().await;
    let old = env.new_session("old", plain("old"));
    let mut child_fields = plain("child");
    child_fields.parent = Some(old.clone());
    let carried = env.new_session("child", child_fields);
    env.run(&old).await;
    let mut next_fields = plain("next");
    next_fields.continued_from = Some(old.id.clone());
    let new = env.new_session("next", next_fields);
    env.raw()
        .with(|db| db.execute("update session set carried_to = ? where id = ?", [&new.id, &carried.id]).map(|_| ()))
        .unwrap();
    env.core
        .events()
        .publish("session.updated", json!({"id": new.id}), nx_types::Publish::session(new.id.clone()))
        .unwrap();
    env.attention.settle().await;
    assert_eq!(env.state(&old), None);
    env.core.state.lock().unwrap().questions.push(json!({"id": "q1", "session_id": carried.id}));
    env.core
        .events()
        .publish("question.asked", json!({"id": "q1"}), nx_types::Publish::session(carried.id.clone()))
        .unwrap();
    env.attention.settle().await;
    assert_eq!(env.state(&new).unwrap()["state"], "waiting");
    assert_eq!(env.state(&old), None);
}

/// The bus calls observers on its own thread, where there is no current runtime.
#[tokio::test]
async fn events_from_a_thread_without_a_runtime_are_still_computed() {
    let env = Env::new().await;
    let session = env.new_session("s", plain("s"));
    let turn_id = env.finish(&session, "completed", None);
    let events = env.core.events();
    std::thread::spawn(move || {
        events
            .publish("session.status", json!({"status": "idle", "turn_id": turn_id}), nx_types::Publish::default())
            .unwrap();
    })
    .join()
    .unwrap();
    env.attention.settle_all().await;
    assert_eq!(env.state(&session).unwrap()["state"], "finished");
}

#[tokio::test]
async fn upgrade_counts_existing_results_as_seen() {
    let mut env = Env::new().await;
    let session = env.new_session("s", plain("s"));
    let failed = env.new_session("failed", plain("failed"));
    env.run(&session).await;
    env.finish(&failed, "failed", Some(json!({"message": "boom"})));
    env.raw().with(|db| db.execute_batch("drop table session_seen")).unwrap();
    let upgraded = env.restart();
    let listing = upgraded.listing().await.unwrap();
    assert!(listing.is_empty(), "{listing:?}");
    env.attention = Attention::new(env.core.clone(), env.core.store.clone(), env.core.events()).unwrap();
    env.run(&session).await;
    let value = env.attention.peek(&session.id).unwrap();
    assert_eq!(value["state"], "finished");
}

#[tokio::test]
async fn a_turn_recovered_after_the_upgrade_is_not_failed() {
    let env = Env::new().await;
    let cut = env.new_session("cut", plain("cut"));
    let _ = env.core.store.db().start_turn(&cut.id, None, None, None, None, None).unwrap();
    env.raw().with(|db| db.execute_batch("drop table session_seen")).unwrap();
    for _ in 0..2 {
        // The runtime's recovery marks dangling turns interrupted with the recovery reason.
        let dangling = env.core.store.db().unfinished_turns().unwrap();
        for turn in dangling {
            env.core
                .store
                .db()
                .finish_turn(turn["id"].as_str().unwrap(), "interrupted", 0, Some(&json!({"message": RECOVERY_REASON})))
                .unwrap();
        }
        let other = env.restart();
        assert_eq!(other.peek(&cut.id), None);
        let _ = env.core.store.db().start_turn(&cut.id, None, None, None, None, None).unwrap();
    }
    let last = env.core.store.db().turns_for_session(&cut.id).unwrap().pop().unwrap();
    env.core
        .store
        .db()
        .finish_turn(last["id"].as_str().unwrap(), "failed", 0, Some(&json!({"message": "boom"})))
        .unwrap();
    let other = env.restart();
    assert_eq!(other.peek(&cut.id).unwrap()["state"], "failed");
}

#[tokio::test]
async fn listing_orders_states_and_held_is_the_three_held_states() {
    let env = Env::new().await;
    let finished = env.new_session("finished", plain("finished"));
    let failed = env.new_session("failed", plain("failed"));
    let waiting = env.new_session("waiting", plain("waiting"));
    env.run(&finished).await;
    env.finish(&failed, "failed", Some(json!({"message": "x".repeat(300)})));
    env.core
        .events()
        .publish("session.updated", json!({"id": failed.id}), nx_types::Publish::session(failed.id.clone()))
        .unwrap();
    env.core.state.lock().unwrap().questions.push(json!({"id": "q1", "session_id": waiting.id}));
    env.core.events().publish("question.asked", json!({}), nx_types::Publish::session(waiting.id.clone())).unwrap();
    env.attention.settle().await;
    let failed_value = env.state(&failed).unwrap();
    assert_eq!(failed_value["reason"].as_str().unwrap().chars().count(), MAX_REASON);
    assert!(failed_value["reason"].as_str().unwrap().ends_with('…'));
    assert_eq!(STATES.len(), 4);
    assert_eq!(HELD.len(), 3);
    let listed = env.attention.listing().await.unwrap();
    let states: Vec<&str> = listed.iter().map(|i| i["attention"]["state"].as_str().unwrap()).collect();
    assert_eq!(states, vec!["waiting", "failed", "finished"]);
    assert_eq!(listed[0]["session_id"], waiting.id.as_str());
    assert_eq!(listed[0]["title"], "waiting");
    let held = env.attention.held();
    assert_eq!(held.len(), 3);
    assert_eq!(env.attention.finished(), [finished.id.clone()].into());
    // A deleted session disappears.
    env.attention.note_direct("session.deleted", json!({"id": failed.id}));
    assert_eq!(env.state(&failed), None);
}

fn git(cwd: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(cwd)
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

#[tokio::test]
async fn review_of_a_linked_worktree() {
    let env = Env::new().await;
    let base = env._home.dir.path();
    let repo = base.join("proj");
    let tree = base.join("tree");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["commit", "--allow-empty", "-m", "one"]);
    git(&repo, &["worktree", "add", "-b", "feature", tree.to_str().unwrap()]);

    let mut fields = plain("tree");
    fields.directory = Some(tree.to_string_lossy().into_owned());
    let session = env.new_session("tree", fields);
    let main = env.new_session("main", plain("main"));
    std::fs::write(tree.join("a.txt"), "a").unwrap();
    std::fs::write(repo.join("b.txt"), "b").unwrap();
    env.run(&session).await;
    env.run(&main).await;
    assert_eq!(env.state(&session).unwrap()["state"], "finished");
    env.attention.seen(std::slice::from_ref(&session.id));
    env.attention.settle_all().await;
    env.attention.seen(std::slice::from_ref(&main.id));
    env.attention.settle_all().await;
    let value = env.state(&session).expect("review");
    assert_eq!((value["state"].as_str(), value["reason"].as_str()), (Some("review"), Some("1 uncommitted change")));
    assert_eq!(env.state(&main), None);
    assert_eq!(env.restart().peek(&session.id), Some(value.clone()));
    assert!(!env.attention.held().contains(&session.id));

    git(&tree, &["add", "a.txt"]);
    git(&tree, &["commit", "-m", "two"]);
    env.core
        .events()
        .publish("git.changed", json!({"workspace": tree.to_string_lossy()}), nx_types::Publish::default())
        .unwrap();
    env.attention.settle_all().await;
    assert_eq!(env.state(&session).unwrap()["reason"], "1 commit ahead");

    env.core
        .events()
        .publish("worktree.integrated", json!({"worktree": tree.to_string_lossy()}), nx_types::Publish::default())
        .unwrap();
    env.attention.settle_all().await;
    assert_eq!(env.state(&session), None);

    env.core
        .events()
        .publish("git.changed", json!({"workspace": tree.to_string_lossy()}), nx_types::Publish::default())
        .unwrap();
    env.attention.settle_all().await;
    assert_eq!(env.state(&session), None);
    std::fs::write(tree.join("c.txt"), "c").unwrap();
    env.core
        .events()
        .publish("git.changed", json!({"workspace": tree.to_string_lossy()}), nx_types::Publish::default())
        .unwrap();
    env.attention.settle_all().await;
    assert_eq!(env.state(&session).unwrap()["state"], "review");
    env.core.archive_session(&session.id, true, false).unwrap();
    env.attention.seen(std::slice::from_ref(&session.id));
    env.attention.settle_all().await;
    assert_eq!(env.state(&session), None);
}
