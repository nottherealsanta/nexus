//! Durable pending session input (`inputs.py`). Inputs stay outside model context until a safe boundary
//! commits their message.

use std::collections::HashSet;
use std::sync::Mutex;

use nx_base::ids::new_id;
use nx_base::time::now;
use nx_types::{Message, StoredMessage};
use serde_json::{Value, json};

use crate::db::{Db, lock, parse, text};
use crate::error::{Error, Result};
use crate::events::NewMutation;
use crate::threads::Store;
use crate::turns::{Columns, field, str_of};

const SCHEMA: &str = include_str!("inputs.sql");

pub struct Inputs {
    store: Store,
    /// Inputs an interrupt is about to start: nothing else may take or change them. In memory only.
    reserved: Mutex<HashSet<String>>,
}

fn item(row: &Columns, held: bool) -> Result<Value> {
    let mut out = json!({
        "id": field(row, "id"), "session_id": field(row, "session_id"), "mode": field(row, "mode"),
        "parts": parse(str_of(row, "parts"))?, "created": field(row, "created"),
        "position": field(row, "position"), "state": field(row, "state"), "held": held,
    });
    if !str_of(row, "origin").is_empty() {
        out["origin"] = str_of(row, "origin").into();
    }
    Ok(out)
}

fn items((rows, held): (Vec<Columns>, Vec<String>)) -> Result<Vec<Value>> {
    rows.iter().map(|row| item(row, held.iter().any(|h| h == str_of(row, "session_id")))).collect()
}

fn held(db: &Db, session_id: &str) -> Result<bool> {
    db.exists("select 1 from input_hold where session_id = ?", [session_id])
}

fn get(db: &Db, session_id: &str, input_id: &str) -> Result<Value> {
    let row = db
        .map(
            "select * from pending_input where session_id = ? and id = ? and state = 'pending'",
            [session_id, input_id],
        )?
        .ok_or_else(|| Error::InputNotFound(format!("no pending input {input_id}")))?;
    item(&row, held(db, session_id)?)
}

/// The user message an input item stands for.
pub fn message(item: &Value) -> Result<Message> {
    Ok(Message::from_json(&json!({"role": "user", "parts": item["parts"]}))?)
}

impl Inputs {
    /// Create the input tables if needed. Blocks.
    pub fn new(store: Store) -> Result<Self> {
        {
            let db = store.db();
            db.conn.execute_batch(SCHEMA)?;
            let columns = db.columns("pending_input")?;
            for (name, definition) in [("event_id", "integer"), ("origin", "text")] {
                if !columns.contains(name) {
                    db.exec(&format!("alter table pending_input add column {name} {definition}"), [])?;
                }
            }
        }
        Ok(Self { store, reserved: Mutex::default() })
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn held(&self, session_id: &str) -> Result<bool> {
        held(&self.store.db(), session_id)
    }

    pub fn hold(&self, session_id: &str, hold: bool) -> Result<()> {
        let sql = if hold {
            "insert or ignore into input_hold values (?)"
        } else {
            "delete from input_hold where session_id = ?"
        };
        self.store.db().exec(sql, [session_id])?;
        Ok(())
    }

    /// Pending inputs on the write connection, for a caller that must see its own writes.
    pub fn list(&self, session_id: Option<&str>, mode: Option<&str>) -> Result<Vec<Value>> {
        items(self.store.db().pending_inputs(session_id, mode)?)
    }

    /// Pending inputs without waiting for the writer.
    pub fn list_read(&self, session_id: Option<&str>, mode: Option<&str>) -> Result<Vec<Value>> {
        items(self.store.peek(|db| db.pending_inputs(session_id, mode))?)
    }

    /// `list` on a given connection (a reader's snapshot).
    pub fn list_on(db: &Db, session_id: Option<&str>, mode: Option<&str>) -> Result<Vec<Value>> {
        items(db.pending_inputs(session_id, mode)?)
    }

    pub fn has_pending(&self, session_id: &str, mode: Option<&str>) -> Result<bool> {
        self.store.peek(|db| db.has_pending_input(session_id, mode))
    }

    /// Queue-mode inputs ready to start (none while held).
    pub fn queued(&self, session_id: &str) -> Result<Vec<Value>> {
        items(self.store.peek(|db| db.queued_inputs(session_id))?)
    }

    pub fn add(
        &self,
        session_id: &str,
        mode: &str,
        parts: &Value,
        mutation: Option<NewMutation>,
        origin: Option<&str>,
    ) -> Result<Value> {
        let (id, at) = (new_id("inp"), now());
        let db = self.store.db();
        db.transaction(|| {
            let position: i64 = db.scalar(
                "select coalesce(max(position), 0) + 1 from pending_input where session_id = ?",
                [session_id],
            )?;
            db.exec(
                "insert into pending_input (id,session_id,mode,parts,created,position,state,origin) values (?,?,?,?,?,?,'pending',?)",
                (&id, session_id, mode, text(parts), at, position, origin),
            )?;
            if let Some(mut record) = mutation {
                record.state = Some("resolved".into());
                record.status = Some(202);
                record.resource = Some(session_id.into());
                record.resolved = Some(at);
                record.expires = Some(at + 7.0 * 24.0 * 3600.0);
                record.body =
                    Some(json!({"input_id": id, "mode": mode, "state": "pending", "idempotency_key": record.key}));
                db.insert_mutation(&record, at)?;
            }
            Ok(())
        })?;
        get(&db, session_id, &id)
    }

    pub fn get(&self, session_id: &str, input_id: &str) -> Result<Value> {
        get(&self.store.db(), session_id, input_id)
    }

    fn check_unclaimed(&self, db: &Db, input_id: &str) -> Result<()> {
        let claimed: Option<Option<String>> =
            db.one("select turn_id from pending_input where id = ?", [input_id], |r| r.get(0))?;
        if lock(&self.reserved).contains(input_id) || claimed.flatten().is_some_and(|t| !t.is_empty()) {
            return Err(Error::InputBusy("input is already starting a turn".into()));
        }
        Ok(())
    }

    pub fn reserve(&self, session_id: &str, input_id: &str) -> Result<Value> {
        let db = self.store.db();
        let found = get(&db, session_id, input_id)?;
        self.check_unclaimed(&db, input_id)?;
        lock(&self.reserved).insert(input_id.to_owned());
        Ok(found)
    }

    /// Give up a reservation.
    pub fn release(&self, input_id: &str) {
        lock(&self.reserved).remove(input_id);
    }

    pub fn is_reserved(&self, input_id: &str) -> bool {
        lock(&self.reserved).contains(input_id)
    }

    pub fn update(&self, session_id: &str, input_id: &str, mode: Option<&str>, parts: Option<&Value>) -> Result<Value> {
        let db = self.store.db();
        let found = get(&db, session_id, input_id)?;
        self.check_unclaimed(&db, input_id)?;
        if mode.is_some_and(|m| m != "steer" || found["mode"] != "queue") {
            return Err(Error::value("mode can only be changed from queue to steer"));
        }
        let mode = mode.or_else(|| found["mode"].as_str());
        db.exec(
            "update pending_input set mode = ?, parts = ? where id = ?",
            (mode, text(parts.unwrap_or(&found["parts"])), input_id),
        )?;
        get(&db, session_id, input_id)
    }

    pub fn remove(&self, session_id: &str, input_id: &str) -> Result<Value> {
        let db = self.store.db();
        let found = get(&db, session_id, input_id)?;
        self.check_unclaimed(&db, input_id)?;
        db.transaction(|| {
            db.exec("update pending_input set state = 'removed' where id = ?", [input_id])?;
            // A hold only says "do not start queued work"; with nothing left to start it would strand the next
            // message queued after an interrupt.
            if !db.has_pending_input(session_id, None)? {
                db.exec("delete from input_hold where session_id = ?", [session_id])?;
            }
            Ok(())
        })?;
        Ok(found)
    }

    /// Move every pending input to the end of another session's queue, in order (a handoff).
    pub fn transfer(&self, session_id: &str, to: &str) -> Result<()> {
        let db = self.store.db();
        db.transaction(|| {
            let last: i64 =
                db.scalar("select coalesce(max(position), 0) from pending_input where session_id = ?", [to])?;
            let ids: Vec<String> = db.rows(
                "select id from pending_input where session_id = ? and state = 'pending' order by position",
                [session_id],
                |r| r.get(0),
            )?;
            for (offset, id) in ids.iter().enumerate() {
                db.exec(
                    "update pending_input set session_id = ?, position = ?, turn_id = null, mode = 'queue' where id = ?",
                    (to, last + offset as i64 + 1, id),
                )?;
            }
            db.exec("delete from input_hold where session_id = ?", [session_id])?;
            Ok(())
        })
    }

    pub fn move_before(&self, session_id: &str, input_id: &str, before: &str) -> Result<Value> {
        let db = self.store.db();
        let (rows, _) = db.pending_inputs(Some(session_id), None)?;
        let mut order: Vec<String> = rows.iter().map(|r| str_of(r, "id").to_owned()).collect();
        if !order.iter().any(|i| i == input_id) || !order.iter().any(|i| i == before) {
            return Err(Error::InputNotFound("input or destination not pending".into()));
        }
        self.check_unclaimed(&db, input_id)?;
        if input_id != before {
            order.retain(|i| i != input_id);
            let at = order.iter().position(|i| i == before).unwrap_or(order.len());
            order.insert(at, input_id.to_owned());
            db.transaction(|| {
                for (position, id) in order.iter().enumerate() {
                    db.exec("update pending_input set position = ? where id = ?", (position as i64 + 1, id))?;
                }
                Ok(())
            })?;
        }
        get(&db, session_id, input_id)
    }

    /// Reserve selected steers before their asynchronous delivery.
    pub fn claim_many(&self, session_id: &str, input_ids: &[String], turn_id: &str) -> Result<()> {
        let db = self.store.db();
        db.transaction(|| {
            for id in input_ids {
                get(&db, session_id, id)?;
                db.exec(
                    "update pending_input set turn_id = ? where session_id = ? and id = ? and state = 'pending'",
                    (turn_id, session_id, id),
                )?;
            }
            Ok(())
        })
    }

    /// Give a still-pending input back when the turn that claimed it ended without delivering it.
    pub fn unclaim(&self, input_id: &str) -> Result<()> {
        let sql = "update pending_input set turn_id = null where id = ? and state = 'pending'";
        self.store.db().exec(sql, [input_id])?;
        Ok(())
    }

    /// A steer that reached the end of its turn waits as a queued message.
    pub fn requeue(&self, input_id: &str) -> Result<()> {
        let sql = "update pending_input set mode = 'queue', turn_id = null where id = ?";
        self.store.db().exec(sql, [input_id])?;
        Ok(())
    }

    pub fn link_event(&self, input_id: &str, event_id: i64) -> Result<()> {
        self.store.db().exec("update pending_input set event_id = ? where id = ?", (event_id, input_id))?;
        Ok(())
    }

    pub fn deliver(&self, session_id: &str, input_id: &str, turn_id: &str) -> Result<StoredMessage> {
        self.deliver_many(session_id, &[input_id.to_owned()], turn_id, None)
    }

    /// Commit steers delivered together as one user message, each input pointing at it.
    pub fn deliver_many(
        &self,
        session_id: &str,
        input_ids: &[String],
        turn_id: &str,
        merged: Option<Message>,
    ) -> Result<StoredMessage> {
        let db = self.store.db();
        let found = input_ids.iter().map(|id| get(&db, session_id, id)).collect::<Result<Vec<_>>>()?;
        let first = found.first().ok_or_else(|| Error::InputNotFound("no pending input".into()))?;
        let merged = match merged {
            Some(merged) => merged,
            None => message(first)?,
        };
        let delivery = if first["mode"] == "steer" { "steer" } else { "queued" };
        // A merged steer is "via" only if every part was.
        let origin = first["origin"].as_str().filter(|o| found.iter().all(|i| i["origin"].as_str() == Some(o)));
        let mut stored = db.transaction(|| {
            let stored = db.insert_message(session_id, &merged, now(), origin, &[])?;
            db.record_delivered_prompt(session_id, &stored.message)?;
            db.exec("update message set delivery = ? where id = ?", (delivery, &stored.id))?;
            for id in input_ids {
                db.exec(
                    "update pending_input set state = 'delivered', message_id = ?, turn_id = ? where id = ?",
                    (&stored.id, turn_id, id),
                )?;
            }
            Ok(stored)
        })?;
        stored.delivery = Some(delivery.into());
        Ok(stored)
    }
}
