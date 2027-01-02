//! Automation state in its own SQLite file, `<home>/automations.db`: schedule state, firings, seen keys and run
//! sessions.
//!
//! A firing is claimed once per `(automation, scheduled time, trigger)`, so the same schedule point cannot run twice,
//! even across a restart. `seen` holds the match keys an automation has acted on, per condition fingerprint: editing
//! the condition starts a fresh set.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use nx_base::ids::new_id;
use nx_base::json::{loads, py_dumps};
use nx_base::time::now;
use nx_types::CoreError;
use rusqlite::{OptionalExtension, params};
use serde_json::{Map, Value, json};

use crate::db::{Sqlite, rows};

const SCHEMA: &str = "
create table if not exists automation_state (
  id text primary key,
  paused integer not null default 0,
  next_due real,
  anchor real,
  last_started real,
  updated real not null
);
create table if not exists firing (
  id text primary key,
  automation_id text not null,
  scheduled real not null,
  trigger text not null,
  started real not null,
  finished real,
  status text not null,
  reason text,
  data text not null default '{}',
  sessions text not null default '[]',
  unique (automation_id, scheduled, trigger)
);
create index if not exists firing_automation on firing(automation_id, started);
create table if not exists seen (
  automation_id text not null,
  fingerprint text not null,
  key text not null,
  first_seen real not null,
  primary key (automation_id, fingerprint, key)
);
create table if not exists run_session (
  session_id text primary key,
  automation_id text not null,
  firing_id text not null,
  name text not null,
  started real not null,
  stopped text
);
create index if not exists run_session_automation on run_session(automation_id, started);
";
/// Per automation.
pub const MAX_FIRINGS_KEPT: usize = 500;
/// Per automation and fingerprint.
pub const MAX_SEEN_KEPT: usize = 5000;

type Result<T> = std::result::Result<T, CoreError>;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    pub paused: bool,
    pub next_due: Option<f64>,
    pub anchor: Option<f64>,
    pub last_started: Option<f64>,
}

/// One field to change.
#[derive(Clone, Copy, Debug)]
pub enum Set {
    Paused(bool),
    NextDue(Option<f64>),
    Anchor(Option<f64>),
    LastStarted(Option<f64>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub session_id: String,
    pub automation_id: String,
    pub firing_id: String,
    pub name: String,
    pub started: f64,
    pub stopped: Option<String>,
}

fn run_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Run> {
    Ok(Run {
        session_id: row.get(0)?,
        automation_id: row.get(1)?,
        firing_id: row.get(2)?,
        name: row.get(3)?,
        started: row.get(4)?,
        stopped: row.get(5)?,
    })
}

/// The stored JSON columns decoded; unreadable text reads as empty.
fn firing_json(mut row: Map<String, Value>) -> Value {
    for (key, empty) in [("data", json!({})), ("sessions", json!([]))] {
        let decoded = row.get(key).and_then(Value::as_str).and_then(|t| loads(t).ok()).unwrap_or(empty);
        row.insert(key.into(), decoded);
    }
    Value::Object(row)
}

#[derive(Clone)]
pub struct AutomationStore {
    db: Sqlite,
    pub path: PathBuf,
}

impl AutomationStore {
    pub fn default_path() -> Result<PathBuf> {
        let home = nx_base::paths::home().map_err(|e| CoreError::Internal(e.to_string()))?;
        Ok(home.join("automations.db"))
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        Ok(Self { db: Sqlite::open(&path, SCHEMA)?, path })
    }

    pub fn state(&self, automation_id: &str) -> Result<State> {
        self.db.with(|db| {
            db.query_row(
                "select paused, next_due, anchor, last_started from automation_state where id = ?",
                [automation_id],
                |r| {
                    Ok(State {
                        paused: r.get::<_, i64>(0)? != 0,
                        next_due: r.get(1)?,
                        anchor: r.get(2)?,
                        last_started: r.get(3)?,
                    })
                },
            )
            .optional()
            .map(Option::unwrap_or_default)
        })
    }

    pub fn set_state(&self, automation_id: &str, fields: &[Set]) -> Result<()> {
        self.db.transaction(|db| {
            db.execute(
                "insert or ignore into automation_state (id, updated) values (?, ?)",
                params![automation_id, now()],
            )?;
            for field in fields {
                let (column, value) = match *field {
                    Set::Paused(v) => ("paused", Some(f64::from(u8::from(v)))),
                    Set::NextDue(v) => ("next_due", v),
                    Set::Anchor(v) => ("anchor", v),
                    Set::LastStarted(v) => ("last_started", v),
                };
                let sql = format!("update automation_state set {column} = ?, updated = ? where id = ?");
                db.execute(&sql, params![value, now(), automation_id])?;
            }
            Ok(())
        })
    }

    /// Drop the state, firings and seen keys of a deleted automation (run sessions stay as sessions).
    pub fn forget(&self, automation_id: &str) -> Result<()> {
        self.db.transaction(|db| {
            db.execute("delete from automation_state where id = ?", [automation_id])?;
            db.execute("delete from firing where automation_id = ?", [automation_id])?;
            db.execute("delete from seen where automation_id = ?", [automation_id])?;
            Ok(())
        })
    }

    /// Drop the schedule state and seen keys but keep the firing history.
    pub fn forget_state(&self, automation_id: &str) -> Result<()> {
        self.db.transaction(|db| {
            db.execute("delete from automation_state where id = ?", [automation_id])?;
            db.execute("delete from seen where automation_id = ?", [automation_id])?;
            Ok(())
        })
    }

    /// A new firing id, or None when this schedule point was already claimed.
    pub fn claim(&self, automation_id: &str, scheduled: f64, trigger: &str) -> Result<Option<String>> {
        let firing_id = new_id("fir");
        self.db.transaction(|db| {
            let added = db.execute(
                "insert or ignore into firing (id, automation_id, scheduled, trigger, started, status) \
                 values (?, ?, ?, ?, ?, 'checking')",
                params![firing_id, automation_id, scheduled, trigger, now()],
            )?;
            if added == 0 {
                return Ok(None);
            }
            db.execute(
                "delete from firing where automation_id = ? and id not in (select id from firing where \
                 automation_id = ? order by started desc limit ?)",
                params![automation_id, automation_id, MAX_FIRINGS_KEPT],
            )?;
            Ok(Some(firing_id.clone()))
        })
    }

    pub fn finish(
        &self,
        firing_id: &str,
        status: &str,
        reason: Option<&str>,
        data: &Map<String, Value>,
        sessions: &[String],
    ) -> Result<()> {
        self.db.transaction(|db| {
            let stored: Option<String> =
                db.query_row("select data from firing where id = ?", [firing_id], |r| r.get(0)).optional()?;
            let mut data = data.clone();
            // A run may notify before this.
            if let Some(sent) = stored.and_then(|t| loads(&t).ok()).and_then(|v| v.get("notifications").cloned()) {
                data.insert("notifications".into(), sent);
            }
            db.execute(
                "update firing set status = ?, reason = ?, finished = ?, data = ?, sessions = ? where id = ?",
                params![
                    status,
                    reason,
                    now(),
                    py_dumps(&Value::Object(data), &Default::default()),
                    py_dumps(&json!(sessions), &Default::default()),
                    firing_id
                ],
            )?;
            Ok(())
        })
    }

    /// Keep a notification on its firing's record (`data.notifications`), so the history shows it.
    pub fn add_notification(&self, firing_id: &str, record: &Value) -> Result<()> {
        self.db.transaction(|db| {
            let stored: Option<String> =
                db.query_row("select data from firing where id = ?", [firing_id], |r| r.get(0)).optional()?;
            let Some(stored) = stored else { return Ok(()) };
            let mut data = loads(&stored).unwrap_or_else(|_| json!({}));
            if let Some(map) = data.as_object_mut()
                && let Some(list) = map.entry("notifications").or_insert_with(|| json!([])).as_array_mut()
            {
                list.push(record.clone());
            }
            db.execute(
                "update firing set data = ? where id = ?",
                params![py_dumps(&data, &Default::default()), firing_id],
            )?;
            Ok(())
        })
    }

    /// The outcome a routine run recorded on its firing, if any.
    pub fn routine_outcome(&self, firing_id: &str) -> Result<Option<Value>> {
        let stored: Option<String> =
            self.db.with(|db| db.query_row("select data from firing where id = ?", [firing_id], |r| r.get(0)).optional())?;
        Ok(stored
            .and_then(|text| loads(&text).ok())
            .and_then(|value| value.get("routine").cloned())
            .filter(|value| !value.is_null()))
    }

    /// Claim the one report a routine run may give: `told`, `nothing_to_tell` or `could_not_check`.
    /// False when the run already gave one.
    pub fn claim_routine_outcome(&self, firing_id: &str, outcome: &str, text: Option<&str>) -> Result<bool> {
        self.db.transaction(|db| {
            let stored: Option<String> =
                db.query_row("select data from firing where id = ?", [firing_id], |r| r.get(0)).optional()?;
            let Some(stored) = stored else { return Ok(false) };
            let mut data = loads(&stored).unwrap_or_else(|_| json!({}));
            let Some(map) = data.as_object_mut() else { return Ok(false) };
            if map.get("routine").is_some_and(|r| r.get("outcome").is_some_and(|o| !o.is_null())) {
                return Ok(false);
            }
            map.insert("routine".into(), json!({"outcome": outcome, "text": text}));
            db.execute(
                "update firing set data = ? where id = ?",
                params![py_dumps(&data, &Default::default()), firing_id],
            )?;
            Ok(true)
        })
    }

    /// Firings left `checking` by a crash become errors; nothing is retried blindly.
    pub fn recover(&self) -> Result<usize> {
        self.db.transaction(|db| {
            db.execute(
                "update firing set status = 'error', reason = 'Nexus stopped while this check ran', finished = ? \
                 where status = 'checking'",
                [now()],
            )
        })
    }

    fn select_firings(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<Value>> {
        let found = self.db.with(|db| rows(db, sql, params))?;
        Ok(found.into_iter().map(firing_json).collect())
    }

    pub fn firing(&self, firing_id: &str) -> Result<Option<Value>> {
        Ok(self.select_firings("select * from firing where id = ?", [firing_id])?.pop())
    }

    pub fn firings(&self, automation_id: &str, limit: usize) -> Result<Vec<Value>> {
        self.select_firings(
            "select * from firing where automation_id = ? order by started desc, rowid desc limit ?",
            params![automation_id, limit],
        )
    }

    pub fn last_firing(&self, automation_id: &str) -> Result<Option<Value>> {
        Ok(self.firings(automation_id, 1)?.pop())
    }

    pub fn unseen(&self, automation_id: &str, fingerprint: &str, keys: &[String]) -> Result<HashSet<String>> {
        self.db.with(|db| {
            let mut unseen: HashSet<String> = keys.iter().cloned().collect();
            for chunk in keys.chunks(500) {
                let sql = format!(
                    "select key from seen where automation_id = ? and fingerprint = ? and key in ({})",
                    vec!["?"; chunk.len()].join(",")
                );
                let mut statement = db.prepare(&sql)?;
                let values = [automation_id, fingerprint].into_iter().chain(chunk.iter().map(String::as_str));
                let known = statement.query_map(rusqlite::params_from_iter(values), |r| r.get::<_, String>(0))?;
                for key in known {
                    unseen.remove(&key?);
                }
            }
            Ok(unseen)
        })
    }

    pub fn mark_seen(&self, automation_id: &str, fingerprint: &str, keys: &[String]) -> Result<()> {
        let at = now();
        self.db.transaction(|db| {
            for key in keys {
                db.execute(
                    "insert or ignore into seen values (?, ?, ?, ?)",
                    params![automation_id, fingerprint, key, at],
                )?;
            }
            db.execute(
                "delete from seen where automation_id = ? and fingerprint = ? and key not in (select key from seen \
                 where automation_id = ? and fingerprint = ? order by first_seen desc limit ?)",
                params![automation_id, fingerprint, automation_id, fingerprint, MAX_SEEN_KEPT],
            )?;
            Ok(())
        })
    }

    pub fn add_run(
        &self,
        session_id: &str,
        automation_id: &str,
        firing_id: &str,
        name: &str,
        started: f64,
    ) -> Result<()> {
        self.db.transaction(|db| {
            db.execute(
                "insert or replace into run_session values (?, ?, ?, ?, ?, null)",
                params![session_id, automation_id, firing_id, name, started],
            )?;
            Ok(())
        })
    }

    pub fn run(&self, session_id: &str) -> Result<Option<Run>> {
        self.db
            .with(|db| db.query_row("select * from run_session where session_id = ?", [session_id], run_row).optional())
    }

    pub fn runs(&self, automation_id: Option<&str>, active_since: Option<f64>) -> Result<Vec<Run>> {
        let sql = "select * from run_session where (?1 is null or automation_id = ?1) \
                   and (?2 is null or (stopped is null and started >= ?2)) order by started";
        self.db.with(|db| db.prepare(sql)?.query_map(params![automation_id, active_since], run_row)?.collect())
    }

    pub fn stop_run(&self, session_id: &str, why: &str) -> Result<()> {
        self.db.transaction(|db| {
            db.execute(
                "update run_session set stopped = ? where session_id = ? and stopped is null",
                params![why, session_id],
            )?;
            Ok(())
        })
    }
}
