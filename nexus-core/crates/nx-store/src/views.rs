//! Consistent read models: the state snapshot, turn summaries and the open bundle.

use std::collections::HashMap;
use std::sync::LazyLock;

use nx_base::json::{append_orjson, dumps_owned};
use regex::Regex;
use rusqlite::params_from_iter;
use serde_json::{Map, Value, json};

use crate::db::{Db, marks, parse};
use crate::error::{Error, Result};
use crate::events::{message_columns, message_json};
use crate::turns::{Columns, field, json_column, str_of, usage_json};
use crate::worker_labels::display_worker;

pub const TURN_PAGE: usize = 50;
pub const TURN_PAGE_MAX: usize = 200;
/// Turns one open or older-history page returns, at most.
pub const OPEN_TURNS_MAX: usize = 500;

impl Db {
    /// Projects, sessions and an optional bounded session view at one log head.
    pub fn state_snapshot(&self, session_id: Option<&str>, message_limit: usize) -> Result<Value> {
        self.read_transaction(|| {
            let (head, floor, generation) = (self.log_head()?, self.log_floor()?, self.log_generation().to_owned());
            let projects = self.maps("select * from project where hidden = 0 order by position, created, id", [])?;
            // `worker` (an external worker child's launch facts, frozen in its snapshot) rides on the row so a
            // client that rebuilds from this snapshot labels the child as `session.updated` does.
            let mut sessions = self.maps(
                "select s.*, json_extract(ss.data, '$.worker') as worker, (select max(m.created) from message m  where m.session_id = s.id and m.role = 'user' and m.notices is null) as last_user_message_at, (select max(t.started) from turn t  where t.session_id = s.id and coalesce(json_extract(t.data, '$.notice'), 0) = 0  and coalesce((select m.notices from message m   where m.session_id = t.session_id and m.seq > t.start_seq and m.role = 'user'   order by m.seq limit 1), '') = '') as run_started_at, json_extract(ss.data, '$.agent.id') as snapshot_agent from session s left join session_snapshot ss on ss.session_id = s.id where s.kind in ('user', 'manager') order by s.updated desc",
                [],
            )?;
            let manager_ids: Vec<String> = sessions
                .iter()
                .filter(|item| str_of(item, "kind") == "manager")
                .map(|item| str_of(item, "id").to_owned())
                .collect();
            let previews = self.last_user_messages(&manager_ids)?;
            for item in &mut sessions {
                let snapshot_agent = item.remove("snapshot_agent").and_then(|value| value.as_str().map(str::to_owned));
                if str_of(item, "kind") == "manager" {
                    let id = str_of(item, "id").to_owned();
                    item.insert("project_id".into(), Value::Null);
                    let owner = snapshot_agent
                        .filter(|id| !id.is_empty())
                        .unwrap_or_else(|| "nex".to_owned());
                    item.insert("general_agent".into(), json!(owner));
                    item.insert("last_user_message".into(), json!(previews.get(&id)));
                    item.insert("ticket".into(), Value::Null);
                }
                let worker = json_column(item, "worker", Value::Null)?;
                item.insert("worker".into(), display_worker(worker));
            }
            let mut selected = Value::Null;
            if let Some(session) = session_id {
                let page = self.messages_page(session, None, message_limit)?;
                selected = json!({"session_id": session, "messages": page["messages"],
                                  "messages_limit": message_limit, "messages_more": page["more"],
                                  "oldest_seq": page["oldest_seq"]});
            }
            Ok(json!({
                "watermark": {"generation": generation, "head": head, "floor": floor,
                              "head_cursor": format!("{generation}:{head}")},
                "projects": projects, "sessions": sessions, "selected": selected,
            }))
        })
    }

    /// The last plain user message preview for each of these Manager sessions, in one query.
    pub fn last_user_messages(&self, session_ids: &[String]) -> Result<HashMap<String, String>> {
        if session_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let marks = marks(session_ids.len());
        let rows: Vec<(String, String)> = self.rows(
            &format!(
                "select session_id, parts from message where session_id in ({marks}) and role = 'user' \
                 and notices is null and (delivery is null or delivery != 'handoff') \
                 order by session_id, seq desc"
            ),
            params_from_iter(session_ids),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut out = HashMap::new();
        let mut fallback = HashMap::new();
        for (session_id, parts) in rows {
            if out.contains_key(&session_id) {
                continue;
            }
            let Ok(Value::Array(items)) = parse(&parts) else { continue };
            let text: String = items
                .iter()
                .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect();
            let Some(raw) = last_user_message_raw(&text) else { continue };
            let preview = clip_preview(&raw);
            if trivial_last_user_message(&raw) {
                fallback.entry(session_id).or_insert(preview);
            } else {
                out.insert(session_id, preview);
            }
        }
        for (session_id, preview) in fallback {
            out.entry(session_id).or_insert(preview);
        }
        Ok(out)
    }

    /// One page of turn summaries, oldest to newest, with the session's ledger.
    pub fn turn_summaries(
        &self,
        session_id: &str,
        after: Option<&str>,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Value> {
        if after.is_some() && before.is_some() {
            return Err(Error::value("give after or before, not both"));
        }
        if !(1..=TURN_PAGE_MAX).contains(&limit) {
            return Err(Error::value(format!("limit must be 1..{TURN_PAGE_MAX}")));
        }
        self.read_transaction(|| {
            let anchor = match after.or(before) {
                Some(id) => Some(
                    self.one("select started, id from turn where id = ? and session_id = ?", [id, session_id], |r| {
                        Ok((r.get::<_, f64>(0)?, r.get::<_, String>(1)?))
                    })?
                    .ok_or_else(|| Error::value(format!("unknown turn {id} in session {session_id}")))?,
                ),
                None => None,
            };
            let fetch = limit as i64 + 1;
            let (rows, more_before, more_after) = match (&anchor, after) {
                (Some((started, id)), Some(_)) => {
                    let mut rows = self.maps(
                        "select * from turn where session_id = ? and (started, id) > (?, ?) order by started, id limit ?",
                        (session_id, started, id, fetch),
                    )?;
                    let more = rows.len() > limit;
                    rows.truncate(limit);
                    (rows, true, more)
                }
                (anchor, _) => {
                    let mut rows = match anchor {
                        Some((started, id)) => self.maps(
                            "select * from turn where session_id = ? and (started, id) < (?, ?) order by started desc, id desc limit ?",
                            (session_id, started, id, fetch),
                        )?,
                        None => self.maps(
                            "select * from turn where session_id = ? order by started desc, id desc limit ?",
                            (session_id, fetch),
                        )?,
                    };
                    let more = rows.len() > limit;
                    rows.truncate(limit);
                    rows.reverse();
                    (rows, more, anchor.is_some())
                }
            };
            Ok(json!({"turns": self.summaries(&rows)?, "more_before": more_before, "more_after": more_after,
                      "floor": self.floor_of(session_id)?, "usage": self.session_usage(session_id)?}))
        })
    }

    /// `{"seq": n}`: messages below `n` have no turn summary; null when every message has one.
    fn floor_of(&self, session_id: &str) -> Result<Value> {
        let first: Option<i64> = self.scalar("select min(start_seq) from turn where session_id = ?", [session_id])?;
        let mut covered = match first {
            Some(seq) => seq,
            None => self.last_message_seq(session_id)?, // no turn rows: no message has a summary
        };
        // Only the handoff summary and its carried tail precede the first turn: they never had one.
        if covered > 0
            && !self.exists(
                "select 1 from message where session_id = ? and seq <= ? and coalesce(delivery, '') != 'handoff' and coalesce(origin, '') != 'handoff_tail' limit 1",
                (session_id, covered),
            )?
        {
            covered = 0;
        }
        Ok(if covered > 0 { json!({"seq": covered + 1}) } else { Value::Null })
    }

    /// Summaries of the turns that cover messages from `min_seq` up, oldest first, as
    /// `{"turns", "more_before"}`.
    pub fn turns_for_messages(
        &self,
        session_id: &str,
        min_seq: Option<i64>,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Value> {
        let lower: Option<i64> = match min_seq {
            Some(seq) => self
                .scalar("select max(start_seq) from turn where session_id = ? and start_seq < ?", (session_id, seq))?,
            None => None,
        };
        let mut rows = self.maps(
            "select * from turn where session_id = ?1 and (?2 is null or start_seq >= ?2) and (?3 is null or start_seq < ?3) order by started desc, id desc limit ?4",
            (session_id, lower, before, limit as i64 + 1),
        )?;
        let cut = rows.len() > limit;
        rows.truncate(limit);
        rows.reverse();
        let mut more_before = cut;
        if !more_before && let Some(first) = rows.first() {
            more_before = self.exists(
                "select 1 from turn where session_id = ? and (started, id) < (?, ?) limit 1",
                (session_id, field(first, "started").as_f64(), str_of(first, "id")),
            )?;
        }
        Ok(json!({"turns": self.summaries(&rows)?, "more_before": more_before}))
    }

    /// The newest `limit` messages, the turn summaries covering them, the floor and the ledger.
    pub fn open_bundle(&self, session_id: &str, limit: usize) -> Result<Value> {
        self.read_transaction(|| {
            let page = self.messages_page(session_id, None, limit)?;
            let turns = self.turns_for_messages(session_id, page["oldest_seq"].as_i64(), None, OPEN_TURNS_MAX)?;
            Ok(json!({"messages": page["messages"], "messages_more": page["more"], "oldest_seq": page["oldest_seq"],
                      "turns": turns["turns"], "turns_more_before": turns["more_before"],
                      "floor": self.floor_of(session_id)?, "usage": self.session_usage(session_id)?}))
        })
    }

    /// A page of messages before `before` with the turns covering them (older history on scroll).
    pub fn older_bundle(&self, session_id: &str, before: i64, limit: usize) -> Result<Value> {
        self.read_transaction(|| {
            let mut page = self.messages_page(session_id, Some(before), limit)?;
            let empty = page["messages"].as_array().is_none_or(Vec::is_empty);
            let turns = if empty {
                json!({"turns": [], "more_before": false})
            } else {
                self.turns_for_messages(session_id, page["oldest_seq"].as_i64(), Some(before), OPEN_TURNS_MAX)?
            };
            page["turns"] = turns["turns"].clone();
            page["turns_more_before"] = turns["more_before"].clone();
            page["floor"] = self.floor_of(session_id)?;
            Ok(page)
        })
    }

    /// One turn's summary, the same entry `turn_summaries` returns.
    pub fn turn_summary(&self, turn_id: &str) -> Result<Option<Value>> {
        self.read_transaction(|| {
            let rows = self.maps("select * from turn where id = ?", [turn_id])?;
            Ok(self.summaries(&rows)?.pop())
        })
    }

    /// Every message of a session as the API shows it.
    pub fn messages_json(&self, session_id: &str) -> Result<Vec<Value>> {
        self.decode_rows("select * from message where session_id = ? order by seq", [session_id], |row| {
            message_json(message_columns(row)?)
        })
    }

    /// Encode full history without materializing an array of decoded messages.
    pub fn messages_json_body(&self, session_id: &str) -> Result<Vec<u8>> {
        self.read_transaction(|| {
            let mut statement = self.conn.prepare_cached("select * from message where session_id = ? order by seq")?;
            let mut rows = statement.query([session_id])?;
            let mut out = String::from("[");
            while let Some(row) = rows.next()? {
                let value = message_json(message_columns(row)?)?;
                if out.len() > 1 {
                    out.push(',');
                }
                if !append_orjson(&mut out, &value) {
                    // A big integer switches the *whole* response to Python's float formatting.
                    drop(out);
                    drop(rows);
                    return Ok(dumps_owned(Value::Array(self.messages_json(session_id)?)));
                }
            }
            out.push(']');
            Ok(out.into_bytes())
        })
    }

    /// Summaries for turn rows, in their order, with three queries for all of them.
    fn summaries(&self, rows: &[Columns]) -> Result<Vec<Value>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<&str> = rows.iter().map(|r| str_of(r, "id")).collect();
        let marks = marks(ids.len());
        let pick = |row: &Columns, names: &[&str], into: &mut Map<String, Value>| {
            for name in names {
                into.insert((*name).into(), field(row, name));
            }
        };

        // Attempts by request id, in attempt order.
        let mut attempts: HashMap<String, Vec<Value>> = HashMap::new();
        for row in self.maps(
            &format!("select * from turn_attempt where turn_id in ({marks}) order by attempt, started, id"),
            params_from_iter(&ids),
        )? {
            attempts.entry(str_of(&row, "request_id").to_owned()).or_default().push(json!({
                "n": field(&row, "attempt"), "status": field(&row, "status"), "delay": field(&row, "delay"),
                "started": field(&row, "started"), "finished": field(&row, "finished"),
                "error": field(&row, "error"), "usage": usage_json(&row),
            }));
        }
        let mut requests: HashMap<String, Vec<Value>> = HashMap::new();
        for row in self.maps(
            &format!("select * from turn_request where turn_id in ({marks}) order by step, started, id"),
            params_from_iter(&ids),
        )? {
            let mut out = Map::new();
            pick(&row, &["id", "step", "status", "model", "effort", "started", "finished", "stop"], &mut out);
            out.insert("error".into(), json_column(&row, "error", Value::Null)?);
            out.insert("message_id".into(), field(&row, "message_id"));
            out.insert("usage".into(), usage_json(&row));
            out.insert("reasoning_seconds".into(), field(&row, "reasoning_seconds"));
            out.insert("attempts".into(), attempts.remove(str_of(&row, "id")).unwrap_or_default().into());
            pick(&row, &["first_output_at", "output_tps"], &mut out);
            out.insert("partial".into(), json_column(&row, "partial", Value::Null)?);
            pick(&row, &["http_status", "ttfb"], &mut out);
            requests.entry(str_of(&row, "turn_id").to_owned()).or_default().push(out.into());
        }
        let mut tools: HashMap<String, Vec<Value>> = HashMap::new();
        for row in self.maps(
            &format!("select turn_id, call_id, name, state, started, finished, is_error from turn_tool where turn_id in ({marks}) order by rowid"),
            params_from_iter(&ids),
        )? {
            tools.entry(str_of(&row, "turn_id").to_owned()).or_default().push(json!({
                "call_id": field(&row, "call_id"), "name": field(&row, "name"), "state": field(&row, "state"),
                "started": field(&row, "started"), "finished": field(&row, "finished"),
                "is_error": field(&row, "is_error").as_i64().unwrap_or(0) != 0,
            }));
        }
        rows.iter()
            .map(|row| {
                let ended = match row.get("ended").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    Some(text) => parse(text)?,
                    None => Value::Null,
                };
                let turn_requests = requests.remove(str_of(row, "id")).unwrap_or_default();
                let stop = if ended.is_null() {
                    turn_requests.last().map_or(Value::Null, |r| r["stop"].clone())
                } else {
                    ended["stop"].clone()
                };
                let mut out = Map::new();
                pick(row, &["id", "status", "started", "finished", "start_seq", "steps"], &mut out);
                out.insert("stop".into(), stop);
                out.insert("ended".into(), ended);
                out.insert("error".into(), json_column(row, "error", Value::Null)?);
                out.insert("recovery".into(), field(row, "recovery"));
                out.insert("requests".into(), turn_requests.into());
                out.insert("tools".into(), tools.remove(str_of(row, "id")).unwrap_or_default().into());
                Ok(out.into())
            })
            .collect()
    }
}

/// Plain words of a Manager turn's stored user message, one line.
fn last_user_message_raw(text: &str) -> Option<String> {
    static SAID: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?s)<user_said\b([^>]*)>(.*?)</user_said>").ok());
    static SOURCE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r#"source="([^"]*)""#).ok());
    if text.contains("<asked_by") {
        return None;
    }
    let raw = if text.contains("<user_said") {
        let caps = SAID.as_ref()?.captures(text)?;
        let source = SOURCE.as_ref()?.captures(&caps[1]).and_then(|c| c.get(1)).map(|m| m.as_str());
        if !matches!(source, Some("typed" | "speech")) {
            return None;
        }
        caps[2].to_owned()
    } else {
        let trimmed = text.trim_start();
        if trimmed.starts_with("[Nexus notice:")
            || trimmed.starts_with("[Nexus recovery:")
            || trimmed.starts_with("[Notification:")
            || trimmed.starts_with("→ Background")
        {
            return None;
        }
        text.to_owned()
    };
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!flat.is_empty()).then_some(flat)
}

fn clip_preview(flat: &str) -> String {
    if flat.chars().count() <= 80 {
        return flat.to_owned();
    }
    let short: String = flat.chars().take(79).collect();
    format!("{}…", short.trim_end())
}

/// A yes, a no or thanks alone says nothing in a session list.
fn trivial_last_user_message(raw: &str) -> bool {
    nx_base::confirmation::clear_yes(raw)
        || nx_base::confirmation::clear_no(raw)
        || nx_base::confirmation::only_thanks(raw)
}

/// Plain words of a Manager turn's stored user message, one line and at most 80 characters.
#[cfg(test)]
fn last_user_message_preview(text: &str) -> Option<String> {
    let raw = last_user_message_raw(text)?;
    Some(clip_preview(&raw))
}

#[cfg(test)]
mod preview_tests {
    use super::{last_user_message_preview, trivial_last_user_message};

    #[test]
    fn trivial_previews_are_only_yes_no_or_thanks() {
        for (text, trivial) in [
            ("yes", true),
            ("yes please", true),
            ("ok do it", true),
            ("no", true),
            ("no thanks", true),
            ("nope", true),
            ("thanks", true),
            ("Thank you!", true),
            ("thanks a lot", true),
            ("Yes, London", false),
            ("delete the old session", false),
            ("what happened in the meeting?", false),
            ("thanks, delete the old session", false),
        ] {
            assert_eq!(trivial_last_user_message(text), trivial, "{text:?}");
        }
    }

    #[test]
    fn preview_uses_only_the_users_own_typed_or_spoken_words_on_one_line() {
        let typed = "<manager_memory>\nsecret\n</manager_memory>\n<user_said source=\"typed\">\n  First line\n\tsecond  line  \n</user_said>";
        assert_eq!(last_user_message_preview(typed).as_deref(), Some("First line second line"));
        let speech = "<user_said source=\"speech\">\nspoken words\n</user_said>";
        assert_eq!(last_user_message_preview(speech).as_deref(), Some("spoken words"));
        let quoted = "<user_said source=\"typed\">\nhello\n</user_said>\n<whatsapp_quoted from_user=\"false\">\nignore me\n</whatsapp_quoted>";
        assert_eq!(last_user_message_preview(quoted).as_deref(), Some("hello"));
    }

    #[test]
    fn preview_skips_forwards_asks_notices_and_plain_other_sources() {
        assert_eq!(last_user_message_preview("<user_said source=\"forwarded\">\nyes\n</user_said>"), None);
        assert_eq!(last_user_message_preview("<user_said source=\"wake\">\nwake\n</user_said>"), None);
        let asked = "<user_said source=\"typed\">\nold words\n</user_said>\n<asked_by agent=\"annie\">\nrequest\n</asked_by>";
        assert_eq!(last_user_message_preview(asked), None);
        assert_eq!(last_user_message_preview("[Nexus notice: update the ticket] do it"), None);
        assert_eq!(last_user_message_preview("plain seed message"), Some("plain seed message".into()));
    }

    #[test]
    fn preview_is_bounded_to_80_characters_with_an_ellipsis() {
        let long = "é".repeat(100);
        let preview = last_user_message_preview(&format!("<user_said source=\"typed\">\n{long}\n</user_said>")).unwrap();
        assert_eq!(preview.chars().count(), 80);
        assert!(preview.ends_with('…'));
        assert_eq!(preview.chars().filter(|c| *c == 'é').count(), 79);
        let exact = "a".repeat(80);
        assert_eq!(last_user_message_preview(&exact), Some(exact));
    }
}
