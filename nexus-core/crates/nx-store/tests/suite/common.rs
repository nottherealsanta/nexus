use std::path::PathBuf;
use std::sync::OnceLock;

use nx_store::bus::{Bus, QUEUE_MAX};
use nx_store::{NewSession, Store};
use nx_types::{EventSink, Message, Part, Project, Publish, Role, Text};
use serde_json::{Value, json};
use tempfile::TempDir;

/// One scratch `NEXUS10_HOME` for the whole binary: blobs must never land in the real home.
pub fn home() -> &'static PathBuf {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let path = std::env::temp_dir().join(format!("nx-store-test-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        // SAFETY: set once, before any test reads the environment through `home()`.
        unsafe { std::env::set_var("NEXUS10_HOME", &path) };
        path
    })
}

/// Await from a synchronous test or thread.
pub fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(future)
}

pub struct Env {
    pub dir: TempDir,
    pub store: Store,
    pub bus: Bus,
    pub project: Project,
    pub session: String,
}

/// A store with one project and one session, and a bus over it.
pub fn env() -> Env {
    home();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("nexus.db")).unwrap();
    let project = store.db().project_for_path(dir.path().to_str().unwrap(), None, false).unwrap().0;
    let session = store.db().create_session(&project, NewSession::new("mine", "build")).unwrap().id;
    let bus = Bus::new(Some(store.clone()), QUEUE_MAX);
    Env { dir, store, bus, project, session }
}

pub fn text(role: Role, body: &str) -> Message {
    Message::new(role, vec![Part::Text(Text { text: body.into(), ..Text::default() })])
}

impl Env {
    pub fn new_session(&self, title: &str) -> String {
        self.store.db().create_session(&self.project, NewSession::new(title, "build")).unwrap().id
    }

    pub fn publish_to(&self, session: &str, kind: &str, data: Value, turn: Option<&str>) -> Value {
        let to = Publish { turn_id: turn.map(str::to_owned), ..Publish::session(session) };
        self.bus.publish(kind, data, to).unwrap()
    }

    pub fn publish(&self, kind: &str, data: Value, turn: Option<&str>) -> Value {
        self.publish_to(&self.session, kind, data, turn)
    }

    pub fn events_of(&self, session: &str) -> Vec<Value> {
        self.store.db().events(session, 0, 10_000, None).unwrap()
    }

    pub fn events(&self) -> Vec<Value> {
        self.events_of(&self.session)
    }

    pub fn kinds(&self, session: &str) -> Vec<String> {
        self.events_of(session).iter().map(|e| e["type"].as_str().unwrap().to_owned()).collect()
    }

    pub fn start_turn(&self, session: &str, started: Option<f64>) -> String {
        let turn = self.store.db().start_turn(session, None, started, None, None, None).unwrap();
        turn["id"].as_str().unwrap().to_owned()
    }

    /// Run SQL directly against the database, to set up states time would otherwise have to produce.
    pub fn sql(&self, sql: &str) {
        rusqlite::Connection::open(self.dir.path().join("nexus.db")).unwrap().execute_batch(sql).unwrap();
    }

    pub fn count(&self, sql: &str) -> i64 {
        let db = rusqlite::Connection::open(self.dir.path().join("nexus.db")).unwrap();
        db.query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

pub fn wire_body(count: usize) -> Value {
    let items: Vec<Value> =
        (0..count).map(|n| json!({"role": "user", "content": format!("{n} é ") + &"x".repeat(2000)})).collect();
    json!({"headers": {"authorization": "Bearer secret-token-value"}, "body": {"messages": items}})
}
