//! Wire-only Claude tool schema compatibility; local validation keeps the original
//! (`llmhub/anthropic_schema.py`).

use nx_base::json::{PyOptions, py_dumps};
use serde_json::{Map, Value, json};

use crate::util::py_str;

const COMBINATORS: [&str; 3] = ["anyOf", "oneOf", "allOf"];
const UNIVERSAL: [&str; 13] = [
    "$ref",
    "$defs",
    "$schema",
    "definitions",
    "type",
    "anyOf",
    "allOf",
    "enum",
    "const",
    "description",
    "title",
    "default",
    "nullable",
];
const FORMATS: [&str; 10] =
    ["date-time", "time", "date", "duration", "email", "hostname", "uri", "ipv4", "ipv6", "uuid"];

fn kind(schema: &Map<String, Value>) -> Option<&str> {
    let declared = match schema.get("type") {
        Some(Value::Array(kinds)) => kinds.iter().find(|k| k.as_str() != Some("null")),
        other => other,
    };
    if let Some(kind) = declared.and_then(Value::as_str) {
        return Some(kind);
    }
    if schema.contains_key("properties") {
        Some("object")
    } else if schema.contains_key("items") || schema.contains_key("prefixItems") {
        Some("array")
    } else {
        None
    }
}

fn list(value: Option<&Value>) -> Vec<Value> {
    value.and_then(Value::as_array).cloned().unwrap_or_default()
}

fn properties(value: &Value) -> Option<&Map<String, Value>> {
    value.get("properties").and_then(Value::as_object)
}

fn fold_root(schema: &Map<String, Value>) -> Map<String, Value> {
    let mut result = schema.clone();
    let mut folded = schema.get("properties").and_then(Value::as_object).cloned().unwrap_or_default();
    let mut required = list(schema.get("required"));
    for key in COMBINATORS {
        let Some(variants) = schema.get(key).and_then(Value::as_array).filter(|v| !v.is_empty()) else {
            continue;
        };
        let conjunctive = key == "allOf";
        let foldable = variants.iter().all(|v| {
            v.as_object().is_some_and(|o| {
                matches!(kind(o), None | Some("object"))
                    && !COMBINATORS.iter().chain(&["$ref", "not", "if"]).any(|k| o.contains_key(*k))
                    && (conjunctive || o.get("additionalProperties").is_none_or(|a| a == &Value::Bool(false)))
            })
        });
        if !foldable {
            continue;
        }
        let mut declared: Vec<(String, Vec<Value>)> = Vec::new();
        let mut shared = list(variants[0].get("required"));
        for variant in variants {
            for (name, value) in properties(variant).into_iter().flatten() {
                let at = declared.iter().position(|(n, _)| n == name).unwrap_or_else(|| {
                    declared.push((name.clone(), Vec::new()));
                    declared.len() - 1
                });
                if !declared[at].1.contains(value) {
                    declared[at].1.push(value.clone());
                }
            }
            let keys = list(variant.get("required"));
            if conjunctive {
                for k in keys {
                    if !required.contains(&k) {
                        required.push(k);
                    }
                }
            } else {
                shared.retain(|k| keys.contains(k));
            }
        }
        if !conjunctive {
            for k in shared {
                if !required.contains(&k) {
                    required.push(k);
                }
            }
        }
        for (name, mut choices) in declared {
            if folded.contains_key(&name) {
                continue;
            }
            let unconstrained = !conjunctive
                && variants.iter().any(|v| {
                    !properties(v).is_some_and(|p| p.contains_key(&name))
                        && v.get("additionalProperties") != Some(&Value::Bool(false))
                });
            let value = if unconstrained {
                json!({})
            } else if choices.len() == 1 {
                choices.remove(0)
            } else {
                let mut node = Map::new();
                node.insert(if conjunctive { "allOf" } else { "anyOf" }.into(), choices.into());
                node.into()
            };
            folded.insert(name, value);
        }
    }
    if !folded.is_empty() || schema.contains_key("properties") {
        result.insert("properties".into(), folded.into());
    }
    if !required.is_empty() || schema.contains_key("required") {
        result.insert("required".into(), required.into());
    }
    result
}

fn normalize(schema: &Value, root: bool) -> Value {
    let Some(object) = schema.as_object() else { return schema.clone() };
    let extra: &[&str] = match kind(object) {
        Some("object") => &["properties", "required", "additionalProperties"],
        Some("array") => &["items", "prefixItems", "minItems"],
        Some("string") => &["format"],
        _ => &[],
    };
    let (mut result, mut spilled) = (Map::new(), Map::new());
    for (key, value) in object {
        let key_str = key.as_str();
        let mut supported =
            (UNIVERSAL.contains(&key_str) || extra.contains(&key_str)) && !(root && COMBINATORS.contains(&key_str));
        if key == "format" {
            supported = supported && value.as_str().is_some_and(|f| FORMATS.contains(&f));
        }
        if key == "minItems" {
            supported = supported && matches!(value.as_f64(), Some(n) if n == 0.0 || n == 1.0);
        }
        let target = if supported { &mut result } else { &mut spilled };
        target.insert(key.clone(), value.clone());
    }
    for key in ["properties", "$defs", "definitions"] {
        if let Some(Value::Object(nodes)) = result.get_mut(key) {
            for node in nodes.values_mut() {
                *node = normalize(node, false);
            }
        }
    }
    let each = |nodes: &mut Vec<Value>| {
        for node in nodes {
            *node = normalize(node, false);
        }
    };
    for key in ["items", "additionalProperties"] {
        match result.get_mut(key) {
            Some(node @ Value::Object(_)) => *node = normalize(node, false),
            Some(Value::Array(nodes)) => each(nodes),
            _ => {}
        }
    }
    for key in ["prefixItems", "anyOf", "allOf"] {
        if let Some(Value::Array(nodes)) = result.get_mut(key) {
            each(nodes);
        }
    }
    spill(result, spilled)
}

fn spill(mut result: Map<String, Value>, spilled: Map<String, Value>) -> Value {
    if !spilled.is_empty() {
        let text = format!(
            "{}\nInput must also satisfy these JSON Schema constraints: {}",
            result.get("description").map(py_str).unwrap_or_default(),
            py_dumps(&spilled.into(), &PyOptions::compact())
        );
        let text = text.trim_start_matches(nx_base::compat::is_py_space);
        result.insert("description".into(), text.into());
    }
    result.into()
}

/// Wire-only for Chat Completions hosts, which reject a root `anyOf`/`oneOf`/`allOf`. Object branches fold
/// into the properties and the constraint moves into the description; local validation keeps the original.
pub fn flatten_root_combinators(schema: &Value) -> Value {
    let Some(object) = schema.as_object().filter(|o| COMBINATORS.iter().any(|k| o.contains_key(*k))) else {
        return schema.clone();
    };
    let mut result = fold_root(object);
    let mut moved = Map::new();
    for key in COMBINATORS {
        if let Some(value) = result.shift_remove(key) {
            moved.insert(key.into(), value);
        }
    }
    spill(result, moved)
}

pub fn normalize_tool_schema(schema: &Value) -> Value {
    // Do not close unspecified/open maps: normalization must not narrow accepted inputs.
    match schema.as_object() {
        Some(object) => normalize(&fold_root(object).into(), true),
        None => schema.clone(),
    }
}

/// Count optional/union grammar slots without changing the accepted input shape.
pub fn strict_schema_cost(schema: &Value) -> Option<(usize, usize)> {
    let object = schema.as_object()?;
    if ["oneOf", "allOf", "$ref", "patternProperties", "propertyNames"].iter().any(|k| object.contains_key(*k)) {
        return None;
    }
    let kind = kind(object);
    if kind.is_none() && !["anyOf", "enum", "const"].iter().any(|k| object.contains_key(*k)) {
        return None;
    }
    if (kind == Some("object") || object.contains_key("additionalProperties"))
        && object.get("additionalProperties") != Some(&Value::Bool(false))
    {
        return None;
    }
    let mut optional = 0;
    let mut unions = usize::from(
        object.get("type").is_some_and(Value::is_array) || object.get("anyOf").is_some_and(Value::is_array),
    );
    let mut children: Vec<&Value> = Vec::new();
    if let Some(properties) = properties(schema) {
        let required = list(object.get("required"));
        optional = properties.keys().filter(|k| !required.iter().any(|r| r.as_str() == Some(k.as_str()))).count();
        children.extend(properties.values());
    }
    for key in ["$defs", "definitions"] {
        children.extend(object.get(key).and_then(Value::as_object).into_iter().flat_map(Map::values));
    }
    for key in ["items", "prefixItems", "anyOf"] {
        match object.get(key) {
            Some(Value::Array(nodes)) => children.extend(nodes),
            Some(node @ Value::Object(_)) => children.push(node),
            _ => {}
        }
    }
    if kind == Some("array") && !object.contains_key("items") {
        return None;
    }
    for child in children {
        let cost = strict_schema_cost(child)?;
        optional += cost.0;
        unions += cost.1;
    }
    Some((optional, unions))
}
