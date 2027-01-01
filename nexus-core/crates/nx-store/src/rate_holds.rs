//! Durable provider rate-limit holds. A held root session keeps its sub agents' finished reports and resumes once
//! when the limit resets; releasing the hold appends those reports and clears their routes in one transaction.

use nx_types::{Message, StoredMessage};
use serde_json::{Value, json};

use crate::db::Db;
use crate::error::Result;
use crate::threads::Store;
use crate::turns::{Columns, field, str_of};

const SCHEMA: &str = include_str!("rate_holds.sql");

#[derive(Clone, Debug, PartialEq)]
pub struct Hold {
    pub session_id: String,
    pub due: Option<f64>,
    pub reason: String,
    pub model: String,
    pub attempts: i64,
    pub created: f64,
}

impl Hold {
    pub fn json(&self) -> Value {
        json!({
            "session_id": self.session_id,
            "due": self.due,
            "reason": self.reason,
            "model": self.model,
            "attempts": self.attempts,
            "created": self.created,
        })
    }
}

/// A finished child's report to append when the hold is released.
pub struct Report {
    pub child_id: String,
    pub message: Message,
    pub notices: Vec<Value>,
}

pub struct Claimed {
    pub hold: Hold,
    pub stored: Vec<StoredMessage>,
}

pub enum Claim {
    /// No hold row exists (already released, or never taken).
    Missing,
    /// The row exists but its due time is later than requested.
    NotDue,
    Done(Claimed),
}

pub struct RateHolds {
    store: Store,
}

fn hold_of(row: &Columns) -> Hold {
    Hold {
        session_id: str_of(row, "session_id").to_owned(),
        due: field(row, "due").as_f64(),
        reason: str_of(row, "reason").to_owned(),
        model: str_of(row, "model").to_owned(),
        attempts: field(row, "attempts").as_i64().unwrap_or(0),
        created: field(row, "created").as_f64().unwrap_or(0.0),
    }
}

fn exists(db: &Db) -> Result<bool> {
    let count: i64 = db.scalar("select count(*) from sqlite_master where type = 'table' and name = 'rate_hold'", [])?;
    Ok(count > 0)
}

fn get(db: &Db, session_id: &str) -> Result<Option<Hold>> {
    if !exists(db)? {
        return Ok(None);
    }
    Ok(db.map("select * from rate_hold where session_id = ?", [session_id])?.as_ref().map(hold_of))
}

fn list(db: &Db) -> Result<Vec<Hold>> {
    if !exists(db)? {
        return Ok(Vec::new());
    }
    Ok(db.maps("select * from rate_hold order by created, rowid", [])?.iter().map(hold_of).collect())
}

impl RateHolds {
    /// Open the store. The table is created only when a hold is first written, so a database with no holds keeps
    /// the same schema inventory as before.
    pub fn new(store: Store) -> Result<Self> {
        Ok(Self { store })
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn get(&self, session_id: &str) -> Result<Option<Hold>> {
        get(&self.store.db(), session_id)
    }

    pub fn list(&self) -> Result<Vec<Hold>> {
        list(&self.store.db())
    }

    pub fn set(&self, hold: &Hold) -> Result<()> {
        self.store.db().conn.execute_batch(SCHEMA)?;
        self.store.db().exec(
            "insert into rate_hold (session_id, due, reason, model, attempts, created) values (?, ?, ?, ?, ?, ?) \
             on conflict(session_id) do update set due = excluded.due, reason = excluded.reason, \
             model = excluded.model, attempts = excluded.attempts",
            (&hold.session_id, hold.due, &hold.reason, &hold.model, hold.attempts, hold.created),
        )?;
        Ok(())
    }

    /// Remove a hold without appending reports (a session being deleted still publishes the change first).
    pub fn delete(&self, session_id: &str) -> Result<Option<Hold>> {
        let db = self.store.db();
        if !exists(&db)? {
            return Ok(None);
        }
        db.transaction(|| {
            let found = get(&db, session_id)?;
            if found.is_some() {
                db.exec("delete from rate_hold where session_id = ?", [session_id])?;
            }
            Ok(found)
        })
    }

    /// Claim the hold and release it: delete its row, append each report message and clear that child's durable
    /// report route, all in one transaction. `due_by` limits a timer claim to holds already due; `None` is an
    /// explicit user action. A crash leaves either all of it or none of it.
    pub fn claim(&self, session_id: &str, reports: &[Report], at: f64, due_by: Option<f64>) -> Result<Claim> {
        let db = self.store.db();
        if !exists(&db)? {
            return Ok(Claim::Missing);
        }
        db.transaction(|| {
            let Some(hold) = get(&db, session_id)? else { return Ok(Claim::Missing) };
            if let Some(limit) = due_by {
                let Some(due) = hold.due else { return Ok(Claim::NotDue) };
                if due > limit {
                    return Ok(Claim::NotDue);
                }
            }
            let mut stored = Vec::with_capacity(reports.len());
            for report in reports {
                stored.push(db.insert_message(session_id, &report.message, at, None, &report.notices)?);
                db.exec("update session set report_to = null, report_pending = 0 where id = ?", [&report.child_id])?;
            }
            db.exec("delete from rate_hold where session_id = ?", [session_id])?;
            Ok(Claim::Done(Claimed { hold, stored }))
        })
    }
}

#[cfg(test)]
mod tests {
    use nx_types::{Message, Part, Role, Text};
    use serde_json::json;
    use tempfile::tempdir;

    use super::{Claim, Hold, RateHolds, Report};
    use crate::Store;
    use crate::prepare_database;

    fn open() -> (tempfile::TempDir, Store, RateHolds) {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nexus.db");
        prepare_database(&path).unwrap();
        let store = Store::open(&path).unwrap();
        let holds = RateHolds::new(store.clone()).unwrap();
        (dir, store, holds)
    }

    fn session(store: &Store, dir: &tempfile::TempDir) -> String {
        let db = store.db();
        let project = db.project_for_path(dir.path().to_str().unwrap(), None, false).unwrap().0;
        db.create_session(&project, crate::NewSession::new("root", "build")).unwrap().id
    }

    fn message(body: &str) -> Message {
        Message { role: Role::User, parts: vec![Part::Text(Text { text: body.into(), ..Text::default() })] }
    }

    #[test]
    fn holds_round_trip_and_replace_attempts_without_losing_created() {
        let (dir, store, holds) = open();
        let sid = session(&store, &dir);
        assert!(holds.get(&sid).unwrap().is_none());
        let before: i64 = store
            .db()
            .scalar("select count(*) from sqlite_master where type = 'table' and name = 'rate_hold'", [])
            .unwrap();
        assert_eq!(before, 0, "the table exists only once a hold is written");
        let first = Hold {
            session_id: sid.clone(),
            due: Some(1000.0),
            reason: "rate_limit".into(),
            model: "codex/scripted".into(),
            attempts: 0,
            created: 900.0,
        };
        holds.set(&first).unwrap();
        assert_eq!(holds.get(&sid).unwrap(), Some(first.clone()));
        assert_eq!(holds.list().unwrap(), vec![first.clone()]);
        let second = Hold { due: None, attempts: 2, ..first.clone() };
        holds.set(&second).unwrap();
        assert_eq!(holds.get(&sid).unwrap(), Some(second));
        assert_eq!(holds.delete(&sid).unwrap().map(|h| h.attempts), Some(2));
        assert!(holds.delete(&sid).unwrap().is_none());
        assert!(holds.list().unwrap().is_empty());
    }

    #[test]
    fn deleting_the_session_cascades_its_hold() {
        let (dir, store, holds) = open();
        let sid = session(&store, &dir);
        holds
            .set(&Hold {
                session_id: sid.clone(),
                due: None,
                reason: "rate_limit".into(),
                model: "codex/scripted".into(),
                attempts: 0,
                created: 1.0,
            })
            .unwrap();
        store.db().delete_session(&sid).unwrap();
        assert!(holds.get(&sid).unwrap().is_none());
    }

    #[test]
    fn claim_checks_the_due_time_and_releases_row_reports_and_routes_together() {
        let (dir, store, holds) = open();
        let parent = session(&store, &dir);
        let db = store.db();
        let project = db.project_for_path(dir.path().to_str().unwrap(), None, false).unwrap().0;
        let child = db
            .create_session(
                &project,
                crate::NewSession { parent: db.session(&parent).unwrap(), ..crate::NewSession::new("child", "build") },
            )
            .unwrap()
            .id;
        db.set_report_pending(&child, Some(&parent)).unwrap();
        holds
            .set(&Hold {
                session_id: parent.clone(),
                due: Some(500.0),
                reason: "rate_limit".into(),
                model: "codex/scripted".into(),
                attempts: 0,
                created: 1.0,
            })
            .unwrap();
        let reports = [Report {
            child_id: child.clone(),
            message: message("Sub agent child finished.\n\nanswer"),
            notices: vec![json!({"kind": "subagent"})],
        }];
        // Before due: nothing changes.
        assert!(matches!(holds.claim(&parent, &reports, 400.0, Some(400.0)).unwrap(), Claim::NotDue));
        assert!(holds.get(&parent).unwrap().is_some());
        assert!(db.messages(&parent).unwrap().is_empty());
        assert!(db.pending_reports().unwrap().iter().any(|(c, p)| c == &child && p == &parent));
        // The due claim appends the report and clears the route and row in one transaction.
        let Claim::Done(done) = holds.claim(&parent, &reports, 501.0, Some(501.0)).unwrap() else {
            panic!("expected a claim");
        };
        assert_eq!(done.hold.attempts, 0);
        assert_eq!(done.stored.len(), 1);
        assert_eq!(done.stored[0].notices, vec![json!({"kind": "subagent"})]);
        assert!(holds.get(&parent).unwrap().is_none());
        assert!(db.pending_reports().unwrap().iter().all(|(c, _)| c != &child));
        let stored = db.messages(&parent).unwrap();
        assert_eq!(stored.len(), 1);
        assert!(stored[0].message.parts.iter().any(|p| matches!(p, Part::Text(t) if t.text.contains("answer"))));
        // A second claim loses nothing and appends nothing.
        assert!(matches!(holds.claim(&parent, &reports, 502.0, Some(502.0)).unwrap(), Claim::Missing));
        assert_eq!(db.messages(&parent).unwrap().len(), 1);
    }
}
