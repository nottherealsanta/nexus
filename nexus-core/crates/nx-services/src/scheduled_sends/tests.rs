use std::sync::Arc;

use nx_types::{CoreApi, CoreError};
use serde_json::{Value, json};
use tempfile::tempdir;

use super::service::{INTERRUPTED_SECONDS, LATE_SECONDS, Options, ScheduledSendService};
use super::store::{NewSend, ScheduledSendStore};
use crate::testing::{TestClock, TestCore, TestEvents, TestMcp, TestProvider, provider_lookup};

const MODEL: &str = "scripted/m";

struct Fixture {
    _home: crate::testing::TestHome,
    core: Arc<TestCore>,
    events: Arc<TestEvents>,
    project: nx_types::Project,
    clock: TestClock,
    store_path: std::path::PathBuf,
    service: ScheduledSendService,
}

impl Fixture {
    async fn new() -> Self {
        let home = crate::testing::TestHome::new().await;
        let store = nx_store::Store::open(home.dir.path().join("nexus.db")).unwrap();
        let events = TestEvents::new();
        let core = TestCore::new(store, events.clone(), Arc::new(TestMcp::default()));
        core.state.lock().unwrap().agents.insert("build".into());
        let repo = home.dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let project = core.open_project(&repo.to_string_lossy()).unwrap();
        let clock = TestClock::new(1_000_000.0);
        let store_path = home.dir.path().join("scheduled_sends.db");
        let provider = TestProvider::new(&[]);
        let service = ScheduledSendService::new(
            core.clone(),
            ScheduledSendStore::open(&store_path).unwrap(),
            Options { clock: clock.clock(), providers: provider_lookup(provider), ..Options::default() },
        );
        Self { _home: home, core, events, project, clock, store_path, service }
    }

    fn at(&self, seconds: f64) -> String {
        nx_base::time::utc_seconds(self.clock.now() + seconds)
    }

    fn body(&self, text: &str) -> Value {
        json!({"project": self.project.id, "model": MODEL, "text": text, "deliver_at": self.at(60.0)})
    }
}

#[test]
fn store_claims_once_and_migrates_old_databases() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("scheduled_sends.db");
    let store = ScheduledSendStore::open(&path).unwrap();
    let record = store
        .create(&NewSend {
            project: "p".into(),
            project_name: Some("Proj".into()),
            model: Some("m".into()),
            worktree: true,
            text: "hi".into(),
            deliver_at: 100.0,
            created_at: 50.0,
            ..NewSend::default()
        })
        .unwrap();
    assert!(record["id"].as_str().unwrap().starts_with("ss_"));
    assert_eq!(record["state"], "pending");
    assert_eq!(record["worktree"], true);
    assert_eq!(record["deliver_at"], "1970-01-01T00:01:40Z");
    assert!(store.due(99.0).unwrap().is_empty());
    assert_eq!(store.due(100.0).unwrap().len(), 1);
    let id = record["id"].as_str().unwrap();
    let claimed = store.claim(id, 100.0).unwrap().unwrap();
    assert_eq!(claimed["state"], "firing");
    assert!(store.claim(id, 100.0).unwrap().is_none());
    assert!(store.mark_sent(id, "sess", 130.0, true).unwrap().unwrap()["late"] == true);
    assert_eq!(store.get(id).unwrap().unwrap()["sent_at"], "1970-01-01T00:02:10Z");
    assert!(store.cancel(id).unwrap().is_none());

    // An old database without the later columns is migrated.
    let old = dir.path().join("old.db");
    {
        let conn = rusqlite::Connection::open(&old).unwrap();
        conn.execute_batch(
            "create table scheduled_send (id text primary key, project text not null, directory text, agent text, \
             model text, effort text, worktree integer not null default 0, text text not null, deliver_at real not \
             null, created_at real not null, state text not null, firing_at real, session_id text, sent_at real, \
             late integer not null default 0, error text); \
             insert into scheduled_send (id, project, text, deliver_at, created_at, state) \
             values ('ss_old', 'p', 'x', 1.0, 0.0, 'failed');",
        )
        .unwrap();
    }
    let migrated = ScheduledSendStore::open(&old).unwrap();
    let row = migrated.get("ss_old").unwrap().unwrap();
    assert_eq!(row["project_name"], Value::Null);
    assert_eq!(row["dismissed"], false);
    assert_eq!(migrated.listing(false, 0.0).unwrap().len(), 1);
}

#[tokio::test]
async fn create_list_cancel_and_publish_events() {
    let env = Fixture::new().await;
    let record = env.service.create(&env.body("hello later")).unwrap();
    assert_eq!(record["state"], "pending");
    assert_eq!(record["project_name"], env.project.name);
    assert_eq!(record["project"], env.project.id);
    assert_eq!(record["worktree"], false);
    assert_eq!(record["session_id"], Value::Null);
    assert_eq!(record["late"], false);
    assert_eq!(record["error"], Value::Null);
    assert!(record["deliver_at"].as_str().unwrap().ends_with('Z'));
    let events = env.events.of_kind("scheduled_send.updated");
    assert_eq!(events.last().unwrap()["data"]["scheduled_send"]["id"], record["id"]);
    let id = record["id"].as_str().unwrap();
    let listing = env.service.listing(false).unwrap();
    assert_eq!(listing.len(), 1);
    assert_eq!(listing[0]["id"], id);
    assert_eq!(env.service.listing(true).unwrap().len(), 1);
    let cancelled = env.service.cancel(id).unwrap();
    assert_eq!(cancelled["state"], "cancelled");
    assert!(env.service.listing(false).unwrap().is_empty());
    let finished = env.service.listing(true).unwrap();
    assert_eq!(finished[0]["state"], "cancelled");
    let conflict = env.service.cancel(id).unwrap_err();
    assert_eq!(conflict.status(), 409);
    let missing = env.service.cancel("ss_nope").unwrap_err();
    assert_eq!(missing.status(), 404);
}

#[tokio::test]
async fn validation_errors() {
    let env = Fixture::new().await;
    let good = env.body("hi");
    let mut no_model = good.clone();
    no_model["model"] = json!("");
    for (body, _status) in [
        (
            {
                let mut b = good.clone();
                b["text"] = json!("");
                b
            },
            400,
        ),
        (
            {
                let mut b = good.clone();
                b["text"] = json!("   ");
                b
            },
            400,
        ),
        (
            {
                let mut b = good.clone();
                b["deliver_at"] = json!("not a time");
                b
            },
            400,
        ),
        (
            {
                let mut b = good.clone();
                b["deliver_at"] = json!(env.at(60.0).split('+').next().unwrap());
                b
            },
            400,
        ),
        (
            {
                let mut b = good.clone();
                b["deliver_at"] = json!(env.at(-61.0));
                b
            },
            400,
        ),
        (
            {
                let mut b = good.clone();
                b["worktree"] = json!("yes");
                b
            },
            400,
        ),
        (
            {
                let mut b = good.clone();
                b["project"] = json!("nope");
                b
            },
            400,
        ),
        (
            {
                let mut b = good.clone();
                b["agent"] = json!("ghost");
                b
            },
            400,
        ),
        (no_model, 400),
    ] {
        let error = env.service.create(&body).unwrap_err();
        assert_eq!(error.status(), 400, "{body}: {error}");
    }
    let mut bad_model = good.clone();
    bad_model["model"] = json!("nope/x");
    assert_eq!(env.service.create(&bad_model).unwrap_err().status(), 400);
    let mut no_target = good.clone();
    no_target["project"] = Value::Null;
    let error = env.service.create(&no_target).unwrap_err();
    assert!(error.message().contains("project or directory is required"));
}

#[tokio::test]
async fn due_send_creates_a_session_with_the_requested_fields_and_first_prompt() {
    let env = Fixture::new().await;
    let mut body = env.body("the scheduled message");
    body["agent"] = json!("build");
    body["effort"] = json!("high");
    let record = env.service.create(&body).unwrap();
    assert!(env.service.tick(None).await.unwrap().is_empty());
    env.clock.advance(61.0);
    let fired = env.service.tick(None).await.unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0]["state"], "sent");
    let session_id = fired[0]["session_id"].as_str().unwrap();
    let session = env.core.session(session_id).unwrap();
    assert_eq!(session.project_id, env.project.id);
    assert_eq!(session.agent, "build");
    assert_eq!(session.model, "scripted/m");
    assert_eq!(session.effort.as_deref(), Some("high"));
    assert_eq!(session.launched_by, "scheduled");
    let prompts = env.core.state.lock().unwrap().prompts.clone();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].1, "the scheduled message");
    assert_eq!(prompts[0].2.as_deref(), Some("scheduled"));
    assert_eq!(env.service.store().get(record["id"].as_str().unwrap()).unwrap().unwrap()["late"], false);
}

#[tokio::test]
async fn a_send_after_downtime_is_late_and_a_reopened_store_still_fires_once() {
    let env = Fixture::new().await;
    let record = env.service.create(&env.body("late")).unwrap();
    env.clock.advance(61.0 + LATE_SECONDS + 5.0);
    let fired = env.service.tick(None).await.unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0]["state"], "sent");
    assert_eq!(fired[0]["late"], true);
    // A reopened service sees the record gone and does not fire it again.
    let provider = TestProvider::new(&[]);
    let recreated = ScheduledSendService::new(
        env.core.clone(),
        ScheduledSendStore::open(&env.store_path).unwrap(),
        Options { clock: env.clock.clock(), providers: provider_lookup(provider), ..Options::default() },
    );
    let _ = record;
    assert!(recreated.tick(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn tick_twice_and_send_now_never_fire_twice() {
    let env = Fixture::new().await;
    let record = env.service.create(&env.body("once")).unwrap();
    let id = record["id"].as_str().unwrap();
    env.clock.advance(61.0);
    let first = env.service.tick(None).await.unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["state"], "sent");
    assert!(env.service.tick(None).await.unwrap().is_empty());
    let another = env.service.create(&env.body("now")).unwrap();
    let sent = env.service.send_now(another["id"].as_str().unwrap()).await.unwrap();
    assert_eq!(sent["state"], "sent");
    assert!(sent["session_id"].is_string());
    assert!(env.service.tick(None).await.unwrap().is_empty());
    assert_eq!(env.service.send_now(id).await.unwrap_err().status(), 409);
    assert_eq!(env.service.send_now("ss_nope").await.unwrap_err().status(), 404);
}

#[tokio::test]
async fn failure_sets_failed_and_publishes_and_dismissing_hides_it() {
    let env = Fixture::new().await;
    let record = env.service.create(&env.body("boom")).unwrap();
    env.core.state.lock().unwrap().fail_create = Some("session creation failed".into());
    env.clock.advance(61.0);
    let fired = env.service.tick(None).await.unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0]["state"], "failed");
    assert!(fired[0]["error"].as_str().unwrap().contains("session creation failed"));
    assert!(
        env.events.of_kind("scheduled_send.updated").iter().any(|e| e["data"]["scheduled_send"]["state"] == "failed")
    );
    assert_eq!(env.service.listing(false).unwrap().len(), 1);
    let id = record["id"].as_str().unwrap();
    let dismissed = env.service.cancel(id).unwrap();
    assert_eq!(dismissed["dismissed"], true);
    assert!(env.service.listing(false).unwrap().is_empty());
    assert_eq!(env.service.listing(true).unwrap().len(), 1);
    assert_eq!(env.service.cancel(id).unwrap_err().status(), 409);
}

#[tokio::test]
async fn interrupted_firings_fail_on_start_and_are_never_refired() {
    let env = Fixture::new().await;
    let record = env.service.create(&env.body("stuck")).unwrap();
    let id = record["id"].as_str().unwrap();
    let store = ScheduledSendStore::open(&env.store_path).unwrap();
    assert!(store.claim(id, env.clock.now()).unwrap().is_some());
    env.clock.advance(INTERRUPTED_SECONDS + 1.0);
    env.service.start();
    let failed = env.service.store().get(id).unwrap().unwrap();
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["error"], "interrupted");
    env.service.stop().await;
    assert!(env.service.tick(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_tick_after_a_quick_restart_fails_a_stuck_firing_but_never_an_in_flight_one() {
    let env = Fixture::new().await;
    let record = env.service.create(&env.body("quick")).unwrap();
    let id = record["id"].as_str().unwrap();
    assert!(env.service.store().claim(id, env.clock.now()).unwrap().is_some());
    env.clock.advance(INTERRUPTED_SECONDS - 1.0);
    assert!(env.service.tick(None).await.unwrap().is_empty());
    assert_eq!(env.service.store().get(id).unwrap().unwrap()["state"], "firing");
    env.clock.advance(2.0);
    assert!(env.service.tick(None).await.unwrap().is_empty());
    let failed = env.service.store().get(id).unwrap().unwrap();
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["error"], "interrupted");
    assert!(env.service.tick(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn create_from_directory_and_fire_time_failures() {
    let env = Fixture::new().await;
    let other = env._home.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let provider = TestProvider::new(&[]);
    let record = env
        .service
        .create(&json!({"directory": other.to_string_lossy(), "model": MODEL, "text": "hi",
                        "deliver_at": env.at(60.0)}))
        .unwrap();
    assert_eq!(record["directory"], other.to_string_lossy().as_ref());
    assert_eq!(
        env.core.project(record["project"].as_str().unwrap()).unwrap().path,
        other.canonicalize().unwrap().to_string_lossy().as_ref()
    );
    assert_eq!(record["agent"], Value::Null);
    assert_eq!(record["model"], MODEL);
    assert_eq!(record["effort"], Value::Null);
    let _ = provider;

    // The model becomes invalid before firing.
    let mut bad = env.body("bad model");
    bad["model"] = json!("nope/x");
    // Creation already checks the model, so claim a valid record then change the provider.
    let valid = ScheduledSendService::new(
        env.core.clone(),
        ScheduledSendStore::open(env._home.dir.path().join("s3.db")).unwrap(),
        Options { clock: env.clock.clock(), providers: provider_lookup(TestProvider::new(&[])), ..Options::default() },
    );
    let record = valid.create(&env.body("later")).unwrap();
    let failing = ScheduledSendService::new(
        env.core.clone(),
        ScheduledSendStore::open(env._home.dir.path().join("s3.db")).unwrap(),
        Options {
            clock: env.clock.clock(),
            providers: Arc::new(|_| Err(nx_types::ProviderError::new("gone"))),
            ..Options::default()
        },
    );
    env.clock.advance(61.0);
    let fired = failing.tick(None).await.unwrap();
    assert_eq!(fired[0]["state"], "failed");
    assert!(fired[0]["error"].as_str().unwrap().contains("is no longer valid"));
    assert!(env.core.state.lock().unwrap().prompts.iter().all(|(_, t, _)| t != "later"));
    let _ = record;
}

#[tokio::test]
async fn a_refused_prompt_deletes_the_session_and_fails_the_record() {
    let env = Fixture::new().await;
    let record = env.service.create(&env.body("refused")).unwrap();
    env.core.state.lock().unwrap().fail_prompt = Some("session is busy".into());
    env.clock.advance(61.0);
    let fired = env.service.tick(None).await.unwrap();
    assert_eq!(fired[0]["state"], "failed");
    assert_eq!(fired[0]["error"], "session is busy");
    assert_eq!(env.core.state.lock().unwrap().deleted.len(), 1);
    let _ = record;
}

#[tokio::test]
async fn project_missing_at_fire_time_fails_without_a_session() {
    let env = Fixture::new().await;
    let record = env.service.create(&env.body("gone")).unwrap();
    let db = rusqlite::Connection::open(&env.store_path).unwrap();
    db.execute("update scheduled_send set project = 'prj_gone' where id = ?", [record["id"].as_str().unwrap()])
        .unwrap();
    env.clock.advance(61.0);
    let fired = env.service.tick(None).await.unwrap();
    assert_eq!(fired[0]["state"], "failed");
    assert_eq!(fired[0]["error"], "project no longer exists");
    assert!(env.core.state.lock().unwrap().prompts.is_empty());
    let _ = record;
}

#[allow(dead_code)]
fn keep_core_error(_: CoreError) {}
