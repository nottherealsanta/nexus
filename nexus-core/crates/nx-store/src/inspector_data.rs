//! Read-only, shared inspector projection for the native clients, API v2 (`inspector_data.py`,
//! docs/inspector.md). Every page is bounded: a cursor-paged query per view, one batched fetch for the children
//! of the page's turns, a byte budget for details and an explicit `omitted` list.

use std::collections::{HashMap, HashSet};

use base64::Engine;
use nx_base::json::{PyOptions, py_dumps};
use nx_base::time::now;
use rusqlite::params_from_iter;
use rusqlite::types::Value as Sql;
use serde_json::{Map, Value, json};

use crate::db::{Db, compact, marks, parse};
use crate::error::{Error, Result};
use crate::events::event_columns;
use crate::turns::{Columns, field, str_of};

pub const VERSION: i64 = 2;
pub const VIEWS: [&str; 6] = ["Timing", "Conversation", "Steps", "Requests", "Raw", "Questions"];
pub const LANE_KINDS: [&str; 4] = ["turn", "model", "tool", "attempt"];
const ERROR_EVENTS: [&str; 4] = ["session.error", "retry_scheduled", "retry_exhausted", "model_fallback"];
pub const RECORD_KINDS: [&str; 6] = ["message", "event", "turn", "request", "tool", "attempt"];
pub const PAGE: usize = 50;
pub const PAGE_MAX: usize = 200;
/// Details and text carried by one response.
pub const MAX_BYTES: usize = 2_000_000;
/// Per-record detail before truncation.
pub const DETAIL_MAX: usize = 8_000;
pub const MAX_LANES: usize = 2000;
pub const MAX_TREE: usize = 200;
/// Snapshot and next-request sections the server prepends.
pub const EXTRA_MAX: usize = 200_000;
const ESC: &str = "escape '\\'";

fn pretty(value: &Value) -> String {
    py_dumps(value, &PyOptions::default().unicode().indented(2))
}

fn size_text(n: i64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    }
}

/// `text` cut to `limit` bytes on a character boundary.
fn cut(text: &str, limit: usize) -> &str {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub fn encode_cursor(tag: &str, parts: &[Value]) -> String {
    let mut all = vec![Value::from(tag)];
    all.extend_from_slice(parts);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(compact(&Value::Array(all)))
}

pub fn decode_cursor(cursor: &str, tag: &str, width: usize) -> Result<Vec<Value>> {
    let malformed = || Error::value("malformed inspector cursor");
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor.trim_end_matches('='))
        .map_err(|_| malformed())?;
    let value = parse(std::str::from_utf8(&raw).map_err(|_| malformed())?).map_err(|_| malformed())?;
    match value {
        Value::Array(mut items) if items.len() == width + 1 && items[0] == tag => Ok(items.split_off(1)),
        _ => Err(Error::value("inspector cursor does not belong to this view")),
    }
}

fn like(text: &str) -> String {
    format!("%{}%", text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))
}

/// Byte budget shared by every detail string of one response.
struct Budget {
    left: usize,
    count: usize,
    bytes: usize,
}

impl Budget {
    fn attach(&mut self, mut record: Value, full: String) -> Value {
        let size = full.len();
        let allowed = DETAIL_MAX.min(self.left);
        let (detail, truncated) = if size <= allowed {
            self.left -= size;
            (full, false)
        } else {
            let kept = cut(&full, allowed).to_owned();
            self.left -= kept.len();
            self.count += 1;
            self.bytes += size - kept.len();
            (kept, true)
        };
        record["detail"] = detail.into();
        record["detail_bytes"] = size.into();
        record["detail_truncated"] = truncated.into();
        record
    }
}

fn model_cache(m: &Value) -> Value {
    let (input, cached) = (m["input"].as_i64().unwrap_or(0), m["cached"].as_i64().unwrap_or(0));
    let mut out = m.clone();
    out["uncached"] = (input - cached).max(0).into();
    out["hit_percent"] = if input != 0 { (100.0 * cached as f64 / input as f64).into() } else { Value::Null };
    out
}

fn percent(cached: i64, input: i64) -> Value {
    if input != 0 { (100.0 * cached as f64 / input as f64).into() } else { Value::Null }
}

/// The selected session's lifetime cache report (never its children's).
pub fn cache_summary(db: &Db, sid: &str) -> Result<Value> {
    let usage = db.session_usage(sid)?;
    let models = usage["models"].as_object().cloned().unwrap_or_default();
    let sum = |key: &str| models.values().map(|m| m[key].as_i64().unwrap_or(0)).sum::<i64>();
    let with_usage = sum("requests");
    let retained: i64 = db.scalar("select count(*) from turn_request where session_id = ?", [sid])?;
    let known = !models.is_empty();
    let (input, cached) = (sum("input"), sum("cached"));
    Ok(json!({
        "scope": "session lifetime", "input": known.then_some(input), "cached": known.then_some(cached),
        "uncached": known.then_some((input - cached).max(0)),
        "hit_percent": if known { percent(cached, input) } else { Value::Null },
        "denominator": "input tokens reported by provider",
        "coverage": {"requests_with_usage": with_usage, "requests_total": retained.max(with_usage),
                     "complete": with_usage >= retained},
        "models": models.iter().map(|(n, m)| (n.clone(), model_cache(m))).collect::<Map<_, _>>(),
        "write": null, "write_known": false,
    }))
}

/// Totals over exactly the displayed page's requests; one usage per request.
fn range_cache(requests: &[&Value]) -> Value {
    let mut models: Map<String, Value> = Map::new();
    let mut with_usage = 0;
    let (mut input, mut cached) = (0, 0);
    for request in requests {
        let usage = &request["usage"];
        if !usage.is_object() {
            continue;
        }
        with_usage += 1;
        let name = request["model"].as_str().filter(|m| !m.is_empty()).unwrap_or("unknown");
        let entry = models.entry(name).or_insert_with(|| json!({"requests": 0, "input": 0, "cached": 0}));
        for (key, more) in [
            ("requests", 1),
            ("input", usage["input"].as_i64().unwrap_or(0)),
            ("cached", usage["cached"].as_i64().unwrap_or(0)),
        ] {
            entry[key] = (entry[key].as_i64().unwrap_or(0) + more).into();
        }
        input += usage["input"].as_i64().unwrap_or(0);
        cached += usage["cached"].as_i64().unwrap_or(0);
    }
    for m in models.values_mut() {
        let (i, c) = (m["input"].as_i64().unwrap_or(0), m["cached"].as_i64().unwrap_or(0));
        m["uncached"] = (i - c).into();
        m["hit_percent"] = percent(c, i);
    }
    let known = with_usage > 0;
    json!({"scope": "displayed page", "input": known.then_some(input), "cached": known.then_some(cached),
           "uncached": known.then_some(input - cached), "hit_percent": percent(cached, input),
           "denominator": "input tokens reported by provider",
           "coverage": {"requests_with_usage": with_usage, "requests_total": requests.len()}, "models": models})
}

pub fn root_of(db: &Db, sid: &str) -> Result<String> {
    let mut seen = HashSet::new();
    let mut sid = sid.to_owned();
    loop {
        let parent: Option<String> = db
            .one("select parent_id from session where id = ?", [&sid], |r| r.get(0))?
            .ok_or_else(|| Error::NotFound(format!("no session {sid}")))?;
        match parent.filter(|p| !p.is_empty() && !seen.contains(p)) {
            Some(parent) => {
                seen.insert(std::mem::replace(&mut sid, parent));
            }
            None => return Ok(sid),
        }
    }
}

pub fn tree_rows(db: &Db, root: &str, limit: usize) -> Result<(Vec<Value>, i64)> {
    let cte = "with recursive tree(id, depth) as (select id, 0 from session where id = ? union all select s.id, tree.depth + 1 from session s join tree on s.parent_id = tree.id)";
    let total = db.scalar(&format!("{cte} select count(*) from tree"), [root])?;
    let rows = db.maps(
        &format!("{cte} select s.id, s.title, s.parent_id, tree.depth, s.archived, s.agent, s.model, exists(select 1 from turn t where t.session_id = s.id and t.status = 'running') running from tree join session s on s.id = tree.id order by tree.depth, s.created, s.id limit ?"),
        (root, limit as i64),
    )?;
    let rows = rows
        .iter()
        .map(|r| {
            let on = |k| field(r, k).as_i64().unwrap_or(0) != 0;
            let title = if str_of(r, "title").is_empty() { field(r, "id") } else { field(r, "title") };
            json!({"id": field(r, "id"), "title": title, "parent": field(r, "parent_id"), "depth": field(r, "depth"),
                   "status": if on("running") { "running" } else if on("archived") { "archived" } else { "idle" },
                   "agent": field(r, "agent"), "model": field(r, "model")})
        })
        .collect();
    Ok((rows, total))
}

fn heads(db: &Db, target: &str) -> Result<Map<String, Value>> {
    let ids = db.tree_ids(target)?;
    let tree: i64 = db.scalar(
        &format!("select coalesce(max(id), 0) from event where session_id in ({})", marks(ids.len())),
        params_from_iter(&ids),
    )?;
    let own: i64 = db.scalar("select coalesce(max(id), 0) from event where session_id = ?", [target])?;
    let mut out = Map::new();
    out.insert("head".into(), tree.into());
    out.insert("session_head".into(), own.into());
    out.insert("log_head".into(), db.log_head()?.into());
    out.insert("generation".into(), db.log_generation().into());
    out.insert("floor".into(), db.log_floor()?.into());
    Ok(out)
}

pub fn head(db: &Db, sid: &str, session: Option<&str>) -> Result<Value> {
    let target = target_of(db, sid, session)?;
    let mut out = json!({"session_id": sid, "session": target});
    if let Some(map) = out.as_object_mut() {
        map.extend(heads(db, &target)?);
    }
    Ok(out)
}

fn target_of(db: &Db, sid: &str, session: Option<&str>) -> Result<String> {
    let Some(session) = session.filter(|s| !s.is_empty() && *s != sid) else { return Ok(sid.to_owned()) };
    if db.session(session)?.is_none() {
        return Err(Error::value(format!("no session {session} in this tree")));
    }
    if root_of(db, session)? != root_of(db, sid)? {
        return Err(Error::value(format!("session {session} is not in the tree of {sid}")));
    }
    Ok(session.to_owned())
}

fn status_word(item: &Value) -> String {
    let value = item.get("status").or_else(|| item.get("state"));
    value.map_or("unknown".into(), |v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
}

fn duration(item: &Value) -> String {
    match (item["started"].as_f64(), item["finished"].as_f64()) {
        (Some(start), Some(end)) => format!("{:.0} ms", (end - start).max(0.0) * 1000.0),
        (Some(_), None) => "end unknown".into(),
        _ => String::new(),
    }
}

/// The first line of what went wrong, so a failure reads in the list without opening it.
fn error_text(error: &Value) -> String {
    let error = match error {
        Value::Object(map) => map
            .get("message")
            .filter(|m| m.as_str().is_some_and(|m| !m.is_empty()))
            .or_else(|| map.get("kind"))
            .unwrap_or(&Value::Null),
        other => other,
    };
    let text = match error {
        Value::Null | Value::Bool(false) => return String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    text.trim().lines().next().unwrap_or_default().chars().take(200).collect()
}

fn lane_summary(kind: &str, label: &str, status: &str, item: &Value) -> String {
    let mut bits = vec![kind.to_owned(), label.to_owned(), status.to_owned(), duration(item)];
    if kind == "model"
        && let Some(ttfb) = item["ttfb"].as_f64()
    {
        bits.push(format!("ttfb {:.0} ms", ttfb * 1000.0));
    }
    bits.retain(|b| !b.is_empty());
    let summary = bits.join(" ");
    let error = error_text(&item["error"]);
    if error.is_empty() { summary } else { format!("{summary} · {error}") }
}

fn event_summary(row: &Columns, data: &Value) -> String {
    let kind = str_of(row, "type");
    let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let model = text(&data["model"]).or_else(|| text(&data["body"]["model"]));
    let mut bits = vec![match model {
        Some(model) => format!("{kind} {model}"),
        None => kind.to_owned(),
    }];
    if !matches!(&data["cache_refresh"], Value::Null | Value::Bool(false)) {
        bits.push("cache refresh".into());
    }
    if ERROR_EVENTS.contains(&kind) && data.is_object() {
        let failure = error_text(if kind == "session.error" { data } else { &data["reason"] });
        if !failure.is_empty() {
            bits.push(failure);
        }
    }
    if let Some(size) = field(row, "payload_bytes").as_i64().filter(|s| *s >= 0) {
        bits.push(size_text(size));
    }
    if str_of(row, "payload_state") != "full" {
        bits.push(str_of(row, "payload_state").to_owned());
    }
    bits.join(" · ")
}

fn rows_in(db: &Db, table: &str, column: &str, ids: &[String]) -> Result<Vec<Columns>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    db.maps(&format!("select * from {table} where {column} in ({})", marks(ids.len())), params_from_iter(ids))
}

/// The arguments of `inspect` after the session.
#[derive(Clone, Debug)]
pub struct Query {
    pub view: String,
    pub before: Option<String>,
    pub limit: usize,
    pub session: Option<String>,
    pub q: Option<String>,
    pub kind: Option<String>,
    pub status: Option<String>,
    pub types: Vec<String>,
    pub now: Option<f64>,
    pub max_bytes: usize,
    pub max_lanes: usize,
    pub max_tree: usize,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            view: "Timing".into(),
            before: None,
            limit: PAGE,
            session: None,
            q: None,
            kind: None,
            status: None,
            types: Vec::new(),
            now: None,
            max_bytes: MAX_BYTES,
            max_lanes: MAX_LANES,
            max_tree: MAX_TREE,
        }
    }
}

struct Lanes {
    requests: Vec<Value>,
    tools: Vec<Value>,
    attempts: Vec<Value>,
}

#[derive(Default)]
struct PageOut {
    lanes: Vec<Value>,
    records: Vec<Value>,
    cache_range: Value,
    more: bool,
    next_before: Option<String>,
    text: String,
}

struct Inspect<'a> {
    db: &'a Db,
    target: String,
    query: Query,
    now: f64,
    notes: Vec<String>,
    omitted: Vec<Value>,
    budget: Budget,
}

fn details(records: &[Value]) -> String {
    records.iter().map(|r| r["detail"].as_str().unwrap_or_default()).collect::<Vec<_>>().join("\n\n")
}

fn summarised(records: &[Value]) -> String {
    let line = |r: &Value| {
        format!("{}\n{}", r["summary"].as_str().unwrap_or_default(), r["detail"].as_str().unwrap_or_default())
    };
    records.iter().map(line).collect::<Vec<_>>().join("\n\n")
}

impl Inspect<'_> {
    fn timing(&mut self) -> Result<PageOut> {
        let q = &self.query;
        let (limit, steps) = (q.limit, q.view == "Steps");
        let mut ids = if steps { vec![self.target.clone()] } else { self.db.tree_ids(&self.target)? };
        if ids.len() > q.max_tree {
            self.omitted.push(json!({"kind": "sessions", "count": ids.len() - q.max_tree,
                                     "reason": format!("timing covers the first {} sessions of the subtree", q.max_tree)}));
            self.notes.push(format!("Showing {} of {} sessions in this tree.", q.max_tree, ids.len()));
            ids.truncate(q.max_tree);
        }
        let names: HashMap<String, Value> = rows_in(self.db, "session", "id", &ids)?
            .iter()
            .map(|r| {
                let title = if str_of(r, "title").is_empty() { field(r, "id") } else { field(r, "title") };
                (str_of(r, "id").to_owned(), title)
            })
            .collect();
        let mut conditions = vec![format!("t.session_id in ({})", marks(ids.len()))];
        let mut params: Vec<Sql> = ids.iter().map(|i| Sql::from(i.clone())).collect();
        if let Some(before) = &q.before {
            let at = decode_cursor(before, "t", 2)?;
            conditions.push("(t.started < ? or (t.started = ? and t.id < ?))".into());
            let started = crate::events::sql_value(&at[0]);
            params.extend([started.clone(), started, crate::events::sql_value(&at[1])]);
        }
        if let Some(status) = &q.status {
            conditions.push("t.status = ?".into());
            params.push(status.clone().into());
        }
        if let Some(text) = &q.q {
            // An inserted call's output is only in its tool message (matched as stored JSON text).
            let clause = format!(
                "(t.id like ? {ESC} or t.error like ? {ESC} or t.data like ? {ESC} or exists (select 1 from turn_tool x where x.turn_id = t.id and (x.name like ? {ESC} or x.arguments like ? {ESC} or x.output like ? {ESC} or (x.output is null and x.state = 'inserted' and exists (select 1 from message m where m.session_id = x.session_id and m.role = 'tool' and instr(m.parts, x.call_id) > 0 and m.parts like ? {ESC})))) or exists (select 1 from turn_request r where r.turn_id = t.id and r.model like ? {ESC}))"
            );
            let count = clause.matches('?').count();
            conditions.push(clause);
            params.extend(std::iter::repeat_n(Sql::from(like(text)), count));
        }
        params.push((limit as i64 + 1).into());
        let mut page = self.db.maps(
            &format!(
                "select t.* from turn t where {} order by t.started desc, t.id desc limit ?",
                conditions.join(" and ")
            ),
            params_from_iter(params),
        )?;
        let mut out = PageOut { more: page.len() > limit, ..Default::default() };
        let empty = page.is_empty();
        page.truncate(limit);
        if out.more
            && let Some(last) = page.last()
        {
            out.next_before = Some(encode_cursor("t", &[field(last, "started"), field(last, "id")]));
        }
        let turn_ids: Vec<String> = page.iter().map(|r| str_of(r, "id").to_owned()).collect();
        let mut turns = HashMap::new();
        for id in &turn_ids {
            turns.insert(id.clone(), self.db.turn(id)?.unwrap_or(Value::Null));
        }
        let mut by_turn: HashMap<String, Lanes> = turn_ids
            .iter()
            .map(|t| (t.clone(), Lanes { requests: Vec::new(), tools: Vec::new(), attempts: Vec::new() }))
            .collect();
        let time = |v: &Value| v["started"].as_f64().unwrap_or(0.0);
        for id in &turn_ids {
            let Some(lanes) = by_turn.get_mut(id) else { continue };
            lanes.requests = self.db.requests_for_turn(id)?;
            lanes.tools = self.db.tools_for_turn(id)?;
            lanes.tools.sort_by(|a, b| {
                time(a).total_cmp(&time(b)).then_with(|| a["call_id"].as_str().cmp(&b["call_id"].as_str()))
            });
            let mut attempts = self.db.attempts_for_turn(id)?;
            attempts.sort_by(|a, b| {
                let key = |r: &Columns| (field(r, "started").as_f64().unwrap_or(0.0), field(r, "attempt").as_i64());
                key(a)
                    .0
                    .total_cmp(&key(b).0)
                    .then(key(a).1.cmp(&key(b).1))
                    .then_with(|| str_of(a, "id").cmp(str_of(b, "id")))
            });
            lanes.attempts = attempts.into_iter().map(Value::Object).collect();
        }
        let requests: Vec<&Value> = turn_ids.iter().filter_map(|t| by_turn.get(t)).flat_map(|l| &l.requests).collect();
        out.cache_range = range_cache(&requests);
        page.reverse();
        if steps {
            for row in &page {
                let (id, session) = (str_of(row, "id"), str_of(row, "session_id"));
                let (Some(turn), Some(lanes)) = (turns.get(id), by_turn.get(id)) else { continue };
                let name = names.get(session).cloned().unwrap_or_else(|| session.into());
                let bundle = json!({"session": name, "turn": turn, "requests": lanes.requests,
                                    "tools": lanes.tools, "attempts": lanes.attempts});
                let status = turn["status"].as_str().unwrap_or_default();
                let took = Some(duration(turn)).filter(|d| !d.is_empty()).unwrap_or("running".into());
                let summary =
                    format!("turn {status} · {} requests · {} tools · {took}", lanes.requests.len(), lanes.tools.len());
                let record = json!({"kind": "turn", "id": id, "session_id": session, "turn_id": id,
                                    "started": field(row, "started"), "status": status, "summary": summary});
                out.records.push(self.budget.attach(record, pretty(&bundle)));
            }
            out.text = summarised(&out.records);
        }
        let mut built: Vec<(Value, Value)> = Vec::new();
        for row in &page {
            let (turn_id, session) = (str_of(row, "id"), str_of(row, "session_id"));
            let (Some(turn), Some(lanes)) = (turns.get(turn_id), by_turn.get(turn_id)) else { continue };
            let turn_items = std::slice::from_ref(turn);
            for (lane_kind, items) in
                [("turn", turn_items), ("model", &lanes.requests), ("tool", &lanes.tools), ("attempt", &lanes.attempts)]
            {
                if self.query.kind.as_deref().is_some_and(|k| k != lane_kind) {
                    continue;
                }
                for item in items {
                    let Some(start) = item["started"].as_f64() else { continue };
                    let end = item["finished"].as_f64();
                    let mut state = status_word(item);
                    let running = end.is_none()
                        && turn["status"] == "running"
                        && matches!(state.as_str(), "started" | "running" | "pending" | "scheduled");
                    if item["is_error"] == true {
                        state = "error".into();
                    }
                    let finish = if running { self.now } else { end.unwrap_or(start) }; // never invent an end
                    let ident = item.get("id").or_else(|| item.get("call_id")).cloned().unwrap_or(Value::Null);
                    let ident_text = ident.as_str().map_or_else(|| ident.to_string(), str::to_owned);
                    let text = |k: &str| item[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
                    let label = text("name").or_else(|| text("model")).unwrap_or_else(|| {
                        if lane_kind == "attempt" {
                            format!("#{}", item["attempt"])
                        } else {
                            let step = item.get("step").map(ToString::to_string).unwrap_or_default();
                            format!("{lane_kind} {step}").trim().to_owned()
                        }
                    });
                    let reference =
                        if lane_kind == "tool" { json!(format!("{turn_id}:{ident_text}")) } else { ident.clone() };
                    let summary = lane_summary(lane_kind, &label, &state, item);
                    let mut lane = json!({
                        "id": format!("{session}:{lane_kind}:{ident_text}"), "session": names.get(session),
                        "session_id": session, "kind": lane_kind, "label": label, "turn_id": turn_id,
                        "start": start, "end": start.max(finish), "running": running, "status": state,
                        "end_unknown": end.is_none() && !running,
                        "ref": {"kind": if lane_kind == "model" { "request" } else { lane_kind }, "id": reference},
                        "summary": summary,
                    });
                    if lane_kind == "model" && !item["ttfb"].is_null() {
                        lane["ttfb"] = item["ttfb"].clone(); // seconds from wire start to the first event
                    }
                    built.push((lane, item.clone()));
                }
            }
        }
        let start = |lane: &Value| lane["start"].as_f64().unwrap_or(0.0);
        if built.len() > self.query.max_lanes {
            let max = self.query.max_lanes;
            built.sort_by(|a, b| start(&a.0).total_cmp(&start(&b.0)));
            let dropped = built.len() - max;
            built.drain(..dropped);
            self.omitted.push(json!({"kind": "lanes", "count": dropped, "reason": format!("lane limit {max}; oldest on this page dropped")}));
            self.notes.push(format!(
                "Showing {max} of {} timing lanes; narrow with kind/status/q or page older.",
                max + dropped
            ));
        }
        let position: HashMap<&str, usize> = ids.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect();
        let place = |lane: &Value| position.get(lane["session_id"].as_str().unwrap_or_default()).copied().unwrap_or(0);
        built.sort_by(|a, b| {
            place(&a.0)
                .cmp(&place(&b.0))
                .then(start(&a.0).total_cmp(&start(&b.0)))
                .then_with(|| a.0["kind"].as_str().cmp(&b.0["kind"].as_str()))
        });
        for (lane, item) in built {
            out.lanes.push(self.budget.attach(lane, pretty(&item)));
        }
        let q = &self.query;
        if empty && q.before.is_none() && q.q.is_none() && q.status.is_none() && q.kind.is_none() {
            self.notes.push("No retained execution timings. Older sessions may have messages only.".into());
        }
        if !steps {
            out.text = if out.lanes.is_empty() {
                String::new()
            } else {
                "Select a timing lane for its retained execution details.".into()
            };
        }
        Ok(out)
    }

    fn conversation(&mut self) -> Result<PageOut> {
        let q = &self.query;
        let limit = q.limit;
        let mut conditions = vec!["session_id = ?"];
        let mut params = vec![Sql::from(self.target.clone())];
        if let Some(before) = &q.before {
            conditions.push("seq < ?");
            params.push(crate::events::sql_value(&decode_cursor(before, "c", 1)?[0]));
        }
        if let Some(kind) = &q.kind {
            conditions.push("role = ?");
            params.push(kind.clone().into());
        }
        if let Some(text) = &q.q {
            conditions.push("parts like ? escape '\\'");
            params.push(like(text).into());
        }
        params.push((limit as i64 + 1).into());
        let mut rows = self.db.maps(
            &format!("select * from message where {} order by seq desc limit ?", conditions.join(" and ")),
            params_from_iter(params),
        )?;
        let mut out = PageOut { more: rows.len() > limit, ..Default::default() };
        rows.truncate(limit);
        if out.more
            && let Some(last) = rows.last()
        {
            out.next_before = Some(encode_cursor("c", &[field(last, "seq")]));
        }
        for r in rows.iter().rev() {
            let parts = parse(str_of(r, "parts"))?;
            let get = |k| field(r, k);
            let full = json!({"id": get("id"), "seq": get("seq"), "role": get("role"), "parts": parts,
                              "created": get("created"), "origin": get("origin")});
            let count = parts.as_array().map_or(0, Vec::len);
            let summary = format!(
                "{} · {count} part{} · {}",
                str_of(r, "role"),
                if count != 1 { "s" } else { "" },
                size_text(str_of(r, "parts").len() as i64)
            );
            let record = json!({"kind": "message", "id": get("id"), "seq": get("seq"), "role": get("role"),
                                "created": get("created"), "origin": get("origin"), "session_id": self.target,
                                "summary": summary});
            out.records.push(self.budget.attach(record, pretty(&full)));
        }
        out.text = details(&out.records);
        self.notes.push("Questions and nested code calls are in the Questions and Raw views; conversation is canonical model context.".into());
        Ok(out)
    }

    fn questions(&mut self) -> Result<PageOut> {
        self.db.migrate_session_lifecycle(&self.target)?;
        let q = &self.query;
        let limit = q.limit;
        let mut conditions = vec!["session_id = ?".to_owned(), "kind = 'question'".to_owned()];
        let mut params = vec![Sql::from(self.target.clone())];
        let order = "coalesce(asked_at, replied_at, 0)";
        if let Some(before) = &q.before {
            let at = decode_cursor(before, "q", 2)?;
            conditions.push(format!("({order} < ? or ({order} = ? and ident < ?))"));
            let time = crate::events::sql_value(&at[0]);
            params.extend([time.clone(), time, crate::events::sql_value(&at[1])]);
        }
        match q.status.as_deref() {
            Some("pending") => conditions.push("replied is null".into()),
            Some("replied") => conditions.push("replied is not null".into()),
            Some(_) => return Err(Error::value("Questions status must be pending or replied")),
            None => {}
        }
        if let Some(text) = &q.q {
            conditions.push(format!("(asked like ? {ESC} or replied like ? {ESC})"));
            params.extend([Sql::from(like(text)), Sql::from(like(text))]);
        }
        params.push((limit as i64 + 1).into());
        let mut page = self.db.maps(
            &format!(
                "select *, {order} as at from wait_record where {} order by {order} desc, ident desc limit ?",
                conditions.join(" and ")
            ),
            params_from_iter(params),
        )?;
        let mut out = PageOut { more: page.len() > limit, ..Default::default() };
        page.truncate(limit);
        if out.more
            && let Some(last) = page.last()
        {
            out.next_before = Some(encode_cursor("q", &[field(last, "at"), field(last, "ident")]));
        }
        let decode = |r: &Columns, key: &str| -> Result<Value> {
            match str_of(r, key) {
                "" => Ok(Value::Null),
                text => parse(text),
            }
        };
        let mut calls = Vec::new();
        for r in &page {
            if let Some(call) = decode(r, "asked")?["call_id"].as_str().filter(|c| !c.is_empty()) {
                calls.push(call.to_owned());
            }
        }
        let mut turn_of: HashMap<String, String> = HashMap::new();
        if !calls.is_empty() {
            let mut values = vec![self.target.clone()];
            values.extend(calls.iter().cloned());
            for (call, turn) in self.db.rows(
                &format!(
                    "select call_id, turn_id from turn_tool where session_id = ? and call_id in ({}) order by rowid",
                    marks(calls.len())
                ),
                params_from_iter(values),
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )? {
                turn_of.insert(call, turn);
            }
        }
        for r in page.iter().rev() {
            let (asked, replied) = (decode(r, "asked")?, decode(r, "replied")?);
            let first = if asked.is_null() { &replied } else { &asked };
            let call = first["call_id"].as_str().map(str::to_owned);
            let state = if replied.is_null() {
                "pending".into()
            } else {
                replied["outcome"].as_str().filter(|o| !o.is_empty()).unwrap_or("replied").to_owned()
            };
            let n = asked["questions"].as_array().map_or(0, Vec::len);
            let mut summary = format!("question {state} · {n} item{}", if n != 1 { "s" } else { "" });
            if let Some(call) = call.as_deref().filter(|c| !c.is_empty()) {
                summary.push_str(&format!(" · tool call {call}"));
            }
            let turn = call.as_ref().and_then(|c| turn_of.get(c));
            let record = json!({"kind": "question", "id": field(r, "ident"), "session_id": self.target,
                                "status": state, "asked_at": field(r, "asked_at"),
                                "replied_at": field(r, "replied_at"), "call_id": call, "turn_id": turn,
                                "links": {"turn": turn, "tool": call}, "summary": summary});
            out.records.push(self.budget.attach(record, pretty(&json!({"asked": asked, "replied": replied}))));
        }
        out.text = summarised(&out.records);
        Ok(out)
    }

    fn events(&mut self) -> Result<PageOut> {
        let q = &self.query;
        let (limit, requests) = (q.limit, q.view == "Requests");
        let wire = ["wire_request", "wire_response"];
        let types: Vec<&str> = match (requests, q.types.is_empty()) {
            (true, false) => q.types.iter().map(String::as_str).filter(|t| wire.contains(t)).collect(),
            (true, true) => wire.to_vec(),
            (false, _) => q.types.iter().map(String::as_str).collect(),
        };
        let mut conditions = vec!["session_id = ?".to_owned()];
        let mut params = vec![Sql::from(self.target.clone())];
        if requests || !q.types.is_empty() {
            if requests && !q.types.is_empty() && types.is_empty() {
                conditions.push("0".into());
            } else if !types.is_empty() {
                conditions.push(format!("type in ({})", marks(types.len())));
                params.extend(types.iter().map(|t| Sql::from((*t).to_owned())));
            }
        }
        if let Some(before) = &q.before {
            conditions.push("id < ?".into());
            params.push(crate::events::sql_value(&decode_cursor(before, "e", 1)?[0]));
        }
        if let Some(text) = &q.q {
            conditions.push("(type like ? escape '\\' or data like ? escape '\\')".into());
            params.extend([Sql::from(like(text)), Sql::from(like(text))]);
            self.notes.push(
                "q matches event type and the inline payload; bodies stored out of line match by type only.".into(),
            );
        }
        params.push((limit as i64 + 1).into());
        let mut rows = self.db.rows(
            &format!("select * from event where {} order by id desc limit ?", conditions.join(" and ")),
            params_from_iter(params),
            |r| Ok((event_columns(r)?, crate::db::row_map(r)?)),
        )?;
        let mut out = PageOut { more: rows.len() > limit, ..Default::default() };
        rows.truncate(limit);
        if out.more
            && let Some((last, _)) = rows.last()
        {
            out.next_before = Some(encode_cursor("e", &[last.id.into()]));
        }
        for (columns, row) in rows.into_iter().rev() {
            let id = columns.id;
            let event = self.db.replay(id - 1, id, 1)?.pop().unwrap_or(Value::Null);
            let get = |k| field(&row, k);
            let record = json!({"kind": "event", "id": id, "seq": get("seq"), "type": get("type"), "time": get("time"),
                                "session_id": self.target, "turn_id": get("turn_id"),
                                "payload_state": get("payload_state"),
                                "summary": event_summary(&row, &event["data"])});
            out.records.push(self.budget.attach(record, pretty(&event)));
        }
        out.text = details(&out.records);
        if out.records.is_empty() {
            self.notes.push("No retained diagnostics on this page. Expired payloads cannot be reconstructed.".into());
        }
        Ok(out)
    }
}

/// One inspector page.
pub fn inspect(db: &Db, sid: &str, mut query: Query) -> Result<Value> {
    if !VIEWS.contains(&query.view.as_str()) {
        return Err(Error::value("unknown inspector view"));
    }
    if !(1..=PAGE_MAX).contains(&query.limit) {
        return Err(Error::value(format!("limit must be between 1 and {PAGE_MAX}")));
    }
    for value in [&mut query.q, &mut query.kind, &mut query.status, &mut query.before] {
        value.take_if(|v| v.is_empty());
    }
    query.types.retain(|t| !t.is_empty());
    let timing = matches!(query.view.as_str(), "Timing" | "Steps");
    if timing && query.kind.as_deref().is_some_and(|k| !LANE_KINDS.contains(&k)) {
        return Err(Error::value(format!("kind must be one of {}", LANE_KINDS.join(", "))));
    }
    let at = query.now.unwrap_or_else(now);
    let target = target_of(db, sid, query.session.as_deref())?;
    let root = root_of(db, sid)?;
    let mut run = Inspect {
        db,
        target: target.clone(),
        now: at,
        notes: vec![
            "Read-only diagnostics · newest page first · cursor paging is stable under new writes".into(),
            "Cache: lifetime provider reports of the selected session; not a prediction of the next cache hit.".into(),
            "Cache writes: unknown (providers fold them into input and the store does not retain them).".into(),
        ],
        omitted: Vec::new(),
        // text repeats the details, so the pair stays under max_bytes
        budget: Budget { left: query.max_bytes / 2, count: 0, bytes: 0 },
        query,
    };
    if let Some(compacted) = db.compaction(&target)? {
        run.notes.push(format!("Earlier diagnostics compacted: {}", pretty(&Value::Object(compacted))));
    }
    let (tree, total) = tree_rows(db, &root, run.query.max_tree)?;
    if total > tree.len() as i64 {
        run.omitted.push(json!({"kind": "tree", "count": total - tree.len() as i64,
                                "reason": format!("tree list limited to {} sessions", run.query.max_tree)}));
        run.notes.push(format!("Showing {} of {total} sessions in the tree selector.", tree.len()));
    }
    let page = match run.query.view.as_str() {
        "Timing" | "Steps" => run.timing()?,
        "Conversation" => run.conversation()?,
        "Questions" => run.questions()?,
        _ => run.events()?,
    };
    let Inspect { query, mut notes, mut omitted, budget, .. } = run;
    if budget.count > 0 {
        omitted.push(json!({"kind": "detail", "count": budget.count, "bytes": budget.bytes,
                            "reason": "detail text clipped (per-record or response byte limit); fetch /inspect/record for the full record"}));
        notes.push(format!(
            "{} detail(s) clipped, {} omitted; fetch the full record on demand.",
            budget.count,
            size_text(budget.bytes as i64)
        ));
    }
    if page.more {
        notes.push("More retained records are available with next_before.".into());
    }
    let mut filters = Map::new();
    for (key, value) in [("q", &query.q), ("kind", &query.kind), ("status", &query.status)] {
        if let Some(value) = value {
            filters.insert(key.into(), value.clone().into());
        }
    }
    if !query.types.is_empty() {
        filters.insert("type".into(), json!(query.types));
    }
    let mut out = json!({"version": VERSION, "session_id": sid, "session": target, "view": query.view,
                         "limit": query.limit, "before": query.before, "next_before": page.next_before,
                         "more": page.more, "generated": at});
    if let Some(map) = out.as_object_mut() {
        map.extend(heads(db, &target)?);
    }
    out["filters"] = filters.into();
    out["cache"] = cache_summary(db, &target)?;
    out["cache_range"] = page.cache_range;
    out["tree"] = tree.into();
    out["notes"] = notes.into();
    out["omitted"] = omitted.into();
    out["text"] = if page.text.is_empty() { "No records on this page.".into() } else { page.text.into() };
    out["records"] = page.records.into();
    out["lanes"] = page.lanes.into();
    Ok(out)
}

/// Cut a prepended section to `limit` bytes; returns `(text, omitted_bytes)`.
pub fn clip(text: &str, limit: usize) -> (String, usize) {
    if text.len() <= limit {
        return (text.to_owned(), 0);
    }
    let kept = cut(text, limit);
    (format!("{kept}\n... clipped"), text.len() - kept.len())
}

/// One full record (no truncation) of the tree containing `sid`.
pub fn record(db: &Db, sid: &str, kind: &str, ident: &str) -> Result<Option<Value>> {
    if !RECORD_KINDS.contains(&kind) {
        return Err(Error::value(format!("kind must be one of {}", RECORD_KINDS.join(", "))));
    }
    let root = root_of(db, sid)?;
    let owned = |value: Option<Value>| value.map(|v| (v["session_id"].as_str().unwrap_or_default().to_owned(), v));
    let found: Option<(String, Value)> = match kind {
        "message" => db
            .map("select * from message where id = ?", [ident])?
            .map(|r| {
                let get = |k| field(&r, k);
                let parts = parse(str_of(&r, "parts"))?;
                let value = json!({"id": get("id"), "seq": get("seq"), "role": get("role"), "parts": parts,
                               "created": get("created"), "origin": get("origin")});
                Ok::<_, Error>((str_of(&r, "session_id").to_owned(), value))
            })
            .transpose()?,
        "event" => {
            let id: i64 = ident.trim().parse().map_err(|_| Error::value("event id must be an integer"))?;
            owned(db.replay(id.saturating_sub(1), id, 1)?.pop())
        }
        "turn" => owned(db.turn(ident)?),
        "request" => owned(db.request(ident)?),
        "attempt" => owned(db.map("select * from turn_attempt where id = ?", [ident])?.map(Value::Object)),
        _ => {
            let (turn, call) = ident.split_once(':').unwrap_or((ident, ""));
            let tools = db.tools_for_turn(turn)?;
            owned(tools.into_iter().find(|t| t["call_id"] == call))
        }
    };
    let Some((owner, value)) = found else { return Ok(None) };
    if owner.is_empty() || db.session(&owner)?.is_none() || root_of(db, &owner)? != root {
        return Ok(None);
    }
    let text = pretty(&value);
    Ok(Some(json!({"version": VERSION, "kind": kind, "id": ident, "session_id": owner,
                   "detail_bytes": text.len(), "record": value})))
}
