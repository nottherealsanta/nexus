//! One SQLite connection with the store's methods (`store.py`): opening, migrations and row helpers.
//!
//! Every store method is a method of [`Db`]. The writer's `Db` sits behind a re-entrant lock in
//! [`crate::Store`]; reader threads each own a read-only one.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use nx_base::time::{local_strftime, now};
use rusqlite::{Connection, OpenFlags, Params, Row, TransactionBehavior};
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::list_snapshots::ListSnapshots;

pub const SCHEMA: &str = include_str!("schema.sql");
/// `SCHEMA` without the heavy partial indexes, which maintenance builds one per pass.
const SCHEMA_MIGRATION: &str = include_str!("schema_migration.sql");
const STORAGE_METRICS_DDL: &str = include_str!("storage_metrics.sql");

/// Fresh databases get this version; additive payload storage migrates in place.
pub const SCHEMA_VERSION: i64 = 1;

const EVENT_WIRE_WHERE: &str =
    " where payload_state = 'full' and payload_bytes >= 0 and type in ('wire_request', 'wire_response', 'wire_event')";

pub(crate) fn deferred_indexes() -> [(&'static str, String); 6] {
    [
        ("event_body_child_child", "create index if not exists event_body_child_child on event_body_child(child)".into()),
        // Only a hint for user-message lookups; no query names it, so reads stay correct (just unaided) until built.
        (
            "message_user_created",
            "create index if not exists message_user_created on message(session_id, created) where role = 'user' and notices is null"
                .into(),
        ),
        ("event_wire_expiry", format!("create index if not exists event_wire_expiry on event(expires, id){EVENT_WIRE_WHERE}")),
        ("event_turn", "create index if not exists event_turn on event(turn_id) where turn_id is not null".into()),
        ("event_wire_order", format!("create index if not exists event_wire_order on event(id){EVENT_WIRE_WHERE}")),
        (
            "event_lifecycle",
            "create index if not exists event_lifecycle on event(session_id, type, id) where type in ('bash.started', 'bash.finished', 'permission.asked', 'permission.replied', 'question.asked', 'question.replied')"
                .into(),
        ),
    ]
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// State every connection of one store sees.
#[derive(Default)]
pub(crate) struct Shared {
    /// Detached and btw sessions, kept in memory so streams can filter them without a query per event.
    pub hidden: Mutex<HashSet<String>>,
    /// Event ranges retention must keep: the next token and the pins.
    pub pins: Mutex<Pins>,
    /// Snapshots for list views, valid while the stored `version` is unchanged.
    pub snapshots: Mutex<ListSnapshots>,
    pub checkpoint: Mutex<CheckpointControl>,
}

#[derive(Default)]
pub(crate) struct Pins {
    pub next: u64,
    pub ranges: HashMap<u64, (i64, i64)>,
}

/// What maintenance tells the WAL checkpointer.
#[derive(Default)]
pub(crate) struct CheckpointControl {
    pub truncate_above: Option<u64>,
    pub quiet_until: Option<Instant>,
}

pub struct Db {
    pub(crate) conn: Connection,
    pub(crate) path: PathBuf,
    pub(crate) generation: String,
    pub(crate) shared: Arc<Shared>,
    pub(crate) delete_progress: RefCell<HashMap<Vec<String>, (usize, usize, u8)>>,
    pub(crate) pressure_bytes: Cell<Option<i64>>,
    pub(crate) on_pressure: RefCell<Option<Arc<dyn Fn() + Send + Sync>>>,
    pub(crate) pressure_notified: Cell<bool>,
}

/// A row as Python's `dict(row)`.
pub(crate) fn row_map(row: &Row<'_>) -> rusqlite::Result<Map<String, Value>> {
    use rusqlite::types::ValueRef;
    let mut out = Map::new();
    for (i, name) in row.as_ref().column_names().into_iter().enumerate() {
        let value = match row.get_ref(i)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(n) => n.into(),
            ValueRef::Real(f) => f.into(),
            ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned().into(),
            ValueRef::Blob(b) => String::from_utf8_lossy(b).into_owned().into(),
        };
        out.insert(name.to_owned(), value);
    }
    Ok(out)
}

/// Stored JSON text, tolerating what Python wrote.
pub(crate) fn parse(text: &str) -> Result<Value> {
    Ok(nx_base::json::loads(text)?)
}

/// `json.dumps(value)`.
pub(crate) fn text(value: &Value) -> String {
    nx_base::json::py_dumps(value, &Default::default())
}

/// `json.dumps(value, separators=(",", ":"))`.
pub(crate) fn compact(value: &Value) -> String {
    nx_base::json::py_dumps(value, &nx_base::json::PyOptions::compact())
}

pub(crate) fn marks(count: usize) -> String {
    vec!["?"; count].join(",")
}

impl Db {
    pub(crate) fn new(conn: Connection, path: PathBuf, generation: String, shared: Arc<Shared>) -> Self {
        conn.set_prepared_statement_cache_capacity(128);
        Self {
            conn,
            path,
            generation,
            shared,
            delete_progress: Default::default(),
            pressure_bytes: Cell::new(None),
            on_pressure: Default::default(),
            pressure_notified: Cell::new(false),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Run one statement, returning the number of rows changed.
    pub(crate) fn exec(&self, sql: &str, params: impl Params) -> Result<usize> {
        Ok(self.conn.prepare_cached(sql)?.execute(params)?)
    }

    /// Run a statement that may yield rows (a pragma), discarding them.
    pub(crate) fn drain(&self, sql: &str) -> Result<()> {
        drain(&self.conn, sql)
    }

    pub(crate) fn rows<T>(
        &self,
        sql: &str,
        params: impl Params,
        mut f: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>> {
        let mut statement = self.conn.prepare_cached(sql)?;
        let rows = statement.query_map(params, |r| f(r))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn decode_rows<T>(
        &self,
        sql: &str,
        params: impl Params,
        decode: impl FnMut(&Row<'_>) -> Result<T>,
    ) -> Result<Vec<T>> {
        let mut statement = self.conn.prepare_cached(sql)?;
        statement.query_and_then(params, decode)?.collect()
    }

    pub(crate) fn one<T>(
        &self,
        sql: &str,
        params: impl Params,
        f: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Option<T>> {
        let mut statement = self.conn.prepare_cached(sql)?;
        let mut rows = statement.query(params)?;
        match rows.next()? {
            Some(row) => Ok(Some(f(row)?)),
            None => Ok(None),
        }
    }

    /// The first column of the first row; an error when there is none.
    pub(crate) fn scalar<T: rusqlite::types::FromSql>(&self, sql: &str, params: impl Params) -> Result<T> {
        Ok(self.conn.prepare_cached(sql)?.query_row(params, |r| r.get(0))?)
    }

    pub(crate) fn exists(&self, sql: &str, params: impl Params) -> Result<bool> {
        Ok(self.one(sql, params, |_| Ok(()))?.is_some())
    }

    pub(crate) fn maps(&self, sql: &str, params: impl Params) -> Result<Vec<Map<String, Value>>> {
        self.rows(sql, params, row_map)
    }

    pub(crate) fn map(&self, sql: &str, params: impl Params) -> Result<Option<Map<String, Value>>> {
        self.one(sql, params, row_map)
    }

    /// Python's `with db:`. Nested inside another transaction it joins it.
    pub fn transaction<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if !self.conn.is_autocommit() {
            return f();
        }
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let out = f()?;
        tx.commit()?;
        Ok(out)
    }

    /// Hold one SQLite read snapshot across several selects.
    pub fn read_transaction<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if !self.conn.is_autocommit() {
            return f();
        }
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Deferred)?;
        let out = f()?;
        tx.commit()?;
        Ok(out)
    }

    pub(crate) fn columns(&self, table: &str) -> Result<HashSet<String>> {
        Ok(self.rows(&format!("pragma table_info({table})"), [], |r| r.get("name"))?.into_iter().collect())
    }

    /// The writer's pragmas and the additive migrations, as `Store.__init__`.
    pub(crate) fn initialize(&mut self) -> Result<()> {
        self.conn.busy_timeout(Duration::from_secs(5))?;
        for pragma in [
            "pragma journal_mode = wal",
            "pragma foreign_keys = on",
            "pragma recursive_triggers = on",
            "pragma synchronous = normal", // WAL + normal: safe across crashes, fast per-event commits
            "pragma wal_autocheckpoint = 0", // the checkpointer thread does it
            "pragma cache_size = -65536",  // 64 MB writer cache: small delete batches touch many cold pages
            "pragma temp_store = memory",  // a full temp volume must not read as "unable to open database file"
        ] {
            self.drain(pragma)?;
        }
        self.migrate_payload_storage()?;
        self.migrate_search_rows()?;
        self.migrate_search_index()?;
        self.generation = self.ensure_log()?;
        let hidden = self.rows("select id from session where kind not in ('user', 'manager')", [], |r| r.get(0))?;
        lock(&self.shared.hidden).extend(hidden);
        Ok(())
    }

    /// Add the payload lifecycle and search columns and tables to an existing database in place. The schema
    /// version deliberately does not change: an older 0.10 database keeps its rows and event ids.
    fn migrate_payload_storage(&self) -> Result<()> {
        let event_columns = self.columns("event")?;
        let added_payload = !event_columns.contains("payload_bytes");
        self.transaction(|| {
            for (name, definition) in [
                ("payload_bytes", "integer not null default -1"),
                ("stored_bytes", "integer not null default 0"),
                ("payload_state", "text not null default 'full'"),
                ("body_sha", "text"),
                ("turn_id", "text"),
                ("expires", "real"),
                ("turn_link_checked", "integer not null default 0"),
            ] {
                if !event_columns.contains(name) {
                    self.exec(&format!("alter table event add column {name} {definition}"), [])?;
                }
            }
            Ok(())
        })?;
        // Create the metric table with its current columns, then add any that an earlier payload-storage build
        // lacked. Triggers must not reference a missing column when the schema is applied below.
        self.conn.execute_batch(STORAGE_METRICS_DDL)?;
        let metric_columns = self.columns("storage_metrics")?;
        let intermediate_search = metric_columns.contains("search_legacy_cursor");
        self.transaction(|| {
            for name in [
                "event_stored_bytes",
                "pending_events",
                "payload_cursor",
                "turn_link_cursor",
                "indexes_ready",
                "search_cursor",
                "search_coverage_cursor",
                "search_dedupe_ready",
                "search_ready",
                "search_row_ready",
                "tool_output_cursor",
                "image_cursor",
            ] {
                if !metric_columns.contains(name) {
                    self.exec(
                        &format!("alter table storage_metrics add column {name} integer not null default 0"),
                        [],
                    )?;
                }
            }
            Ok(())
        })?;
        self.migrate_manager_columns()?;
        self.conn.execute_batch(
            "drop trigger if exists event_body_ref_link; drop trigger if exists event_body_ref_unlink;",
        )?;
        self.conn.execute_batch(SCHEMA_MIGRATION)?;
        let request_columns = self.columns("turn_request")?;
        for (name, definition) in [
            ("partial", "text"),
            ("http_status", "integer"),
            ("ttfb", "real"),
            ("wire_started", "real"),
            ("first_output_at", "real"),
            ("output_tps", "real"),
        ] {
            if !request_columns.contains(name) {
                self.exec(&format!("alter table turn_request add column {name} {definition}"), [])?;
            }
        }
        if !self.columns("session_snapshot")?.contains("version") {
            self.exec("alter table session_snapshot add column version integer not null default 0", [])?;
        }
        if !self.columns("turn")?.contains("final_answer_message_id") {
            self.exec("alter table turn add column final_answer_message_id text", [])?;
        }
        self.transaction(|| {
            if !self.exists("select 1 from storage_metrics where id = 1", [])? {
                // All pre-payload rows are unmeasured. Counting rows is a metadata scan, not a payload read; the
                // full reconciliation runs only if a partial payload build already left measured rows behind.
                let total: i64 = self.scalar("select count(*) from event", [])?;
                let measured =
                    !added_payload && self.exists("select 1 from event where payload_bytes >= 0 limit 1", [])?;
                self.exec(
                    "insert into storage_metrics (id, event_count, pending_events) values (1, ?, ?)",
                    [total, if measured { 0 } else { total }],
                )?;
                if measured {
                    self.recompute_storage_metrics()?;
                }
            }
            let ready = self.indexes_missing()?.is_empty();
            self.exec("update storage_metrics set indexes_ready = ? where id = 1", [i64::from(ready)])?;
            Ok(())
        })?;
        // A development build indexed final answers before the dedupe table existed: adopt those rows once,
        // then run the wider coverage pass. The marker and reset commit together, so a crash retries cleanly.
        if intermediate_search
            && self.scalar::<i64>("select search_dedupe_ready from storage_metrics where id = 1", [])? == 0
        {
            self.transaction(|| {
                self.exec(
                    "insert or ignore into search_final_answer (message_id, session_id) select message_id, session_id from search_index where kind = 'final_answer' and message_id is not null and session_id in (select id from session)",
                    [],
                )?;
                self.exec(
                    "update storage_metrics set search_cursor = 0, search_coverage_cursor = 0, search_dedupe_ready = 1, search_ready = 0 where id = 1",
                    [],
                )?;
                Ok(())
            })?;
        }
        Ok(())
    }

    /// The deferred indexes not built yet, with their DDL.
    pub(crate) fn indexes_missing(&self) -> Result<Vec<(&'static str, String)>> {
        let existing: HashSet<String> =
            self.rows("select name from sqlite_master where type = 'index'", [], |r| r.get(0))?.into_iter().collect();
        Ok(deferred_indexes().into_iter().filter(|(name, _)| !existing.contains(*name)).collect())
    }

    fn migrate_manager_columns(&self) -> Result<()> {
        let wanted: [(&str, &[(&str, &str)]); 5] = [
            ("project", &[("hidden", "integer not null default 0")]),
            (
                "session",
                &[
                    ("kind", "text not null default 'user'"),
                    ("topic", "text"),
                    ("topic_seq", "integer not null default 0"),
                    ("fork", "text"),
                    ("report_to", "text"),
                    ("report_pending", "integer not null default 0"),
                    ("carried_to", "text"),
                    ("resume_marker", "text"),
                ],
            ),
            ("message", &[("origin", "text"), ("notices", "text")]),
            ("turn_tool", &[("diff", "text"), ("shell", "text")]),
            ("manager_audit", &[("agent", "text"), ("chain", "text")]),
        ];
        let added_order = !self.columns("project")?.contains("position");
        self.transaction(|| {
            for (table, columns) in wanted {
                let present = self.columns(table)?;
                for (name, definition) in columns {
                    if !present.contains(*name) {
                        self.exec(&format!("alter table {table} add column {name} {definition}"), [])?;
                    }
                }
            }
            let present = self.columns("project")?;
            for (name, definition) in
                [("position", "integer not null default 0"), ("status", "text not null default 'current'")]
            {
                if !present.contains(name) {
                    self.exec(&format!("alter table project add column {name} {definition}"), [])?;
                }
            }
            if added_order {
                // Existing projects keep their creation order as the initial order.
                let ids: Vec<String> =
                    self.rows("select id from project where hidden = 0 order by created, id", [], |r| r.get(0))?;
                for (index, id) in ids.iter().enumerate() {
                    self.exec("update project set position = ? where id = ?", (index as i64, id))?;
                }
            }
            Ok(())
        })
    }

    /// This database's log generation; created once and kept across restarts.
    fn ensure_log(&self) -> Result<String> {
        self.exec(
            "update log set head_high = max(head_high, (select coalesce(max(id), 0) from event)) where id = 1",
            [],
        )?;
        let read = || self.one("select generation from log where id = 1", [], |r| r.get::<_, String>(0));
        if let Some(generation) = read()? {
            return Ok(generation);
        }
        let highest: i64 = self.scalar("select coalesce(max(id), 0) from event", [])?;
        let generation = new_generation();
        self.exec(
            "insert into log (id, generation, created, floor, head_high) values (1, ?, ?, 0, ?)",
            (&generation, now(), highest),
        )?;
        Ok(generation)
    }
}

/// A fresh identifier for one database's event log.
pub fn new_generation() -> String {
    format!("log_{}", nx_base::ids::token_hex(8))
}

pub(crate) fn drain(conn: &Connection, sql: &str) -> Result<()> {
    let mut statement = conn.prepare(sql)?;
    let mut rows = statement.query([])?;
    while rows.next()?.is_some() {}
    Ok(())
}

pub(crate) fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

fn sidecars(path: &Path) -> [PathBuf; 2] {
    [sibling(path, "-wal"), sibling(path, "-shm")]
}

fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// `user_version` of a database that holds tables; `None` when it is empty.
fn stored_version(path: &Path) -> rusqlite::Result<Option<i64>> {
    let probe = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tables: i64 = probe.query_row("select count(*) from sqlite_master", [], |r| r.get(0))?;
    if tables == 0 {
        return Ok(None);
    }
    probe.query_row("pragma user_version", [], |r| r.get(0)).map(Some)
}

fn backup_path(path: &Path, version: &str) -> PathBuf {
    let stamp = local_strftime("%Y%m%d-%H%M%S", now());
    let mut candidate = sibling(path, &format!(".v{version}-{stamp}.bak"));
    let mut n = 1;
    while candidate.exists() {
        n += 1;
        candidate = sibling(path, &format!(".v{version}-{stamp}-{n}.bak"));
    }
    candidate
}

/// Create a complete, versioned database at `path` and close it (no WAL files are left).
fn build_fresh(path: &Path) -> Result<()> {
    for leftover in [path.to_path_buf()].into_iter().chain(sidecars(path)) {
        remove_if_present(&leftover)?;
    }
    let db = Connection::open(path)?;
    drain(&db, "pragma auto_vacuum = incremental")?;
    drain(&db, "pragma journal_mode = wal")?;
    db.execute_batch(SCHEMA)?;
    drain(&db, &format!("pragma user_version = {SCHEMA_VERSION}"))?;
    let check: String = db.query_row("pragma quick_check", [], |r| r.get(0))?;
    if check != "ok" {
        return Err(Error::Store(format!("new database failed its integrity check: {}", path.display())));
    }
    db.close().map_err(|(_, e)| e.into())
}

/// Make `path` a database of the current schema; return where the old one was kept, if any.
///
/// A database from another schema version is never migrated or read. It is moved, with its WAL files, to
/// `<name>.v<version>-<timestamp>.bak`, and a new database starts in its place. The new database is built and
/// checked beside the old one first. A database from a newer Nexus is left alone and refused.
pub fn prepare_database(path: &Path) -> Result<Option<PathBuf>> {
    let exists = std::fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false);
    let (version, label) = match if exists { stored_version(path) } else { Ok(None) } {
        Ok(version) => (version, version.unwrap_or(0).to_string()),
        Err(e) if is_damage(&e) => (Some(-1), "unreadable".to_owned()),
        Err(e) => return Err(e.into()),
    };
    if version == Some(SCHEMA_VERSION) {
        return Ok(None);
    }
    if let Some(v) = version.filter(|v| *v > SCHEMA_VERSION) {
        return Err(Error::Store(format!(
            "{} has schema version {v}; this Nexus reads version {SCHEMA_VERSION}",
            path.display()
        )));
    }
    let building = sibling(path, ".new");
    let result = replace_database(path, &building, version.is_some(), &label);
    for leftover in [building.clone()].into_iter().chain(sidecars(&building)) {
        remove_if_present(&leftover)?;
    }
    let backup = result?;
    if let Some(backup) = &backup {
        tracing::warn!(
            "database schema {label} is not version {SCHEMA_VERSION}: kept it as {} and started a new database",
            backup.display()
        );
    }
    Ok(backup)
}

/// The failures Python reports as `DatabaseError` for a file that is not a readable database.
fn is_damage(error: &rusqlite::Error) -> bool {
    use rusqlite::ErrorCode;
    matches!(error.sqlite_error_code(), Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt | ErrorCode::Unknown))
}

fn replace_database(path: &Path, building: &Path, keep: bool, label: &str) -> Result<Option<PathBuf>> {
    build_fresh(building)?;
    if !keep {
        // missing, or empty with no tables: nothing to keep
        for leftover in sidecars(path) {
            remove_if_present(&leftover)?;
        }
        std::fs::rename(building, path)?;
        return Ok(None);
    }
    let backup = backup_path(path, label);
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut swap = || -> std::io::Result<()> {
        for suffix in ["", "-wal", "-shm"] {
            let source = sibling(path, suffix);
            if source.exists() {
                let target = sibling(&backup, suffix);
                std::fs::rename(&source, &target)?;
                moved.push((source, target));
            }
        }
        std::fs::rename(building, path)
    };
    if let Err(error) = swap() {
        for (source, target) in moved.iter().rev() {
            std::fs::rename(target, source)?; // put the old database back
        }
        return Err(error.into());
    }
    Ok(Some(backup))
}

/// Cooperate with offline maintenance; held for the entire store lifetime.
pub fn database_lock(path: &Path, exclusive: bool) -> Result<File> {
    let file = std::fs::OpenOptions::new().read(true).append(true).create(true).open(sibling(path, ".lock"))?;
    let locked = if exclusive { file.try_lock() } else { file.try_lock_shared() };
    match locked {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(Error::Store("database is in use; stop the daemon and other database users before compacting".into()))
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}
