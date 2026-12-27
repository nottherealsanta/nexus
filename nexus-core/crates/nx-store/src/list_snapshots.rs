//! Session snapshots as list views need them. Every session's is kept in memory, and most of their parts (agent, skills,
//! tools, child agents) are the same in many sessions, so equal parts are stored once.

use std::collections::{HashMap, HashSet};
use std::ops::Index;
use std::sync::Arc;

use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// The large parts of a snapshot no list view reads.
const OMITS: [&str; 3] = ["tool_definitions", "system_prompt", "agent_prompt"];
const NULL: &Value = &Value::Null;

/// Skip large prompt strings and tool schemas before allocating them. Older Python snapshots may
/// need the tolerant decoder; `insert` also removes omitted fields for that path.
pub(crate) fn parse_list_snapshot(text: &str) -> serde_json::Result<Value> {
    struct Fields;
    impl<'de> Visitor<'de> for Fields {
        type Value = Value;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a session snapshot")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
            let mut kept = Map::new();
            while let Some(key) = map.next_key::<String>()? {
                if OMITS.contains(&key.as_str()) {
                    map.next_value::<IgnoredAny>()?;
                } else {
                    kept.insert(key, map.next_value()?);
                }
            }
            Ok(Value::Object(kept))
        }
    }
    let mut decoder = serde_json::Deserializer::from_str(text);
    decoder
        .deserialize_map(Fields)
        .and_then(|value| decoder.end().map(|_| value))
        .or_else(|_| nx_base::json::loads(text))
}

/// A stored snapshot without its prompts and tool definitions, read like the JSON object it was: `snapshot["agent"]`.
#[derive(Debug)]
pub struct ListSnapshot(Box<[(Arc<str>, Arc<Value>)]>);

impl Index<&str> for ListSnapshot {
    type Output = Value;

    fn index(&self, key: &str) -> &Value {
        self.0.iter().find(|(name, _)| **name == *key).map_or(NULL, |(_, value)| value)
    }
}

/// Snapshots by session id with their stored `version`, and the parts they share.
#[derive(Default)]
pub(crate) struct ListSnapshots {
    kept: HashMap<String, (i64, Arc<ListSnapshot>)>,
    names: HashSet<Arc<str>>,
    /// By the hash of a part's JSON text: `Value` equality ignores key order, which answers keep.
    parts: HashMap<[u8; 32], Arc<Value>>,
    sweep_at: usize,
}

impl ListSnapshots {
    pub fn get(&self, id: &str, version: i64) -> Option<Arc<ListSnapshot>> {
        self.kept.get(id).filter(|(kept, _)| *kept == version).map(|(_, snapshot)| snapshot.clone())
    }

    pub fn insert(&mut self, id: String, version: i64, snapshot: Value, max: usize) -> Arc<ListSnapshot> {
        if self.kept.len() >= max {
            *self = Self::default();
        }
        let mut entries = Vec::new();
        if let Value::Object(snapshot) = snapshot {
            for (name, mut value) in snapshot.into_iter().filter(|(name, _)| !OMITS.contains(&name.as_str())) {
                if name == "agent"
                    && let Some(agent) = value.as_object_mut()
                {
                    agent.shift_remove("prompt");
                }
                entries.push((self.name(name), self.part(value)));
            }
        }
        let snapshot = Arc::new(ListSnapshot(entries.into()));
        self.kept.insert(id, (version, snapshot.clone()));
        self.sweep();
        snapshot
    }

    fn name(&mut self, name: String) -> Arc<str> {
        if let Some(known) = self.names.get(name.as_str()) {
            return known.clone();
        }
        let name: Arc<str> = name.into();
        self.names.insert(name.clone());
        name
    }

    fn part(&mut self, value: Value) -> Arc<Value> {
        // Numbers are times and versions: nothing to share.
        if value.is_number() {
            return Arc::new(value);
        }
        let hash = Sha256::digest(nx_base::json::dumps(&value)).into();
        self.parts.entry(hash).or_insert_with(|| Arc::new(value)).clone()
    }

    /// Drop parts only replaced snapshots had, whenever their number has doubled.
    fn sweep(&mut self) {
        if self.parts.len() > self.sweep_at.max(1024) {
            self.parts.retain(|_, part| Arc::strong_count(part) > 1);
            self.sweep_at = self.parts.len() * 2;
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn list_decode_skips_only_top_level_omissions() {
        let text = r#"{"system_prompt":"long","tool_definitions":[{}],"agent_prompt":"long","nested":{"agent_prompt":"keep"}}"#;
        assert_eq!(parse_list_snapshot(text).unwrap(), json!({"nested":{"agent_prompt":"keep"}}));
        assert_eq!(parse_list_snapshot(r#"{"created":NaN}"#).unwrap(), json!({"created":null}));
        assert!(parse_list_snapshot("{} garbage").is_err());
    }

    #[test]
    fn equal_parts_are_shared_and_unused_ones_dropped() {
        let mut cache = ListSnapshots::default();
        let snapshot = |n: usize| {
            json!({"created": n, "directory": format!("/{n}"), "system_prompt": "long", "tool_definitions": {"a": 1},
                   "agent": {"name": "build", "prompt": "long"}, "tools": ["read", "grep"]})
        };
        let one = cache.insert("a".into(), 1, snapshot(1), 9);
        let two = cache.insert("b".into(), 1, snapshot(2), 9);
        assert!(std::ptr::eq(&one["agent"], &two["agent"]) && std::ptr::eq(&one["tools"], &two["tools"]));
        assert_eq!((&one["agent"], &two["directory"]), (&json!({"name": "build"}), &json!("/2")));
        assert!(one["system_prompt"].is_null() && one["tool_definitions"].is_null() && one["absent"].is_null());
        assert!(cache.get("a", 1).is_some() && cache.get("a", 2).is_none());
        // Key order is part of what is answered.
        let order = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        let first = cache.insert("c".into(), 1, order(r#"{"mcp": {"x": 1, "y": 2}}"#), 9);
        let second = cache.insert("d".into(), 1, order(r#"{"mcp": {"y": 2, "x": 1}}"#), 9);
        assert_ne!(first["mcp"].to_string(), second["mcp"].to_string());
        for n in 0..3000 {
            cache.insert("a".into(), n, snapshot(n as usize), 9);
        }
        assert!(cache.parts.len() <= 1025, "{}", cache.parts.len());
        cache.insert("e".into(), 1, snapshot(5), 4);
        assert_eq!(cache.kept.len(), 1);
    }
}
