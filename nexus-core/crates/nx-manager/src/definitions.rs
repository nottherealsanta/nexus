//! The Manager tool catalog, as generated from Python's `tools.definitions()`.

use std::sync::LazyLock;

use serde_json::Value;

static DEFINITIONS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("definitions.json")).unwrap_or_else(|_| Vec::new())
});

pub fn definitions() -> Vec<Value> {
    DEFINITIONS.clone()
}
