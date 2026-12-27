//! Wire payload storage: lossless compression, deduplication and expiry markers (`payloads.py`).
//!
//! Only diagnostic wire traffic is stored through this module. Payloads are compressed and content-addressed
//! in `event_body`; a request manifest shares history items, instructions, schemas and inline media, and
//! reference edges retain each child until its last parent disappears. Expiry never deletes an envelope.

use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};

use nx_base::json::{PyOptions, dumps, loads, py_dumps};
use nx_base::time::now;
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

pub const WIRE_TYPES: [&str; 3] = ["wire_request", "wire_response", "wire_event"];
pub const STORED_MARKER: &str = "$nexus_payload";
pub const EXPIRED: &str = "expired";
pub const FULL: &str = "full";
const RAW: &str = "raw";
const ZLIB: &str = "zlib";
const TREE: &str = "tree-v1:";
/// Deeper than any manifest Core writes; stops a damaged database from recursing forever.
const MAX_DEPTH: usize = 512;

pub fn is_wire(kind: &str) -> bool {
    WIRE_TYPES.contains(&kind)
}

pub fn payload_bytes(data: &Value) -> usize {
    dumps(data).len()
}

/// Compress a payload, or keep it raw when compression does not pay.
pub fn encode_body(raw: &[u8]) -> Result<(&'static str, Vec<u8>)> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    encoder.write_all(raw)?;
    let compressed = encoder.finish()?;
    if compressed.len() + 16 < raw.len() {
        return Ok((ZLIB, compressed));
    }
    Ok((RAW, raw.to_vec()))
}

pub fn decode_body(encoding: &str, body: &[u8]) -> Result<Vec<u8>> {
    match encoding {
        ZLIB => {
            let mut out = Vec::new();
            flate2::read::ZlibDecoder::new(body).read_to_end(&mut out)?;
            Ok(out)
        }
        RAW => Ok(body.to_vec()),
        other => Err(Error::value(format!("unknown event body encoding {}", nx_base::compat::py_repr(other)))),
    }
}

pub fn body_sha(raw: &[u8]) -> String {
    Sha256::digest(raw).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn stored_marker(sha: &str) -> String {
    py_dumps(&json!({"$nexus_payload": "stored", "sha": sha}), &PyOptions::compact())
}

/// The small at-rest marker. The human explanation is synthesized on read.
pub fn compact_expired_marker(kind: &str, original_bytes: i64, expired_at: f64, deadline: Option<f64>) -> Value {
    let mut marker = json!({"$nexus_payload": EXPIRED, "state": EXPIRED, "event_type": kind,
                            "original_bytes": original_bytes.max(0), "expired_at": expired_at});
    if let Some(deadline) = deadline {
        marker["deadline"] = deadline.into();
    }
    marker
}

const UNAVAILABLE_NOTE: &str = "This event's diagnostic payload is unavailable; its body record is missing. The event envelope and durable id are retained. The conversation, snapshots and turn execution records are stored separately.";
const EXPIRED_NOTE: &str = "This diagnostic wire payload expired by retention. The event envelope, durable id, type, sequence and session are retained, so replay and cursors have no invisible hole. The full payload is no longer recoverable; the conversation, snapshots and turn execution records are stored separately and remain complete.";

fn set_default(map: &mut Map<String, Value>, key: &str, value: &str) {
    map.entry(key).or_insert_with(|| value.into());
}

/// Add the descriptive note and resync contract without storing it per event.
pub fn expand_marker(mut marker: Value) -> Value {
    let Some(map) = marker.as_object_mut() else { return marker };
    let (reason, note) = match map.get(STORED_MARKER).and_then(Value::as_str) {
        Some("unavailable") => ("the stored event body record is missing", UNAVAILABLE_NOTE),
        Some(EXPIRED) => ("diagnostic wire payload retention", EXPIRED_NOTE),
        _ => return marker,
    };
    set_default(map, "reason", reason);
    map.insert("note".into(), note.into());
    set_default(map, "resync", "/api/snapshot");
    marker
}

/// The full explicit marker returned to readers.
pub fn expired_marker(kind: &str, original_bytes: i64, expired_at: f64, reason: &str, deadline: Option<f64>) -> Value {
    let mut marker = compact_expired_marker(kind, original_bytes, expired_at, deadline);
    marker["reason"] = reason.into();
    expand_marker(marker)
}

/// A payload whose body is missing, reported explicitly instead of as an empty event.
pub fn unavailable_marker(kind: &str, original_bytes: i64, at: f64, reason: &str) -> Value {
    let mut marker = expired_marker(kind, original_bytes, at, reason, None);
    marker["state"] = "unavailable".into();
    marker[STORED_MARKER] = "unavailable".into();
    marker["note"] = UNAVAILABLE_NOTE.into();
    marker
}

pub fn is_expired(data: &Value) -> bool {
    matches!(data.get(STORED_MARKER).and_then(Value::as_str), Some(EXPIRED | "unavailable"))
}

struct Node {
    sha: String,
    raw: Vec<u8>,
    tree: bool,
    children: BTreeSet<String>,
}

/// A wire payload split into content-addressed components, ready to write. Building it is pure CPU, so a
/// caller can do it off the async threads and hand it to `Db::append_event`.
pub struct PreparedBody {
    pub sha: String,
    /// In write order: children before the manifests that reference them.
    nodes: Vec<Node>,
    /// The event's original payload size.
    pub raw_bytes: usize,
    /// Components compressed ahead of the write (`compress_missing`).
    encoded: HashMap<String, (&'static str, Vec<u8>)>,
}

#[derive(Default)]
struct Builder {
    nodes: Vec<Node>,
}

impl Builder {
    fn put(&mut self, value: &Value, tree: bool, children: BTreeSet<String>) -> String {
        let raw = dumps(value);
        // Distinguish a manifest from an ordinary wire JSON value with equal bytes.
        let sha = if tree { body_sha(&[b"request-tree-v1\0".as_slice(), &raw].concat()) } else { body_sha(&raw) };
        self.nodes.push(Node { sha: sha.clone(), raw, tree, children });
        sha
    }

    fn reference(&mut self, item: &Value, children: &mut BTreeSet<String>) -> Value {
        let sha = self.put(item, false, BTreeSet::new());
        children.insert(sha.clone());
        json!(["ref", sha])
    }

    fn tree(&mut self, value: &Value) -> String {
        let mut children = BTreeSet::new();
        let manifest = self.walk(value, "", &mut children);
        self.put(&manifest, true, children)
    }

    fn walk(&mut self, item: &Value, key: &str, children: &mut BTreeSet<String>) -> Value {
        let history = matches!(key, "input" | "messages" | "tools" | "contents");
        match item {
            Value::String(s) if s.starts_with("data:") => return self.reference(item, children),
            Value::Object(map) => {
                let entries: Vec<Value> = map.iter().map(|(k, v)| json!([k, self.walk(v, k, children)])).collect();
                return json!(["dict", entries]);
            }
            Value::Array(items) => {
                if history && items.len() >= 32 {
                    // Fixed groups by position: a full group is one content-addressed node, so the next request
                    // shares it and writes only its edges.
                    let (mut groups, mut tail) = (Vec::new(), Vec::new());
                    for group in items.chunks(32) {
                        if group.len() == 32 {
                            let mut group_children = BTreeSet::new();
                            let refs: Vec<Value> = group
                                .iter()
                                .map(|element| {
                                    let sha = self.tree(element);
                                    group_children.insert(sha.clone());
                                    json!(["ref", sha])
                                })
                                .collect();
                            let sha = self.put(&json!(["list", refs]), true, group_children);
                            children.insert(sha.clone());
                            groups.push(json!(["ref", sha]));
                        } else {
                            for element in group {
                                let sha = self.tree(element);
                                children.insert(sha.clone());
                                tail.push(json!(["ref", sha]));
                            }
                        }
                    }
                    return json!(["chunks", [groups, tail]]);
                }
                let out: Vec<Value> = items
                    .iter()
                    .map(|element| {
                        if history {
                            // An item may contain inline media: its own manifest owns those refs.
                            let sha = self.tree(element);
                            children.insert(sha.clone());
                            json!(["ref", sha])
                        } else {
                            self.walk(element, "", children)
                        }
                    })
                    .collect();
                return json!(["list", out]);
            }
            _ => {}
        }
        if matches!(key, "instructions" | "system") {
            return self.reference(item, children);
        }
        json!(["value", item])
    }
}

/// Split a payload into the components `store_body` stores. No database access.
pub fn prepare_body(data: &Value, request: bool) -> PreparedBody {
    let mut builder = Builder::default();
    let (sha, raw_bytes) = if request {
        // A manifest references its items, so the original size comes from one encode of the whole request.
        (builder.tree(data), payload_bytes(data))
    } else {
        let sha = builder.put(data, false, BTreeSet::new());
        let size = builder.nodes.last().map_or(0, |n| n.raw.len());
        (sha, size)
    };
    PreparedBody { sha, nodes: builder.nodes, raw_bytes, encoded: HashMap::new() }
}

pub(crate) fn stored(db: &Connection, sha: &str) -> Result<bool> {
    Ok(db.prepare_cached("select 1 from event_body where sha = ?")?.exists([sha])?)
}

/// Compress the components not stored yet, before the write that stores them.
/// `is_stored` is asked per component, so the caller holds the database lock only for that lookup.
pub fn compress_missing(prepared: &mut PreparedBody, is_stored: impl Fn(&str) -> Result<bool>) -> Result<()> {
    for node in &prepared.nodes {
        if !prepared.encoded.contains_key(&node.sha) && !is_stored(&node.sha)? {
            prepared.encoded.insert(node.sha.clone(), encode_body(&node.raw)?);
        }
    }
    Ok(())
}

/// Insert a prepared payload's components, compressing only those not stored yet. A stored component was
/// written with its child edges in the same transaction, so it is skipped whole.
pub fn write_body(db: &Connection, prepared: &PreparedBody) -> Result<String> {
    for node in &prepared.nodes {
        if stored(db, &node.sha)? {
            continue;
        }
        let fresh;
        let (encoding, body) = match prepared.encoded.get(&node.sha) {
            Some(done) => (done.0, &done.1),
            None => {
                fresh = encode_body(&node.raw)?;
                (fresh.0, &fresh.1)
            }
        };
        let encoding = if node.tree { format!("{TREE}{encoding}") } else { encoding.to_owned() };
        db.prepare_cached(
            "insert or ignore into event_body (sha, encoding, body, raw_bytes, stored_bytes, refs, created) values (?, ?, ?, ?, ?, 0, ?)",
        )?
        .execute((&node.sha, encoding, body, node.raw.len() as i64, body.len() as i64, now()))?;
        for child in &node.children {
            db.prepare_cached("insert or ignore into event_body_child values (?, ?)")?.execute((&node.sha, child))?;
        }
    }
    Ok(prepared.sha.clone())
}

/// Store lossless request components once, including exact data-URI strings.
pub fn store_body(db: &Connection, data: &Value, request: bool) -> Result<String> {
    write_body(db, &prepare_body(data, request))
}

/// The body stored under `sha`, or `None` when it or one of its components is missing.
pub fn read_body(db: &Connection, sha: &str) -> Result<Option<Value>> {
    read_node(db, sha, 0)
}

fn read_node(db: &Connection, sha: &str, depth: usize) -> Result<Option<Value>> {
    let mut statement = db.prepare_cached("select encoding, body from event_body where sha = ?")?;
    let mut rows = statement.query([sha])?;
    let Some(row) = rows.next()? else { return Ok(None) };
    let encoding: String = row.get(0)?;
    let body: Vec<u8> = row.get(1)?;
    let (tree, encoding) = match encoding.strip_prefix(TREE) {
        Some(rest) => (true, rest),
        None => (false, encoding.as_str()),
    };
    let text = String::from_utf8(decode_body(encoding, &body)?).map_err(|e| Error::value(e.to_string()))?;
    let value = loads(&text)?;
    if !tree { Ok(Some(value)) } else { walk(db, &value, depth) }
}

fn walk(db: &Connection, node: &Value, depth: usize) -> Result<Option<Value>> {
    let bad = || Error::value("malformed request manifest");
    if depth > MAX_DEPTH {
        return Err(bad());
    }
    let kind = node[0].as_str().ok_or_else(bad)?;
    let value = node.get(1).ok_or_else(bad)?;
    let list = |v: &Value| v.as_array().cloned().ok_or_else(bad);
    Ok(Some(match kind {
        "chunks" => {
            let mut out = Vec::new();
            for reference in list(&value[0])? {
                let Some(group) = walk(db, &reference, depth + 1)? else { return Ok(None) };
                out.extend(list(&group)?);
            }
            for reference in list(&value[1])? {
                let Some(item) = walk(db, &reference, depth + 1)? else { return Ok(None) };
                out.push(item);
            }
            Value::Array(out)
        }
        "ref" => return read_node(db, value.as_str().ok_or_else(bad)?, depth + 1),
        "dict" => {
            let mut out = Map::new();
            for entry in list(value)? {
                let key = entry[0].as_str().ok_or_else(bad)?.to_owned();
                let Some(item) = walk(db, &entry[1], depth + 1)? else { return Ok(None) };
                out.insert(key, item);
            }
            Value::Object(out)
        }
        "list" => {
            let mut out = Vec::new();
            for entry in list(value)? {
                let Some(item) = walk(db, &entry, depth + 1)? else { return Ok(None) };
                out.push(item);
            }
            Value::Array(out)
        }
        "value" => value.clone(),
        other => {
            return Err(Error::value(format!("unknown request manifest node {}", nx_base::compat::py_repr(other))));
        }
    }))
}
