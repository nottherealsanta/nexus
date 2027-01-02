use std::sync::Arc;

use nx_store::{NewSession as StoreNewSession, Store};
use nx_types::{CoreApi, Project};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::files;
use super::service::{Options, QuestionClear, TicketService};
use super::tool;
use crate::attention::Attention;
use crate::testing::{TestClock, TestCore, TestEvents, TestMcp};

struct Fixture {
    dir: TempDir,
    store: Store,
    core: Arc<TestCore>,
    events: Arc<TestEvents>,
    clock: TestClock,
    service: TicketService,
}

impl Fixture {
    fn new() -> Self {
        Self::ticked(super::service::TICK_SECONDS)
    }

    fn ticked(tick_seconds: f64) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Store::open(dir.path().join("nexus.db")).expect("store");
        let events = TestEvents::new();
        let core = TestCore::new(store.clone(), events.clone(), Arc::new(TestMcp::default()));
        let clock = TestClock::new(1_800_000_000.0);
        let service = TicketService::new(
            core.clone(),
            store.clone(),
            Options {
                root: Some(dir.path().join("tickets")),
                clock: clock.clock(),
                tick_seconds,
                ..Options::default()
            },
        );
        Self { dir, store, core, events, clock, service }
    }

    fn root(&self) -> std::path::PathBuf {
        self.dir.path().join("tickets")
    }

    fn project(&self, name: &str) -> Project {
        let path = self.dir.path().join(name);
        std::fs::create_dir_all(&path).expect("project dir");
        self.store.peek(|db| db.project_for_path(&path.to_string_lossy(), Some(name), false)).expect("project").0
    }

    fn session(&self, project: &Project, title: &str) -> String {
        self.store.peek(|db| db.create_session(project, StoreNewSession::new(title, "build"))).expect("session").id
    }

    fn create(&self, title: &str) -> String {
        self.service.create(&json!({"title": title})).expect("create")["id"].as_str().expect("id").to_owned()
    }

    fn session_row(&self, id: &str) -> nx_types::Session {
        self.store.peek(|db| db.session(id)).expect("store").expect("session")
    }
}

fn assert_err_contains<T: std::fmt::Debug>(result: Result<T, nx_types::CoreError>, needle: &str) {
    let error = result.expect_err("should be refused");
    assert!(error.message().contains(needle), "{} should contain {needle}", error.message());
}

#[test]
fn round_trip_keeps_unknown_frontmatter_and_sections() {
    let fix = Fixture::new();
    let root = fix.root();
    std::fs::create_dir_all(&root).unwrap();
    let text = "---\nid: NEX-1\ntitle: Hand written\nproject: null\nstatus: todo\ncustom: keep me\nsessions: []\ncreated: 2027-01-01T10:00:00+00:00\nupdated: 2027-01-01T10:00:00+00:00\n---\n## Goal\nDo the thing.\n\n## Now\nBefore.\n\n## Notes\nKeep this note and\n  indented line.\n";
    std::fs::write(root.join("NEX-1.md"), text).unwrap();
    let detail = fix.service.detail("NEX-1").unwrap();
    assert!(detail["other"].as_str().unwrap().contains("## Notes\nKeep this note and\n  indented line."));

    fix.service.patch("NEX-1", &json!({"now": "After patch."})).unwrap();
    fix.service.comment("NEX-1", "A comment.").unwrap();
    let after = std::fs::read_to_string(root.join("NEX-1.md")).unwrap();
    assert!(after.contains("custom: keep me"), "{after}");
    assert!(after.contains("## Notes\nKeep this note and\n  indented line."), "{after}");
    let detail = fix.service.detail("NEX-1").unwrap();
    assert_eq!(detail["now"], "After patch.");
    assert_eq!(detail["log"][0]["by"], "user");
    assert_eq!(detail["log"][0]["text"], "A comment.");
}

#[test]
fn a_broken_file_is_listed_with_error_and_never_overwritten() {
    let fix = Fixture::new();
    let root = fix.root();
    std::fs::create_dir_all(&root).unwrap();
    let broken = "---\ntitle: no closing frontmatter\n";
    std::fs::write(root.join("BAD-1.md"), broken).unwrap();
    let listing = fix.service.listing(None).unwrap();
    let row = listing.iter().find(|row| row["id"] == "BAD-1").expect("broken listed");
    assert!(row["error"].as_str().unwrap().contains("frontmatter"));
    assert!(fix.service.patch("BAD-1", &json!({"title": "new"})).is_err());
    assert!(fix.service.comment("BAD-1", "hello").is_err());
    assert_eq!(std::fs::read_to_string(root.join("BAD-1.md")).unwrap(), broken);
}

#[test]
fn a_broken_file_keeps_its_project_title_and_status_and_the_file_is_never_overwritten() {
    let fix = Fixture::new();
    let project = fix.project("alpha");
    let id = fix.service.create(&json!({"title": "Known title", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(id.starts_with("ALP-"), "{id}");
    fix.service.patch(&id, &json!({"status": "in_progress"})).unwrap();
    let path = fix.root().join(format!("{id}.md"));
    let original = std::fs::read_to_string(&path).unwrap();

    let unreadable_status = original.replace("status: in_progress", "status: [broken");
    std::fs::write(&path, &unreadable_status).unwrap();
    let row = fix.service.listing(Some(&project.id)).unwrap().into_iter().find(|r| r["id"] == id.as_str()).unwrap();
    assert_eq!(row["project_id"], project.id, "{row}");
    assert_eq!(row["project_name"], "alpha", "{row}");
    assert_eq!(row["title"], "Known title", "{row}");
    assert_eq!(row["status"], "in_progress", "{row}");
    assert!(!row["error"].as_str().unwrap().is_empty(), "{row}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), unreadable_status);

    let unclosed = format!("---\nid: {id}\ntitle: whatever\n");
    std::fs::write(&path, &unclosed).unwrap();
    let row = fix.service.listing(Some(&project.id)).unwrap().into_iter().find(|r| r["id"] == id.as_str()).unwrap();
    assert_eq!(row["project_id"], project.id, "{row}");
    assert_eq!(row["project_name"], "alpha", "{row}");
    assert_eq!(row["title"], "Known title", "{row}");
    assert_eq!(row["status"], "in_progress", "{row}");
    assert!(row["error"].as_str().unwrap().contains("frontmatter"), "{row}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), unclosed);

    std::fs::write(fix.root().join("GEN-1.md"), "---\nid: GEN-1\ntitle: no closing\n").unwrap();
    let global = fix.service.listing(Some("global")).unwrap().into_iter().find(|r| r["id"] == "GEN-1").unwrap();
    assert!(global["project_id"].is_null(), "{global}");
    assert_eq!(global["title"], "GEN-1", "{global}");
    assert_eq!(global["status"], "todo", "{global}");
}

#[test]
fn concurrent_writes_to_one_ticket_both_land() {
    let fix = Fixture::new();
    let id = fix.create("Concurrent");
    let service = fix.service.clone();
    let other = fix.service.clone();
    let first = id.clone();
    let second = id.clone();
    std::thread::scope(|scope| {
        let a = scope.spawn(move || service.patch(&first, &json!({"title": "Changed title"})).unwrap());
        let b = scope.spawn(move || other.patch(&second, &json!({"now": "Changed now"})).unwrap());
        a.join().unwrap();
        b.join().unwrap();
    });
    let detail = fix.service.detail(&id).unwrap();
    assert_eq!(detail["title"], "Changed title");
    assert_eq!(detail["now"], "Changed now");

    let service = fix.service.clone();
    let other = fix.service.clone();
    let first = id.clone();
    let second = id.clone();
    std::thread::scope(|scope| {
        let a = scope.spawn(move || service.comment(&first, "first comment").unwrap());
        let b = scope.spawn(move || other.comment(&second, "second comment").unwrap());
        a.join().unwrap();
        b.join().unwrap();
    });
    let detail = fix.service.detail(&id).unwrap();
    let texts: Vec<&str> = detail["log"].as_array().unwrap().iter().filter_map(|e| e["text"].as_str()).collect();
    assert!(texts.contains(&"first comment"), "{texts:?}");
    assert!(texts.contains(&"second comment"), "{texts:?}");
}

#[test]
fn every_limit_is_refused_with_a_message_naming_it() {
    let fix = Fixture::new();
    let project = fix.project("limits");
    let id = fix.service.create(&json!({"title": "Limits", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_err_contains(fix.service.patch(&id, &json!({"title": "t".repeat(121)})), "120");
    assert_err_contains(fix.service.create(&json!({"title": "t".repeat(121)})), "120");
    assert_err_contains(fix.service.patch(&id, &json!({"now": "n".repeat(601)})), "600");
    assert_err_contains(fix.service.comment(&id, &"l".repeat(281)), "280");
    assert_err_contains(fix.service.add_decision(&id, &"d".repeat(301)), "300");
    assert_err_contains(fix.service.set_question(&id, "decision", &"q".repeat(801), &[], None, &[]), "800");
    let options: Vec<String> = (0..6).map(|i| format!("option {i}")).collect();
    assert_err_contains(fix.service.set_question(&id, "decision", "question", &options, None, &[]), "5");
    assert_err_contains(fix.service.set_question(&id, "decision", "question", &["o".repeat(121)], None, &[]), "120");
    let checks: Vec<Value> = (0..21).map(|i| json!({"text": format!("item {i}"), "done": false})).collect();
    assert_err_contains(fix.service.patch(&id, &json!({"done_when": checks})), "20");
    assert_err_contains(
        fix.service.patch(&id, &json!({"done_when": [{"text": "i".repeat(201), "done": false}]})),
        "200",
    );
    assert_err_contains(fix.service.patch(&id, &json!({"goal": "g".repeat(8001)})), "8000");
    assert_err_contains(fix.service.create(&json!({"title": "Long goal", "goal": "g".repeat(8001)})), "8000");
    // The goal is refused, not trimmed.
    let goal = "g".repeat(8000);
    let ok = fix.service.create(&json!({"title": "Goal 8000", "goal": goal})).unwrap();
    assert_eq!(ok["goal"].as_str().unwrap().chars().count(), 8000);

    let png = b"\x89PNG\r\n\x1a\nsmall";
    let pictures: Vec<(String, Vec<u8>)> = (0..5).map(|i| (format!("p{i}.png"), png.to_vec())).collect();
    assert_err_contains(fix.service.import_pictures(&id, pictures), "4");
    let huge = vec![0u8; files::LIMIT_PICTURE_BYTES + 1];
    let mut huge = huge;
    huge[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    assert_err_contains(fix.service.import_picture(&id, "huge.png", &huge), "10 MB");
}

#[test]
fn a_numbered_list_in_the_question_is_not_taken_for_its_answers() {
    let fix = Fixture::new();
    let project = fix.project("numbered");
    let id = fix.service.create(&json!({"title": "Numbered", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let list = "Three decisions:\n1. The trial. OK?\n2. The move. OK?\n3. Reports. OK?";
    let four: Vec<String> = ["Yes to all", "Yes, but later", "Yes, with\ntickets", "Other"].map(str::to_owned).to_vec();
    let after = format!("{list}\n\nThen say when.");
    for question in [list, "1. One\n2. Two", after.as_str()] {
        for options in [&four[..], &[]] {
            let recommended = (!options.is_empty()).then_some(1);
            fix.service.set_question(&id, "decision", question, options, recommended, &[]).unwrap();
            let text = std::fs::read_to_string(fix.root().join(format!("{id}.md"))).unwrap();
            let read = files::parse_text(&text, &id, "").unwrap_or_else(|e| panic!("{e}: {text}"));
            assert_eq!(read.question, question, "{text}");
            let want: Vec<String> = options.iter().map(|o| o.replace('\n', " ")).collect();
            assert_eq!((read.options, read.recommended), (want, recommended), "{text}");
        }
    }
    // Written by hand, the answers may follow the question directly.
    let text = "---\nid: NEX-1\ntitle: T\nneeds_you: decision\n---\n## Needs you\nKeep it?\n1. Remove it (recommended)\n2. Keep it\n";
    let read = files::parse_text(text, "NEX-1", "").unwrap();
    assert_eq!((read.question.as_str(), read.options.len(), read.recommended), ("Keep it?", 2, Some(1)));
}

#[test]
fn ids_are_distinct_per_project_never_reused_and_rebuilt_without_index() {
    let fix = Fixture::new();
    let alpha = fix.project("alpha");
    let alpine = fix.project("alpine");
    let a = fix.service.create(&json!({"title": "A", "project": alpha.id})).unwrap();
    let b = fix.service.create(&json!({"title": "B", "project": alpine.id})).unwrap();
    let a_id = a["id"].as_str().unwrap();
    let b_id = b["id"].as_str().unwrap();
    let (ak, an) = files::parse_id(a_id).unwrap();
    let (bk, bn) = files::parse_id(b_id).unwrap();
    assert_ne!(ak, bk, "{a_id} vs {b_id}");
    assert_eq!((ak.as_str(), an, bn), ("ALP", 1, 1));

    let second =
        fix.service.create(&json!({"title": "A2", "project": alpha.id})).unwrap()["id"].as_str().unwrap().to_owned();
    assert_eq!(second, "ALP-2");
    fix.service.delete(&second).unwrap();
    let third =
        fix.service.create(&json!({"title": "A3", "project": alpha.id})).unwrap()["id"].as_str().unwrap().to_owned();
    assert_eq!(third, "ALP-3", "a deleted id is not reused");

    let global = fix.service.create(&json!({"title": "Global"})).unwrap();
    assert_eq!(global["id"], "GEN-1");
    std::fs::remove_file(fix.root().join("index.json")).unwrap();
    let rebuilt = fix.service.create(&json!({"title": "A4", "project": alpha.id})).unwrap();
    assert_eq!(rebuilt["id"], "ALP-4", "a missing index is rebuilt from the files");
    let global2 = fix.service.create(&json!({"title": "Global 2"})).unwrap();
    assert_eq!(global2["id"], "GEN-2");
}

#[test]
fn stale_revision_is_409_and_a_hand_edit_publishes_the_event() {
    let fix = Fixture::new();
    let id = fix.create("Revision");
    let first = fix.service.detail(&id).unwrap();
    let revision = first["revision"].as_str().unwrap().to_owned();
    let second = fix.service.patch(&id, &json!({"revision": revision, "now": "ok"})).unwrap();
    let stale = fix.service.patch(&id, &json!({"revision": revision, "now": "no"})).unwrap_err();
    assert_eq!(stale.status(), 409, "{}", stale.message());
    assert_eq!(second["now"], "ok");

    let before = fix.events.of_kind("ticket.updated").len();
    let path = fix.root().join(format!("{id}.md"));
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("## Now\n", "## Now\nHand edited.\n")).unwrap();
    let listing = fix.service.listing(None).unwrap();
    let row = listing.iter().find(|row| row["id"] == id).unwrap();
    assert_eq!(row["now"], "Hand edited.\nok");
    let events = fix.events.of_kind("ticket.updated");
    assert!(events.len() > before, "hand edit publishes ticket.updated");
    assert_eq!(events.last().unwrap()["data"]["ids"], json!([id]));
}

#[test]
fn listing_order_follows_the_columns() {
    let fix = Fixture::new();
    let project = fix.project("order");
    let make = |title: &str, status: &str| -> String {
        let id = fix.service.create(&json!({"title": title, "project": project.id})).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        fix.service.patch(&id, &json!({"status": status})).unwrap();
        id
    };
    let todo_old = make("todo old", "todo");
    fix.clock.advance(10.0);
    let todo_new = make("todo new", "todo");

    fix.clock.advance(10.0);
    let needs_early = make("needs early", "in_progress");
    fix.service.set_question(&needs_early, "decision", "First?", &["a".into(), "b".into()], Some(1), &[]).unwrap();
    fix.clock.advance(10.0);
    let needs_late = make("needs late", "in_progress");
    fix.service.set_question(&needs_late, "review", "Second?", &[], None, &[]).unwrap();
    fix.clock.advance(10.0);
    let busy = make("busy", "in_progress");
    let sid = fix.session(&project, "working");
    fix.service.link_session(&busy, &sid).unwrap();
    fix.core.state.lock().unwrap().running.insert(sid);
    fix.clock.advance(10.0);
    let idle = make("idle", "in_progress");

    let done_early = make("done early", "done");
    fix.clock.advance(10.0);
    let done_late = make("done late", "done");

    let listing = fix.service.listing(Some(&project.id)).unwrap();
    let ids: Vec<&str> = listing.iter().filter_map(|row| row["id"].as_str()).collect();
    let want = vec![
        todo_new.as_str(),
        todo_old.as_str(),
        needs_early.as_str(),
        needs_late.as_str(),
        busy.as_str(),
        idle.as_str(),
        done_late.as_str(),
        done_early.as_str(),
    ];
    assert_eq!(ids, want, "{listing:?}");
}

#[test]
fn pictures_are_checked_and_duplicates_get_new_names() {
    let fix = Fixture::new();
    let id = fix.create("Pictures");
    let png = b"\x89PNG\r\n\x1a\nrest";
    let jpeg = b"\xff\xd8\xff\xe0rest";
    let gif = b"GIF89arest";
    let webp = b"RIFF\x01\x00\x00\x00WEBPrest";
    assert_eq!(fix.service.import_picture(&id, "shot.txt", png).unwrap(), "shot.png");
    assert_eq!(fix.service.import_picture(&id, "shot.png", png).unwrap(), "shot-2.png");
    assert_eq!(fix.service.import_picture(&id, "photo.bin", jpeg).unwrap(), "photo.jpg");
    assert_eq!(fix.service.import_picture(&id, "anim", gif).unwrap(), "anim.gif");
    assert_eq!(fix.service.import_picture(&id, "web", webp).unwrap(), "web.webp");
    let bad = fix.service.import_picture(&id, "text.png", b"not an image");
    assert!(bad.unwrap_err().message().contains("PNG, JPEG, GIF or WebP"));
    assert!(fix.service.picture_path(&id, "../secret").is_err());
    assert!(fix.service.picture_path(&id, "/etc/passwd").is_err());
    let (bytes, mime) = fix.service.picture(&id, "shot.png").unwrap();
    assert_eq!((bytes, mime), (png.to_vec(), "image/png"));
}

#[test]
fn linked_session_events_and_attention_live_question_show_up() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("nexus.db")).unwrap();
    let events = TestEvents::new();
    let core = TestCore::new(store.clone(), events.clone(), Arc::new(TestMcp::default()));
    let clock = TestClock::new(1_800_000_000.0);
    let attention = Attention::new(core.clone(), store.clone(), events.clone()).unwrap();
    let service = TicketService::new(
        core.clone(),
        store.clone(),
        Options {
            root: Some(dir.path().join("tickets")),
            clock: clock.clock(),
            attention: Some(attention.clone()),
            ..Options::default()
        },
    );
    let project_path = dir.path().join("proj");
    std::fs::create_dir_all(&project_path).unwrap();
    let project = store.peek(|db| db.project_for_path(&project_path.to_string_lossy(), Some("proj"), false)).unwrap().0;
    let sid = store.peek(|db| db.create_session(&project, StoreNewSession::new("worker", "build"))).unwrap().id;
    let id = service.create(&json!({"title": "Attention", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    service.link_session(&id, &sid).unwrap();
    service.detail(&id).unwrap();

    let before = events.of_kind("ticket.updated").len();
    core.state.lock().unwrap().running.insert(sid.clone());
    events.fire("session.status", Some(&sid), json!({"id": sid, "status": "busy"}));
    let updates = events.of_kind("ticket.updated");
    assert!(updates.len() > before);
    assert_eq!(updates.last().unwrap()["data"]["ids"], json!([id]));

    core.state.lock().unwrap().questions.push(json!({"id": "q1", "session_id": sid}));
    attention.load().unwrap();
    let detail = service.detail(&id).unwrap();
    assert_eq!(detail["needs_you"]["kind"], "session");
    assert_eq!(detail["needs_you"]["question"], "question");
}

#[test]
fn set_now_checks_decisions_question_and_session_linking() {
    let fix = Fixture::new();
    let project = fix.project("service");
    let sid = fix.session(&project, "worker");
    let id = fix
        .service
        .create(&json!({"title": "Service", "project": project.id, "done_when": [{"text": "one", "done": false}, {"text": "two", "done": false}]}))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fix.service.set_now(&id, "Next step").unwrap();
    fix.service.set_checks(&id, &[2]).unwrap();
    fix.service.add_decision(&id, "Keep it simple").unwrap();
    fix.service.set_question(&id, "decision", "Which?", &["A".into(), "B".into()], Some(1), &[]).unwrap();
    fix.service.link_session(&id, &sid).unwrap();
    let detail = fix.service.detail(&id).unwrap();
    assert_eq!(detail["now"], "Next step");
    assert_eq!(detail["done_when"][1]["done"], true);
    assert_eq!(detail["done_when"][0]["done"], false);
    assert_eq!(detail["decisions"][0]["text"], "Keep it simple");
    assert_eq!(detail["needs_you"]["recommended"], 1);
    assert_eq!(detail["session"]["id"], sid);
    assert_eq!(detail["sessions"][0]["title"], "worker");
    assert_eq!(detail["sessions"][0]["archived"], false);
    let detail = fix.service.clear_question(&id).unwrap();
    assert!(detail["needs_you"].is_null());
    assert!(detail["log"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_hand_edit_is_published_by_the_periodic_tick_without_a_listing() {
    let fix = Fixture::ticked(0.05);
    let id = fix.create("Tick");
    fix.service.start();
    let before = fix.events.of_kind("ticket.updated").len();
    let path = fix.root().join(format!("{id}.md"));
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("## Now\n", "## Now\nTick edit.\n")).unwrap();
    let mut seen = false;
    for _ in 0..80 {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let events = fix.events.of_kind("ticket.updated");
        if events.len() > before {
            assert_eq!(events.last().unwrap()["data"]["ids"], json!([id]));
            seen = true;
            break;
        }
    }
    fix.service.stop().await;
    assert!(seen, "the tick publishes ticket.updated after a hand edit");
}

#[tokio::test]
async fn the_periodic_tick_publishes_a_missed_session_change() {
    let fix = Fixture::ticked(0.05);
    let project = fix.project("tick-session");
    let sid = fix.session(&project, "worker");
    let id = fix.service.create(&json!({"title": "Tick session", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fix.core.state.lock().unwrap().running.insert(sid.clone());
    fix.service.link_session(&id, &sid).unwrap();
    fix.service.start();
    let before = fix.events.of_kind("ticket.updated").len();
    fix.core.state.lock().unwrap().running.remove(&sid);
    let mut seen = false;
    for _ in 0..80 {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let events = fix.events.of_kind("ticket.updated");
        if events.len() > before {
            assert_eq!(events.last().unwrap()["data"]["ids"], json!([id]));
            seen = true;
            break;
        }
    }
    fix.service.stop().await;
    assert!(seen, "the tick publishes a missed session change");
}

#[tokio::test]
async fn startup_reload_catches_a_session_change_before_the_first_listing() {
    let fix = Fixture::ticked(10.0);
    let project = fix.project("startup");
    let sid = fix.session(&project, "worker");
    let root = fix.root();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("NEX-1.md"),
        "---\nid: NEX-1\ntitle: Startup\nproject: null\nstatus: in_progress\nsessions: [".to_owned()
            + &sid
            + "]\ncreated: 2027-01-01T10:00:00+00:00\nupdated: 2027-01-01T10:00:00+00:00\n---\n## Goal\nG\n\n## Now\nN\n",
    )
    .unwrap();
    let fresh = TicketService::new(
        fix.core.clone(),
        fix.store.clone(),
        Options { root: Some(root), clock: fix.clock.clock(), tick_seconds: 10.0, attention: None },
    );
    fresh.start();
    let before = fix.events.of_kind("ticket.updated").len();
    fix.core.state.lock().unwrap().running.insert(sid.clone());
    fix.events.fire("session.status", Some(&sid), json!({"id": sid, "status": "busy"}));
    let events = fix.events.of_kind("ticket.updated");
    fresh.stop().await;
    assert_eq!(events.len(), before + 1);
    assert_eq!(events.last().unwrap()["data"]["ids"], json!(["NEX-1"]));
}

#[test]
fn session_events_publish_only_when_the_visible_session_state_changes() {
    let fix = Fixture::new();
    let project = fix.project("visible");
    let sid = fix.session(&project, "worker");
    let id = fix.service.create(&json!({"title": "Visible", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fix.service.link_session(&id, &sid).unwrap();
    let before = fix.events.of_kind("ticket.updated").len();
    for _ in 0..5 {
        fix.events.fire("session.updated", Some(&sid), json!({"id": sid, "title": "worker"}));
    }
    assert_eq!(fix.events.of_kind("ticket.updated").len(), before, "unrelated updates publish nothing");
    fix.core.state.lock().unwrap().running.insert(sid.clone());
    fix.events.fire("session.status", Some(&sid), json!({"id": sid, "status": "busy"}));
    let updates = fix.events.of_kind("ticket.updated");
    assert_eq!(updates.len(), before + 1, "busy change publishes once");
    assert_eq!(updates.last().unwrap()["data"]["ids"], json!([id]));
    fix.events.fire("session.updated", Some(&sid), json!({"id": sid, "title": "worker"}));
    assert_eq!(fix.events.of_kind("ticket.updated").len(), before + 1);
    fix.core.state.lock().unwrap().running.remove(&sid);
    fix.events.fire("session.status", Some(&sid), json!({"id": sid, "status": "idle"}));
    assert_eq!(fix.events.of_kind("ticket.updated").len(), before + 2);
}

#[test]
fn patching_status_logs_and_done_clears_needs_you() {
    let fix = Fixture::new();
    let a = fix.create("Decision ticket");
    fix.service.set_question(&a, "decision", "Which?", &["A".into(), "B".into()], Some(1), &[]).unwrap();
    let detail = fix.service.patch(&a, &json!({"status": "done"})).unwrap();
    assert_eq!(detail["status"], "done");
    assert!(detail["needs_you"].is_null());
    assert!(!detail["done_at"].is_null());
    let entry = detail["log"].as_array().unwrap().last().unwrap();
    assert_eq!((entry["by"].as_str(), entry["text"].as_str()), (Some("user"), Some("Moved to Done")));

    let b = fix.create("Review ticket");
    fix.service.set_question(&b, "review", "Looks right?", &[], None, &[]).unwrap();
    let detail = fix.service.patch(&b, &json!({"status": "done"})).unwrap();
    assert!(detail["needs_you"].is_null());
    let entry = detail["log"].as_array().unwrap().last().unwrap();
    assert_eq!((entry["by"].as_str(), entry["text"].as_str()), (Some("user"), Some("Accepted")));

    let c = fix.create("Status ticket");
    let detail = fix.service.patch(&c, &json!({"status": "in_progress"})).unwrap();
    assert_eq!(detail["log"].as_array().unwrap().last().unwrap()["text"], "Moved to In progress");
    let detail = fix.service.patch(&c, &json!({"status": "todo"})).unwrap();
    assert_eq!(detail["log"].as_array().unwrap().last().unwrap()["text"], "Moved to To do");
    let count = detail["log"].as_array().unwrap().len();
    let detail = fix.service.patch(&c, &json!({"status": "todo"})).unwrap();
    assert_eq!(detail["log"].as_array().unwrap().len(), count);
}

#[test]
fn tool_definition_is_short_and_names_every_action_and_field() {
    let definition = tool::definition();
    assert_eq!(definition.name, "ticket");
    for action in tool::ACTIONS {
        assert!(definition.description.contains(action), "{action} missing");
        assert!(definition.parameters["properties"]["action"]["enum"].as_array().unwrap().contains(&json!(action)));
    }
    for field in [
        "id",
        "status",
        "scope",
        "title",
        "goal",
        "done_when",
        "now",
        "log",
        "decision",
        "check",
        "images",
        "plan",
        "kind",
        "question",
        "options",
        "recommended",
    ] {
        assert!(definition.parameters["properties"].get(field).is_some(), "{field} missing");
    }
    assert!(definition.description.contains("ask for a review instead"));
    assert!(definition.description.chars().count() < 900, "definition is paid for in every session");
}

#[tokio::test]
async fn tool_lists_gets_and_creates_tickets() {
    let fix = Fixture::new();
    let project = fix.project("Tool");
    let sid = fix.session(&project, "worker");
    let session = fix.session_row(&sid);
    let created = tool::run(
        &fix.service,
        &session,
        &json!({
            "action": "create", "title": "First", "goal": "Do it", "done_when": ["one", "two"]
        }),
    )
    .await
    .unwrap();
    assert!(created.contains("todo"), "{created}");
    let global = tool::run(
        &fix.service,
        &session,
        &json!({
            "action": "create", "title": "Global", "goal": "Elsewhere", "scope": "global"
        }),
    )
    .await
    .unwrap();
    assert!(global.contains("GEN-1"), "{global}");
    let detail = fix.service.detail("TOO-1").unwrap();
    assert_eq!(detail["status"], "todo");
    assert_eq!(detail["project_id"], project.id);
    assert!(detail["session"].is_null());

    let line = tool::run(&fix.service, &session, &json!({"action": "list"})).await.unwrap();
    assert_eq!(line.lines().count(), 1, "{line}");
    assert!(line.contains("TOO-1") && line.contains("First"), "{line}");
    let global_line = tool::run(&fix.service, &session, &json!({"action": "list", "scope": "global"})).await.unwrap();
    assert_eq!(global_line.lines().count(), 1, "{global_line}");
    assert!(global_line.contains("GEN-1"), "{global_line}");
    let all =
        tool::run(&fix.service, &session, &json!({"action": "list", "scope": "all", "status": "todo"})).await.unwrap();
    assert_eq!(all.lines().count(), 2, "{all}");
    let done =
        tool::run(&fix.service, &session, &json!({"action": "list", "scope": "all", "status": "done"})).await.unwrap();
    assert_eq!(done, "No tickets.");

    // 25 log entries: get shows only the last 20 and the ticket's path and rules.
    for index in 0..25 {
        fix.service.append_log("TOO-1", &sid, &format!("entry-{index:02}"), &[]).unwrap();
    }
    let brief = tool::run(&fix.service, &session, &json!({"action": "get", "id": "TOO-1"})).await.unwrap();
    assert_eq!(brief.matches("entry-").count(), 20, "{brief}");
    assert!(!brief.contains("entry-00") && brief.contains("entry-24"), "{brief}");
    assert!(brief.contains("Keep Now and the log short and current"), "{brief}");
    assert!(brief.contains(&fix.root().join("TOO-1.md").to_string_lossy().to_string()), "{brief}");
    let stored = tool::run(&fix.service, &session, &json!({"action": "get", "id": "TOO-1"})).await.unwrap();
    assert_eq!(stored, brief);
}

#[tokio::test]
async fn tool_take_checks_busy_and_in_progress_conflicts_and_links_the_session() {
    let fix = Fixture::new();
    let project = fix.project("Take");
    let one = fix.session(&project, "one");
    let two = fix.session(&project, "two");
    let first = fix.session_row(&one);
    let second = fix.session_row(&two);
    let id = fix.service.create(&json!({"title": "Take me", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let took = tool::run(&fix.service, &first, &json!({"action": "take", "id": id})).await.unwrap();
    assert!(took.contains("in_progress"), "{took}");
    let detail = fix.service.detail(&id).unwrap();
    assert_eq!(detail["status"], "in_progress");
    assert_eq!(detail["sessions"][0]["id"], one);
    assert_eq!(detail["log"].as_array().unwrap().last().unwrap()["by"], "nexus");
    assert_eq!(detail["log"].as_array().unwrap().last().unwrap()["text"], "Started");
    assert_eq!(fix.service.ticket_for_session(&one), Some(json!({"id": id, "title": "Take me"})));
    assert!(fix.service.ticket_for_session(&two).is_none());

    // Taking the same ticket again from the same session is a no-op.
    let entries = detail["log"].as_array().unwrap().len();
    tool::run(&fix.service, &first, &json!({"action": "take", "id": id})).await.unwrap();
    assert_eq!(fix.service.detail(&id).unwrap()["log"].as_array().unwrap().len(), entries);

    // Another session cannot take it while this one runs.
    fix.core.state.lock().unwrap().running.insert(one.clone());
    let busy = tool::run(&fix.service, &second, &json!({"action": "take", "id": id})).await.unwrap_err();
    assert!(busy.0.contains("busy"), "{}", busy.0);
    fix.core.state.lock().unwrap().running.remove(&one);

    let moved = tool::run(&fix.service, &second, &json!({"action": "take", "id": id})).await.unwrap();
    assert!(moved.contains("in_progress"), "{moved}");
    let detail = fix.service.detail(&id).unwrap();
    assert_eq!(detail["sessions"].as_array().unwrap().last().unwrap()["id"], two);
    assert_eq!(fix.service.ticket_for_session(&one), None);

    // A session working on one in-progress ticket cannot take a second one.
    let other = fix.create("Other");
    let conflict = tool::run(&fix.service, &second, &json!({"action": "take", "id": other})).await.unwrap_err();
    assert!(conflict.0.contains("in progress") && conflict.0.contains(&id), "{}", conflict.0);
}

#[tokio::test]
async fn tool_updates_atomically_with_real_pictures_and_refuses_done() {
    let fix = Fixture::new();
    let project = fix.project("Update");
    let sid = fix.session(&project, "worker");
    let session = fix.session_row(&sid);
    let id = fix
        .service
        .create(&json!({
            "title": "Update me", "project": project.id,
            "done_when": [{"text": "one", "done": false}, {"text": "two", "done": false}]
        }))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    tool::run(&fix.service, &session, &json!({"action": "take", "id": id})).await.unwrap();

    let png = b"\x89PNG\r\n\x1a\npicture-bytes";
    std::fs::write(std::path::Path::new(&project.path).join("shot.png"), png).unwrap();
    let result = tool::run(
        &fix.service,
        &session,
        &json!({
            "action": "update", "now": "Next", "log": "Built it", "decision": "Use SQLite",
            "check": [2], "done_when": ["one", "two", "three"], "images": ["shot.png"]
        }),
    )
    .await
    .unwrap();
    assert!(result.contains("Updated"), "{result}");
    let detail = fix.service.detail(&id).unwrap();
    assert_eq!(detail["now"], "Next");
    assert_eq!(detail["done_when"][1]["done"], true);
    assert_eq!(detail["done_when"].as_array().unwrap().len(), 3);
    assert_eq!(detail["decisions"][0]["text"], "Use SQLite");
    let entry = detail["log"].as_array().unwrap().last().unwrap();
    assert_eq!(entry["by"], sid);
    assert_eq!(entry["text"], "Built it");
    assert_eq!(entry["images"], json!(["shot.png"]));
    assert_eq!(std::fs::read(fix.root().join("files").join(&id).join("shot.png")).unwrap(), png);

    // An invalid picture leaves no copied picture and no ticket change.
    std::fs::write(std::path::Path::new(&project.path).join("good.png"), png).unwrap();
    std::fs::write(std::path::Path::new(&project.path).join("bad.png"), b"not a picture").unwrap();
    let before = fix.service.detail(&id).unwrap();
    let failed = tool::run(
        &fix.service,
        &session,
        &json!({
            "action": "update", "now": "Never", "images": ["good.png", "bad.png"]
        }),
    )
    .await
    .unwrap_err();
    assert!(failed.0.contains("PNG"), "{}", failed.0);
    let after = fix.service.detail(&id).unwrap();
    assert_eq!(before, after);
    assert!(!fix.root().join("files").join(&id).join("good.png").exists());

    let done = tool::run(&fix.service, &session, &json!({"action": "update", "status": "done"})).await.unwrap_err();
    assert!(done.0.contains("ask for a review instead"), "{}", done.0);
    assert_eq!(fix.service.detail(&id).unwrap()["status"], "in_progress");

    let check =
        tool::run(&fix.service, &session, &json!({"action": "update", "now": "No", "check": [9]})).await.unwrap_err();
    assert!(check.0.contains("no checklist item 9"), "{}", check.0);
    assert_eq!(fix.service.detail(&id).unwrap()["now"], "Next");
    let long =
        tool::run(&fix.service, &session, &json!({"action": "update", "log": "l".repeat(281)})).await.unwrap_err();
    assert!(long.0.contains("280"), "{}", long.0);
}

#[tokio::test]
async fn tool_ask_keeps_in_progress_sets_needs_you_and_tells_the_agent_to_end_its_turn() {
    let fix = Fixture::new();
    let project = fix.project("Ask");
    let sid = fix.session(&project, "worker");
    let session = fix.session_row(&sid);
    let id = fix.service.create(&json!({"title": "Ask me", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let png = b"\x89PNG\r\n\x1a\npicture-bytes";
    std::fs::write(std::path::Path::new(&project.path).join("ask.png"), png).unwrap();
    let result = tool::run(
        &fix.service,
        &session,
        &json!({
            "action": "ask", "id": id, "kind": "decision", "question": "Keep it?",
            "options": ["Remove it", "Keep it"], "recommended": 1, "images": ["ask.png"]
        }),
    )
    .await
    .unwrap();
    assert!(result.contains("end your turn"), "{result}");
    let detail = fix.service.detail(&id).unwrap();
    assert_eq!(detail["status"], "in_progress");
    assert_eq!(detail["needs_you"]["kind"], "decision");
    assert_eq!(detail["needs_you"]["question"], "Keep it?");
    assert_eq!(detail["needs_you"]["recommended"], 1);
    assert_eq!(detail["needs_you"]["images"], json!(["ask.png"]));
    assert_eq!(std::fs::read(fix.root().join("files").join(&id).join("ask.png")).unwrap(), png);

    // update and ask without id or a session ticket name take.
    let fresh_sid = fix.session(&project, "fresh");
    let fresh = fix.session_row(&fresh_sid);
    let missing = tool::run(&fix.service, &fresh, &json!({"action": "update", "now": "x"})).await.unwrap_err();
    assert!(missing.0.contains("take"), "{}", missing.0);
    let missing = tool::run(&fix.service, &fresh, &json!({"action": "ask", "kind": "question"})).await.unwrap_err();
    assert!(missing.0.contains("take"), "{}", missing.0);
}

#[test]
fn handoff_archive_and_directory_facts_update_the_linked_ticket() {
    let fix = Fixture::new();
    let project = fix.project("Facts");
    let old = fix.session(&project, "old");
    let new = fix.session(&project, "new");
    let id = fix.service.create(&json!({"title": "Facts", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fix.service.take(&id, &old).unwrap();
    fix.service.set_directory_fact(&old, Some("/tmp/wt/one"), Some("feature")).unwrap();
    let detail = fix.service.detail(&id).unwrap();
    assert_eq!(detail["worktree"], "/tmp/wt/one");
    assert_eq!(detail["branch"], "feature");

    fix.service.handoff_link(&old, &new).unwrap();
    let detail = fix.service.detail(&id).unwrap();
    assert_eq!(detail["sessions"].as_array().unwrap().last().unwrap()["id"], new);
    let entry = detail["log"].as_array().unwrap().last().unwrap();
    assert_eq!((entry["by"].as_str(), entry["text"].as_str()), (Some("nexus"), Some("Handed off")));
    assert_eq!(fix.service.ticket_for_session(&old), None);
    assert_eq!(fix.service.ticket_for_session(&new).unwrap()["id"], id);

    // A directory fact only touches the ticket whose current session is this one.
    fix.service.set_directory_fact(&old, Some("/tmp/wt/wrong"), Some("wrong")).unwrap();
    assert_eq!(fix.service.detail(&id).unwrap()["worktree"], "/tmp/wt/one");
    fix.service.set_directory_fact(&new, None, Some("ignored")).unwrap();
    let detail = fix.service.detail(&id).unwrap();
    assert!(detail["worktree"].is_null() && detail["branch"].is_null());

    fix.service.session_archived(std::slice::from_ref(&old)).unwrap();
    assert_eq!(fix.service.detail(&id).unwrap()["log"].as_array().unwrap().len(), 2);
    fix.service.session_archived(std::slice::from_ref(&new)).unwrap();
    let entry = fix.service.detail(&id).unwrap()["log"].as_array().unwrap().last().unwrap().clone();
    assert_eq!((entry["by"].as_str(), entry["text"].as_str()), (Some("nexus"), Some("Session archived")));
}

#[tokio::test]
async fn start_continues_an_idle_session_or_starts_a_new_one_with_the_ticket_settings() {
    let fix = Fixture::new();
    let project = fix.project("start");
    let id = fix
        .service
        .create(&json!({"title": "Work", "goal": "Do the work.", "project": project.id,
                        "agent": "orchestrate", "model": "scripted/m", "effort": "high",
                        "run_in": "checkout"}))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let started = fix.service.start_ticket(&id, &json!({})).await.unwrap();
    assert_eq!(started["created"], true);
    let sid = started["session"]["id"].as_str().unwrap().to_owned();
    assert_eq!(started["session"]["archived"], false);
    let row = fix.session_row(&sid);
    assert_eq!(row.title, "Work");
    assert_eq!(row.agent, "orchestrate");
    assert_eq!(row.model, "scripted/m");
    assert_eq!(row.effort.as_deref(), Some("high"));
    assert_eq!(row.directory, project.path);
    let detail = started["ticket"].clone();
    assert_eq!(detail["status"], "in_progress");
    assert_eq!(detail["sessions"].as_array().unwrap().len(), 1);
    let entry = detail["log"].as_array().unwrap().last().unwrap();
    assert_eq!((entry["by"].as_str(), entry["text"].as_str()), (Some("nexus"), Some("Started")));
    let prompts = fix.core.state.lock().unwrap().prompts.clone();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].0, sid);
    assert_eq!(prompts[0].2.as_deref(), Some("ticket"));
    let brief = &prompts[0].1;
    assert!(brief.starts_with(&format!("# {id}: Work\n")), "{brief}");
    assert!(brief.contains("Status: in_progress"), "{brief}");
    assert!(!brief.contains("Status: todo"), "{brief}");
    assert!(brief.contains("Goal:\nDo the work."), "{brief}");
    assert!(brief.contains("Rules:"), "{brief}");
    assert!(!brief.contains("## Request"), "{brief}");

    let continued = fix.service.start_ticket(&id, &json!({"text": "carry on"})).await.unwrap();
    assert_eq!(continued["created"], false);
    assert_eq!(continued["session"]["id"], sid.as_str());
    let entry = continued["ticket"]["log"].as_array().unwrap().last().unwrap().clone();
    assert_eq!((entry["by"].as_str(), entry["text"].as_str()), (Some("nexus"), Some("Continued")));
    let prompts = fix.core.state.lock().unwrap().prompts.clone();
    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts[1].1, "carry on");
    assert_eq!(prompts[1].2.as_deref(), Some("ticket"));

    let continued = fix.service.start_ticket(&id, &json!({})).await.unwrap();
    assert_eq!(continued["created"], false);
    assert_eq!(fix.core.state.lock().unwrap().prompts[2].1, format!("Continue with {id}."));

    fix.service.patch(&id, &json!({"status": "done"})).unwrap();
    let done = fix.service.detail(&id).unwrap();
    assert_eq!(done["status"], "done");
    assert!(!done["done_at"].is_null());
    let again = fix.service.start_ticket(&id, &json!({"text": "back"})).await.unwrap();
    assert_eq!(again["ticket"]["status"], "in_progress");
    assert!(again["ticket"]["done_at"].is_null());
}

#[tokio::test]
async fn start_refuses_a_busy_session() {
    let fix = Fixture::new();
    let project = fix.project("busy");
    let id = fix.service.create(&json!({"title": "Busy", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let started = fix.service.start_ticket(&id, &json!({})).await.unwrap();
    let sid = started["session"]["id"].as_str().unwrap().to_owned();
    fix.core.state.lock().unwrap().running.insert(sid);
    let before = fix.service.detail(&id).unwrap();
    let error = fix.service.start_ticket(&id, &json!({"text": "more"})).await.unwrap_err();
    assert_eq!(error.status(), 409);
    assert!(error.message().contains("busy"), "{}", error.message());
    assert_eq!(fix.core.state.lock().unwrap().prompts.len(), 1);
    assert_eq!(fix.service.detail(&id).unwrap()["revision"], before["revision"]);
}

#[tokio::test]
async fn start_after_archive_opens_a_new_session_with_earlier_ids_and_the_request_in_the_brief() {
    let fix = Fixture::new();
    let project = fix.project("archive");
    let id = fix.service.create(&json!({"title": "Archived", "project": project.id, "run_in": "checkout"})).unwrap()
        ["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let old = fix.service.start_ticket(&id, &json!({})).await.unwrap()["session"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fix.core.archive_session(&old, true, false).unwrap();
    let next = fix
        .service
        .start_ticket(&id, &json!({"agent": "build", "text": "after archive"}))
        .await
        .unwrap();
    assert_eq!(next["created"], true);
    let new_sid = next["session"]["id"].as_str().unwrap().to_owned();
    assert_ne!(new_sid, old);
    let row = fix.session_row(&new_sid);
    assert_eq!(row.title, "Archived");
    assert_eq!(row.agent, "build");
    assert_eq!(row.directory, project.path);
    let prompts = fix.core.state.lock().unwrap().prompts.clone();
    let brief = &prompts.last().unwrap().1;
    assert!(brief.contains(&format!("Sessions: {old}")), "{brief}");
    assert!(brief.contains("## Request\nafter archive"), "{brief}");
    assert_eq!(prompts.last().unwrap().2.as_deref(), Some("ticket"));
    let detail = next["ticket"].clone();
    let sessions: Vec<&str> =
        detail["sessions"].as_array().unwrap().iter().filter_map(|s| s["id"].as_str()).collect();
    assert_eq!(sessions, vec![old.as_str(), new_sid.as_str()]);
    let entry = detail["log"].as_array().unwrap().last().unwrap();
    assert_eq!(
        (entry["by"].as_str(), entry["text"].as_str()),
        (Some("nexus"), Some("Continued in a new session"))
    );
}

#[tokio::test]
async fn start_uses_a_recorded_worktree_when_present_and_the_checkout_with_a_note_when_gone() {
    let fix = Fixture::new();
    let project = fix.project("worktree");
    let id = fix.service.create(&json!({"title": "Worktree", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let worktree = fix.dir.path().join("wt-one");
    std::fs::create_dir_all(&worktree).unwrap();
    let wt = worktree.to_string_lossy().into_owned();
    fix.service.set_location(&id, Some(&wt), Some("feature")).unwrap();
    let there = fix.service.start_ticket(&id, &json!({})).await.unwrap();
    let sid = there["session"]["id"].as_str().unwrap().to_owned();
    assert_eq!(fix.session_row(&sid).directory, wt);
    let brief = fix.core.state.lock().unwrap().prompts.last().unwrap().1.clone();
    assert!(!brief.contains("is gone"), "{brief}");
    assert!(brief.contains(&format!("Worktree: {wt}")), "{brief}");

    fix.core.archive_session(&sid, true, false).unwrap();
    let gone_path = fix.dir.path().join("wt-gone");
    let gone = gone_path.to_string_lossy().into_owned();
    fix.service.set_location(&id, Some(&gone), Some("feature")).unwrap();
    let next = fix.service.start_ticket(&id, &json!({})).await.unwrap();
    let new_sid = next["session"]["id"].as_str().unwrap().to_owned();
    assert_eq!(fix.session_row(&new_sid).directory, project.path);
    let brief = fix.core.state.lock().unwrap().prompts.last().unwrap().1.clone();
    assert!(brief.contains(&format!("The worktree {gone} is gone")), "{brief}");
    let detail = next["ticket"].clone();
    assert!(detail["worktree"].is_null() && detail["branch"].is_null(), "{detail}");
}

#[tokio::test]
async fn start_global_ticket_needs_an_existing_directory_for_a_new_session() {
    let fix = Fixture::new();
    let id = fix.service.create(&json!({"title": "Global"})).unwrap()["id"].as_str().unwrap().to_owned();
    let missing = fix.service.start_ticket(&id, &json!({})).await.unwrap_err();
    assert_eq!(missing.status(), 400);
    assert!(missing.message().contains("directory"), "{}", missing.message());
    let nowhere = fix.service.start_ticket(&id, &json!({"directory": fix.dir.path().join("nope")})).await.unwrap_err();
    assert!(nowhere.message().contains("does not exist"), "{}", nowhere.message());
    let directory = fix.dir.path().join("global-dir");
    std::fs::create_dir_all(&directory).unwrap();
    let started = fix
        .service
        .start_ticket(&id, &json!({"directory": directory.to_string_lossy(), "text": "go"}))
        .await
        .unwrap();
    assert_eq!(started["created"], true);
    let sid = started["session"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        fix.session_row(&sid).directory,
        directory.canonicalize().unwrap().to_string_lossy()
    );
}

#[tokio::test]
async fn start_with_worktree_only_sets_it_on_a_first_start() {
    let fix = Fixture::new();
    let id = fix.service.create(&json!({"title": "Fresh", "run_in": "worktree"})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The mock runtime does not create worktrees; the request still reaches creation with worktree set and
    // without a recorded worktree directory.
    let directory = fix.dir.path().join("repo");
    std::fs::create_dir_all(&directory).unwrap();
    let started = fix
        .service
        .start_ticket(&id, &json!({"directory": directory.to_string_lossy(), "run_in": "checkout"}))
        .await
        .unwrap();
    assert_eq!(started["created"], true);
    let bad = fix.service.start_ticket(&id, &json!({"run_in": "somewhere"})).await.unwrap_err();
    assert!(bad.message().contains("run_in"), "{}", bad.message());
}

#[tokio::test]
async fn answer_checks_the_question_and_option_and_clears_needs_you() {
    let fix = Fixture::new();
    let project = fix.project("answer");
    let sid = fix.session(&project, "worker");
    let id = fix.service.create(&json!({"title": "Answer", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fix.service.take(&id, &sid).unwrap();
    let none = fix.service.answer_ticket(&id, &json!({"text": "hi"})).await.unwrap_err();
    assert_eq!(none.status(), 409);
    assert!(none.message().contains("no question"), "{}", none.message());
    fix.service.set_question(&id, "decision", "Which?", &["A".into(), "B".into()], Some(1), &[]).unwrap();
    let empty = fix.service.answer_ticket(&id, &json!({})).await.unwrap_err();
    assert!(empty.message().contains("option or text"), "{}", empty.message());
    let bad = fix.service.answer_ticket(&id, &json!({"option": 3})).await.unwrap_err();
    assert!(bad.message().contains("no option 3"), "{}", bad.message());
    let answered = fix
        .service
        .answer_ticket(&id, &json!({"option": 1, "text": "and quickly"}))
        .await
        .unwrap();
    assert_eq!(answered["created"], false);
    assert_eq!(answered["session"]["id"], sid.as_str());
    let prompts = fix.core.state.lock().unwrap().prompts.clone();
    assert_eq!(prompts.last().unwrap().1, format!("Answer to {id}: 1. A\nand quickly"));
    assert_eq!(prompts.last().unwrap().2.as_deref(), Some("ticket"));
    let detail = answered["ticket"].clone();
    assert!(detail["needs_you"].is_null(), "{detail}");
    let log = detail["log"].as_array().unwrap();
    let user = log.len() - 2;
    assert_eq!(log[user]["by"], "user");
    assert!(log[user]["text"].as_str().unwrap().starts_with("Answered: 1. A"), "{detail}");
    assert_eq!(log[user + 1]["by"], "nexus");
    assert_eq!(log[user + 1]["text"], "Continued");
}

#[tokio::test]
async fn answer_to_a_review_is_sent_back_and_long_answers_are_shortened_only_in_the_log() {
    let fix = Fixture::new();
    let project = fix.project("review");
    let sid = fix.session(&project, "worker");
    let id = fix.service.create(&json!({"title": "Review", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fix.service.take(&id, &sid).unwrap();
    fix.service.set_question(&id, "review", "Ready?", &[], None, &[]).unwrap();
    let long: String = "x".repeat(400);
    let answered = fix.service.answer_ticket(&id, &json!({"text": long})).await.unwrap();
    let prompts = fix.core.state.lock().unwrap().prompts.clone();
    assert_eq!(prompts.last().unwrap().1, format!("Sent back: {long}"));
    let detail = answered["ticket"].clone();
    let entry = detail["log"].as_array().unwrap().iter().rev().find(|e| e["by"] == "user").unwrap();
    assert!(entry["text"].as_str().unwrap().chars().count() <= files::LIMIT_LOG, "{entry}");
    assert!(entry["text"].as_str().unwrap().ends_with('…'), "{entry}");
}

#[tokio::test]
async fn answer_after_archive_starts_a_new_session_and_sends_the_answer() {
    let fix = Fixture::new();
    let project = fix.project("answer-archive");
    let id = fix.service.create(&json!({"title": "Old", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let old = fix.service.start_ticket(&id, &json!({})).await.unwrap()["session"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fix.service.set_question(&id, "decision", "Keep?", &["Keep".into()], None, &[]).unwrap();
    fix.core.archive_session(&old, true, false).unwrap();
    let answered = fix.service.answer_ticket(&id, &json!({"option": 1})).await.unwrap();
    assert_eq!(answered["created"], true);
    let new_sid = answered["session"]["id"].as_str().unwrap().to_owned();
    assert_ne!(new_sid, old);
    let prompt = fix.core.state.lock().unwrap().prompts.last().unwrap().1.clone();
    assert!(prompt.contains(&format!("Sessions: {old}")), "{prompt}");
    assert!(prompt.contains("Status: in_progress"), "{prompt}");
    assert!(!prompt.contains("Needs you (decision):"), "{prompt}");
    assert!(
        prompt.contains(&format!("## Answer\nKeep?\n1. Keep\nAnswer to {id}: 1. Keep")),
        "{prompt}"
    );
    let detail = answered["ticket"].clone();
    assert!(detail["needs_you"].is_null());
    let entry = detail["log"].as_array().unwrap().last().unwrap();
    assert_eq!((entry["by"].as_str(), entry["text"].as_str()), (Some("nexus"), Some("Continued in a new session")));
}

#[tokio::test]
async fn start_with_a_pending_question_keeps_the_needs_you_section() {
    let fix = Fixture::new();
    let project = fix.project("pending");
    let id = fix.service.create(&json!({"title": "Pending", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fix.service
        .set_question(&id, "decision", "Which?", &["A".into(), "B".into()], Some(1), &[])
        .unwrap();
    fix.service.start_ticket(&id, &json!({})).await.unwrap();
    let prompt = fix.core.state.lock().unwrap().prompts.last().unwrap().1.clone();
    assert!(prompt.contains("\nNeeds you (decision):\nWhich?\n1. A (recommended)\n2. B\n"), "{prompt}");
    assert!(!prompt.contains("## Answer"), "{prompt}");
}

#[tokio::test]
async fn answer_while_waiting_in_the_session_is_refused_there() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("nexus.db")).unwrap();
    let events = crate::testing::TestEvents::new();
    let core = crate::testing::TestCore::new(store.clone(), events.clone(), Arc::new(crate::testing::TestMcp::default()));
    let clock = crate::testing::TestClock::new(1_800_000_000.0);
    let attention = Attention::new(core.clone(), store.clone(), events.clone()).unwrap();
    let service = TicketService::new(
        core.clone(),
        store.clone(),
        Options {
            root: Some(dir.path().join("tickets")),
            clock: clock.clock(),
            attention: Some(attention.clone()),
            ..Options::default()
        },
    );
    let path = dir.path().join("proj");
    std::fs::create_dir_all(&path).unwrap();
    let project = store.peek(|db| db.project_for_path(&path.to_string_lossy(), Some("proj"), false)).unwrap().0;
    let sid = store.peek(|db| db.create_session(&project, StoreNewSession::new("worker", "build"))).unwrap().id;
    let id = service.create(&json!({"title": "Live", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    service.link_session(&id, &sid).unwrap();
    core.state.lock().unwrap().questions.push(json!({"id": "q1", "session_id": sid}));
    attention.load().unwrap();
    let error = service.answer_ticket(&id, &json!({"text": "here"})).await.unwrap_err();
    assert_eq!(error.status(), 409);
    assert!(error.message().contains("answer it in its session"), "{}", error.message());
}

#[tokio::test]
async fn a_refused_prompt_leaves_the_ticket_unchanged_and_removes_the_new_session() {
    let fix = Fixture::new();
    let project = fix.project("refused");
    let id = fix.service.create(&json!({"title": "Refused", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fix.core.state.lock().unwrap().fail_prompt = Some("no model selected".into());
    let before = fix.service.detail(&id).unwrap();
    let error = fix.service.start_ticket(&id, &json!({"text": "hello"})).await.unwrap_err();
    assert!(error.message().contains("no model"), "{}", error.message());
    let after = fix.service.detail(&id).unwrap();
    assert_eq!(after["status"], "todo");
    assert_eq!(after["sessions"], json!([]));
    assert_eq!(after["log"], json!([]));
    assert_eq!(after["revision"], before["revision"]);
    let deleted = fix.core.state.lock().unwrap().deleted.clone();
    assert_eq!(deleted.len(), 1);

    fix.service.set_question(&id, "decision", "Q?", &[], None, &[]).unwrap();
    let before = fix.service.detail(&id).unwrap();
    let error = fix.service.answer_ticket(&id, &json!({"text": "an answer"})).await.unwrap_err();
    assert!(error.message().contains("no model"), "{}", error.message());
    let after = fix.service.detail(&id).unwrap();
    assert_eq!(after["revision"], before["revision"]);
    assert_eq!(after["needs_you"]["question"], "Q?");
    assert_eq!(fix.core.state.lock().unwrap().deleted.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn simultaneous_starts_create_only_one_session() {
    let fix = Fixture::new();
    let project = fix.project("race");
    let id = Arc::new(fix.service.create(&json!({"title": "Race", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned());
    let one = {
        let (service, id) = (fix.service.clone(), id.clone());
        tokio::spawn(async move { service.start_ticket(&id, &json!({"text": "one"})).await })
    };
    let two = {
        let (service, id) = (fix.service.clone(), id.clone());
        tokio::spawn(async move { service.start_ticket(&id, &json!({"text": "two"})).await })
    };
    let (a, b) = (one.await.unwrap(), two.await.unwrap());
    assert!(a.is_ok() || b.is_ok(), "one start should succeed");
    let detail = fix.service.detail(&id).unwrap();
    assert_eq!(detail["sessions"].as_array().unwrap().len(), 1, "{detail}");
    let created = [&a, &b].iter().filter(|r| r.as_ref().is_ok_and(|v| v["created"] == true)).count();
    assert_eq!(created, 1, "{a:?} {b:?}");
}

#[tokio::test]
async fn global_ticket_after_archive_reuses_the_earlier_session_project_and_directory() {
    let fix = Fixture::new();
    let project = fix.project("global-back");
    let sub = std::path::Path::new(&project.path).join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let mut new = StoreNewSession::new("old", "build");
    new.directory = Some(sub.to_string_lossy().into_owned());
    let sid = fix.store.peek(|db| db.create_session(&project, new.clone())).unwrap().id;
    let id = fix.service.create(&json!({"title": "Global back"})).unwrap()["id"].as_str().unwrap().to_owned();
    fix.service.link_session(&id, &sid).unwrap();

    // Start with no directory reuses the latest earlier session's project and directory.
    fix.core.archive_session(&sid, true, false).unwrap();
    let started = fix.service.start_ticket(&id, &json!({})).await.unwrap();
    assert_eq!(started["created"], true);
    let first = started["session"]["id"].as_str().unwrap().to_owned();
    let row = fix.session_row(&first);
    assert_eq!(row.project_id, project.id);
    assert_eq!(row.directory, sub.to_string_lossy());

    // A recorded worktree that still exists goes first, even without a directory.
    let worktree = fix.dir.path().join("global-wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let wt = worktree.to_string_lossy().into_owned();
    fix.service.set_location(&id, Some(&wt), Some("task")).unwrap();
    fix.core.archive_session(&first, true, false).unwrap();
    fix.service.set_question(&id, "decision", "Which?", &[], None, &[]).unwrap();
    let answered = fix.service.answer_ticket(&id, &json!({"text": "there"})).await.unwrap();
    let second = answered["session"]["id"].as_str().unwrap().to_owned();
    let row = fix.session_row(&second);
    assert_eq!(row.project_id, project.id);
    assert_eq!(row.directory, wt);

    // A directory that no longer exists falls back to that project's path.
    std::fs::remove_dir_all(&worktree).unwrap();
    fix.service.set_location(&id, None, None).unwrap();
    fix.core.archive_session(&second, true, false).unwrap();
    fix.service.set_question(&id, "decision", "Again?", &[], None, &[]).unwrap();
    let answered = fix.service.answer_ticket(&id, &json!({"text": "checkout"})).await.unwrap();
    let third = answered["session"]["id"].as_str().unwrap().to_owned();
    let row = fix.session_row(&third);
    assert_eq!(row.project_id, project.id);
    assert_eq!(row.directory, project.path);
}

#[tokio::test]
async fn queued_answer_clears_the_question_only_if_it_is_still_the_same() {
    let fix = Fixture::new();
    let project = fix.project("asked");
    let sid = fix.session(&project, "worker");
    let id = fix.service.create(&json!({"title": "Asked", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fix.service.link_session(&id, &sid).unwrap();
    fix.service.set_question(&id, "decision", "First?", &["A".into()], None, &[]).unwrap();
    let first = fix.service.detail(&id).unwrap()["needs_you"]["asked"].as_f64();
    fix.clock.advance(10.0);
    fix.service.set_question(&id, "decision", "Second?", &["B".into()], None, &[]).unwrap();
    let second = fix.service.detail(&id).unwrap()["needs_you"]["asked"].as_f64();
    assert_ne!(first, second);
    fix.service
        .record_turn(&id, &sid, false, Some("answer"), QuestionClear::IfAsked(first), false)
        .unwrap();
    let detail = fix.service.detail(&id).unwrap();
    assert_eq!(detail["needs_you"]["question"], "Second?", "{detail}");
    fix.service
        .record_turn(&id, &sid, false, Some("answer"), QuestionClear::IfAsked(second), false)
        .unwrap();
    assert!(fix.service.detail(&id).unwrap()["needs_you"].is_null());
}

#[tokio::test]
async fn a_failed_record_removes_a_newly_created_session() {
    use std::os::unix::fs::PermissionsExt;
    let fix = Fixture::new();
    let project = fix.project("record-fail");
    let id = fix.service.create(&json!({"title": "Fail", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let root = fix.root();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();
    let result = fix.service.start_ticket(&id, &json!({"text": "go"})).await;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(result.is_err());
    assert_eq!(fix.core.state.lock().unwrap().deleted.len(), 1);
    let detail = fix.service.detail(&id).unwrap();
    assert_eq!(detail["status"], "todo");
    assert_eq!(detail["sessions"], json!([]));
    assert_eq!(detail["log"], json!([]));
}

#[tokio::test]
async fn chat_and_manager_sessions_never_get_ticket_links_tools_or_route_effects() {
    let fix = Fixture::new();
    let project = fix.project("not-ticket");
    let id = fix.service.create(&json!({"title": "Not for chats", "project": project.id})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for kind in ["chat", "manager"] {
        let mut new = StoreNewSession::new("Not a ticket session", "build");
        new.kind = kind.into();
        let session = fix.store.db().create_session(&project, new).unwrap();
        fix.service.link_session(&id, &session.id).unwrap();
        assert_eq!(fix.service.ticket_for_session(&session.id), None);
        let error = fix.service.start_ticket(&id, &json!({})).await.unwrap_err();
        assert_eq!(error.status(), 409, "{kind}: {}", error.message());
        assert!(error.message().contains("cannot use tickets"), "{kind}: {}", error.message());
        assert!(fix.core.state.lock().unwrap().prompts.is_empty());
        assert_eq!(fix.service.detail(&id).unwrap()["status"], json!("todo"));
        let refused = tool::run(&fix.service, &session, &json!({"action": "list"})).await.unwrap_err().to_string();
        assert!(refused.contains("root sessions"), "{kind}: {refused}");
    }
}

fn listed(fix: &Fixture, status: &str) -> Vec<String> {
    let rows = fix.service.listing(None).unwrap();
    rows.iter()
        .filter(|r| r["status"] == status && r["archived"].is_null())
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn to_do_keeps_the_order_it_is_dragged_into_and_new_tickets_come_first() {
    let fix = Fixture::new();
    for title in ["one", "two", "three"] {
        fix.create(title);
        fix.clock.advance(10.0);
    }
    assert_eq!(listed(&fix, "todo"), ["GEN-3", "GEN-2", "GEN-1"]);
    let file = |id: &str| std::fs::read_to_string(fix.root().join(format!("{id}.md"))).unwrap();
    let before = file("GEN-1");
    fix.service.patch("GEN-2", &json!({"goal": "First\nparagraph.\n\nSecond."})).unwrap();
    let detail = fix.service.patch("GEN-1", &json!({"before": "GEN-2"})).unwrap();
    assert_eq!(fix.service.detail("GEN-2").unwrap()["about"], "First paragraph.");
    assert_eq!(detail["position"], 1);
    assert_eq!(listed(&fix, "todo"), ["GEN-3", "GEN-1", "GEN-2"]);
    assert_eq!(file("GEN-1"), before, "a new place does not touch the ticket");
    fix.service.patch("GEN-3", &json!({"after": "GEN-2"})).unwrap();
    assert_eq!(listed(&fix, "todo"), ["GEN-1", "GEN-2", "GEN-3"]);
    fix.clock.advance(10.0);
    fix.create("four");
    assert_eq!(listed(&fix, "todo"), ["GEN-4", "GEN-1", "GEN-2", "GEN-3"], "the order survives a new ticket");

    // A move takes its place in the same request; a place that is gone changes nothing.
    fix.service.patch("GEN-2", &json!({"status": "done"})).unwrap();
    assert_err_contains(fix.service.patch("GEN-1", &json!({"title": "No", "before": "GEN-2"})), "no longer in To do");
    assert_eq!(fix.service.detail("GEN-1").unwrap()["title"], "one");
    assert_err_contains(fix.service.patch("GEN-1", &json!({"status": "done", "before": "GEN-3"})), "only a To do");
    let back = fix.service.patch("GEN-2", &json!({"status": "todo", "before": "GEN-4"})).unwrap();
    assert_eq!(back["position"], 0);
    assert_eq!(listed(&fix, "todo")[0], "GEN-2");
}

#[test]
fn archiving_hides_a_ticket_until_it_is_restored_moved_or_asks() {
    let fix = Fixture::new();
    let project = fix.project("archive");
    let session = fix.session(&project, "Worker");
    let id = fix.create("Put away");
    let detail = fix.service.patch(&id, &json!({"archived": true})).unwrap();
    assert!(detail["archived"].is_number() && detail["position"].is_null() && detail["status"] == "todo");
    assert!(std::fs::read_to_string(fix.root().join(format!("{id}.md"))).unwrap().contains("\narchived: "));
    fix.service.patch(&id, &json!({"now": "Edited while away."})).unwrap();
    assert!(!fix.service.detail(&id).unwrap()["archived"].is_null(), "an edit does not bring it back");

    let restored = fix.service.patch(&id, &json!({"archived": false})).unwrap();
    assert!(restored["archived"].is_null() && restored["position"] == 0);
    fix.service.patch(&id, &json!({"archived": true})).unwrap();
    assert!(fix.service.patch(&id, &json!({"status": "in_progress"})).unwrap()["archived"].is_null());
    fix.service.patch(&id, &json!({"archived": true})).unwrap();
    assert!(fix.service.set_question(&id, "decision", "Now?", &[], None, &[]).unwrap()["archived"].is_null());
    fix.service.patch(&id, &json!({"archived": true})).unwrap();
    assert!(fix.service.take(&id, &session).unwrap()["archived"].is_null());

    fix.core.state.lock().unwrap().running.insert(session.clone());
    assert_err_contains(fix.service.patch(&id, &json!({"archived": true})), "busy session");
    fix.core.state.lock().unwrap().running.remove(&session);

    // A done ticket is also put away by its age, so restoring gives it a new day.
    fix.service.patch(&id, &json!({"status": "done"})).unwrap();
    let done = fix.service.detail(&id).unwrap()["done_at"].as_f64().unwrap();
    fix.clock.advance(200_000.0);
    assert!(fix.service.patch(&id, &json!({"archived": false})).unwrap()["done_at"].as_f64().unwrap() > done);
}

#[test]
fn undo_puts_back_the_file_the_question_and_the_place_but_never_a_later_change() {
    let fix = Fixture::new();
    for title in ["one", "two", "three"] {
        fix.create(title);
        fix.clock.advance(10.0);
    }
    let file = |id: &str| std::fs::read_to_string(fix.root().join(format!("{id}.md"))).unwrap();
    fix.service.patch("GEN-1", &json!({"status": "in_progress"})).unwrap();
    fix.service.set_question("GEN-1", "review", "Good?", &["Yes".into(), "No".into()], Some(1), &[]).unwrap();
    let asked = file("GEN-1");
    fix.clock.advance(5.0);
    let accepted = fix.service.patch("GEN-1", &json!({"status": "done"})).unwrap();
    assert!(accepted["needs_you"].is_null());
    let revision = accepted["revision"].as_str().unwrap().to_owned();
    let back = fix.service.undo("GEN-1", &revision).unwrap();
    assert_eq!(back["needs_you"]["question"], "Good?");
    assert_eq!(file("GEN-1"), asked, "the file is exactly as before");
    assert_err_contains(fix.service.undo("GEN-1", &revision), "no longer be undone");

    let moved = fix.service.patch("GEN-3", &json!({"after": "GEN-2"})).unwrap();
    assert_eq!(listed(&fix, "todo"), ["GEN-2", "GEN-3"]);
    fix.service.undo("GEN-3", moved["revision"].as_str().unwrap()).unwrap();
    assert_eq!(listed(&fix, "todo"), ["GEN-3", "GEN-2"]);

    let archived = fix.service.patch("GEN-2", &json!({"archived": true})).unwrap();
    fix.service.comment("GEN-2", "Said afterwards").unwrap();
    assert_err_contains(fix.service.undo("GEN-2", archived["revision"].as_str().unwrap()), "no longer be undone");
    assert!(file("GEN-2").contains("Said afterwards"));
}
