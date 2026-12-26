//! Scheduled-send state in its own SQLite file, `<home>/scheduled_sends.db`.
//!
//! A record is claimed by moving it from `pending` to `firing` in one transaction, so a due send fires once even across
//! a restart or a concurrent send-now. `firing` is internal: it is never returned with that state because the claim
//! either finishes as `sent`/`failed` or is left for the startup sweep to fail as `interrupted`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use nx_base::ids::new_id;
use nx_base::time::utc_z;
use nx_types::CoreError;
use rusqlite::{OptionalExtension, Row, params};
use serde_json::{Value, json};

use crate::db::Sqlite;

const SCHEMA: &str = "
create table if not exists scheduled_send (
  id text primary key,
  project text not null,
  directory text,
  agent text,
  model text,
  effort text,
  worktree integer not null default 0,
  text text not null,
  deliver_at real not null,
  created_at real not null,
  state text not null,
  firing_at real,
  session_id text,
  sent_at real,
  late integer not null default 0,
  error text,
  dismissed integer not null default 0,
  project_name text
);
create index if not exists scheduled_send_due on scheduled_send(state, deliver_at);
";

pub const RETENTION_SECONDS: f64 = 7.0 * 24.0 * 60.0 * 60.0;

type Result<T> = std::result::Result<T, CoreError>;

fn row_json(row: &Row<'_>) -> rusqlite::Result<Value> {
    let text = |name: &str| row.get::<_, Option<String>>(name);
    let flag = |name: &str| row.get::<_, i64>(name).map(|n| n != 0);
    Ok(json!({
        "id": text("id")?,
        "project": text("project")?,
        "project_name": text("project_name")?,
        "directory": text("directory")?,
        "agent": text("agent")?,
        "model": text("model")?,
        "effort": text("effort")?,
        "worktree": flag("worktree")?,
        "text": text("text")?,
        "deliver_at": utc_z(row.get("deliver_at")?),
        "created_at": utc_z(row.get("created_at")?),
        "state": text("state")?,
        "session_id": text("session_id")?,
        "sent_at": row.get::<_, Option<f64>>("sent_at")?.map(utc_z),
        "late": flag("late")?,
        "error": text("error")?,
        "dismissed": flag("dismissed")?,
    }))
}

/// The fields of a new record.
#[derive(Clone, Debug, Default)]
pub struct NewSend {
    pub project: String,
    pub project_name: Option<String>,
    pub directory: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub worktree: bool,
    pub text: String,
    pub deliver_at: f64,
    pub created_at: f64,
}

#[derive(Clone)]
pub struct ScheduledSendStore {
    db: Sqlite,
    pub path: PathBuf,
}

impl ScheduledSendStore {
    pub fn default_path() -> Result<PathBuf> {
        let home = nx_base::paths::home().map_err(|e| CoreError::Internal(e.to_string()))?;
        Ok(home.join("scheduled_sends.db"))
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let db = Sqlite::open(&path, SCHEMA)?;
        db.transaction(|db| {
            let columns: HashSet<String> = db
                .prepare("pragma table_info(scheduled_send)")?
                .query_map([], |r| r.get(1))?
                .collect::<rusqlite::Result<_>>()?;
            if !columns.contains("project_name") {
                db.execute("alter table scheduled_send add column project_name text", [])?;
            }
            if !columns.contains("dismissed") {
                db.execute("alter table scheduled_send add column dismissed integer not null default 0", [])?;
            }
            Ok(())
        })?;
        Ok(Self { db, path })
    }

    pub fn get(&self, id: &str) -> Result<Option<Value>> {
        self.db.with(|db| db.query_row("select * from scheduled_send where id = ?", [id], row_json).optional())
    }

    fn select(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<Value>> {
        self.db.with(|db| db.prepare(sql)?.query_map(params, row_json)?.collect())
    }

    pub fn create(&self, new: &NewSend) -> Result<Value> {
        let id = new_id("ss");
        self.db.transaction(|db| {
            db.execute(
                "insert into scheduled_send (id, project, project_name, directory, agent, model, effort, worktree, \
                 text, deliver_at, created_at, state) values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending')",
                params![
                    id,
                    new.project,
                    new.project_name,
                    new.directory,
                    new.agent,
                    new.model,
                    new.effort,
                    i64::from(new.worktree),
                    new.text,
                    new.deliver_at,
                    new.created_at
                ],
            )?;
            Ok(())
        })?;
        self.get(&id)?.ok_or_else(|| CoreError::Internal("the scheduled send was not stored".into()))
    }

    pub fn listing(&self, include_finished: bool, now: f64) -> Result<Vec<Value>> {
        if include_finished {
            return self.select(
                "select * from scheduled_send where state = 'pending' or (state in ('sent', 'cancelled', 'failed') \
                 and coalesce(sent_at, firing_at, created_at) >= ?) order by deliver_at, id",
                [now - RETENTION_SECONDS],
            );
        }
        self.select(
            "select * from scheduled_send where state = 'pending' or (state = 'failed' and dismissed = 0) \
             order by deliver_at, id",
            [],
        )
    }

    pub fn due(&self, now: f64) -> Result<Vec<Value>> {
        self.select(
            "select * from scheduled_send where state = 'pending' and deliver_at <= ? order by deliver_at, id",
            [now],
        )
    }

    fn change(&self, id: &str, sql: &str, params: impl rusqlite::Params) -> Result<Option<Value>> {
        let changed = self.db.transaction(|db| db.execute(sql, params))?;
        if changed == 0 { Ok(None) } else { self.get(id) }
    }

    /// Move a pending record to `firing`; None when another caller won or it is no longer pending.
    pub fn claim(&self, id: &str, now: f64) -> Result<Option<Value>> {
        self.change(
            id,
            "update scheduled_send set state = 'firing', firing_at = ? where id = ? and state = 'pending'",
            params![now, id],
        )
    }

    pub fn mark_sent(&self, id: &str, session_id: &str, sent_at: f64, late: bool) -> Result<Option<Value>> {
        self.db.transaction(|db| {
            db.execute(
                "update scheduled_send set state = 'sent', session_id = ?, sent_at = ?, late = ?, error = null \
                 where id = ? and state = 'firing'",
                params![session_id, sent_at, i64::from(late), id],
            )
        })?;
        self.get(id)
    }

    pub fn mark_failed(&self, id: &str, error: &str) -> Result<Option<Value>> {
        self.db.transaction(|db| {
            db.execute(
                "update scheduled_send set state = 'failed', error = ? where id = ? and state = 'firing'",
                params![error, id],
            )
        })?;
        self.get(id)
    }

    /// Cancel a pending record; None when it is no longer pending.
    pub fn cancel(&self, id: &str) -> Result<Option<Value>> {
        self.change(id, "update scheduled_send set state = 'cancelled' where id = ? and state = 'pending'", [id])
    }

    /// Dismiss a failed, not yet dismissed record; None when it is not one.
    pub fn dismiss(&self, id: &str) -> Result<Option<Value>> {
        self.change(
            id,
            "update scheduled_send set dismissed = 1 where id = ? and state = 'failed' and dismissed = 0",
            [id],
        )
    }

    /// Fail records a crash left in `firing`; never re-fire them (a session may already exist).
    pub fn fail_interrupted(&self, now: f64, older_than: f64, skip: &HashSet<String>) -> Result<Vec<Value>> {
        let failed = self.db.transaction(|db| {
            let ids: Vec<String> = db
                .prepare(
                    "select id from scheduled_send where state = 'firing' and coalesce(firing_at, created_at) < ?",
                )?
                .query_map([now - older_than], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let ids: Vec<String> = ids.into_iter().filter(|id| !skip.contains(id)).collect();
            for id in &ids {
                db.execute(
                    "update scheduled_send set state = 'failed', error = 'interrupted' \
                     where id = ? and state = 'firing'",
                    [id],
                )?;
            }
            Ok(ids)
        })?;
        let mut out = Vec::new();
        for id in failed {
            out.extend(self.get(&id)?);
        }
        Ok(out)
    }
}
