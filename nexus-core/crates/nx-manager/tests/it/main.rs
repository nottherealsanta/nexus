//! Needs `nexus-core/.venv` (or `NX_PYTHON`) and fails without it; `NX_SKIP_DIFFERENTIAL=1` skips.

mod actions;
mod authority;
mod browser;
mod consent;
mod context;
mod digest;
mod effort;
mod essentials;
mod fallback;
mod guards;
mod memory;
mod message;
mod modal;
mod parity;
mod project_brief;
mod pull;
mod redteam;
mod retrieval;
mod risk;
mod service;
mod stage;
mod store;
mod support;
mod tier1;
mod topics;
mod voice_context;

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

pub fn skip() -> bool {
    std::env::var_os("NX_SKIP_DIFFERENTIAL").is_some()
}

/// Run `tests/it/<script>` with the Core's Python and return the JSON it prints.
pub fn python(script: &str, args: &[&Path]) -> Value {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let python = std::env::var_os("NX_PYTHON").map_or_else(|| core.join(".venv/bin/python"), PathBuf::from);
    let output = Command::new(python)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it").join(script))
        .args(args)
        .env("PYTHONPATH", &core)
        .env("NEXUS10_HOME", args.first().and_then(|p| p.parent()).unwrap_or(&core))
        .output()
        .expect("run Python");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).expect("JSON from Python")
}
