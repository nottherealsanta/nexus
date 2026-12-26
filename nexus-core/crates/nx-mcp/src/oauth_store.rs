//! Where a remote MCP server's OAuth tokens and registered client live: `<home>/auth.json`.
//!
//! The same owner-only file the providers use (same lock and atomic rename), one entry per server under
//! the key `mcp-oauth:<scope>:<name>:<url hash>`. The URL hash binds an entry to the address it signed
//! in to: editing a server's URL never sends the old tokens to the new address. `scope` is `global` or
//! the project's log folder (`projects/<hash>`), so the same server name in two projects keeps separate
//! sign-ins.
//!
//! These functions block on a file lock: call them from a blocking thread.

use std::io;

use nx_llm::auth::{AuthError, CredentialStore};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::config::ServerConfig;

pub const PREFIX: &str = "mcp-oauth:";

fn part(text: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in text.chars() {
        let keep = c.is_ascii_alphanumeric() || "_.-".contains(c);
        if keep {
            out.push(c);
        } else if !gap {
            out.push('-');
        }
        gap = !keep;
    }
    out
}

pub fn prefix(scope: &str, name: &str) -> String {
    format!("{PREFIX}{}:{name}:", part(scope))
}

pub fn key(scope: &str, config: &ServerConfig) -> String {
    let digest = format!("{:x}", Sha256::digest(config.url.as_bytes()));
    prefix(scope, &config.name) + &digest.chars().take(12).collect::<String>()
}

/// Read, change and write one entry under `auth.lock`, through the providers' store.
fn locked(change: impl FnOnce(&CredentialStore) -> Result<(), AuthError>) -> io::Result<()> {
    let store = CredentialStore::new();
    let _lock = store.locked().map_err(error)?;
    change(&store).map_err(error)
}

fn error(error: AuthError) -> io::Error {
    io::Error::other(error.to_string())
}

fn entry(store: &CredentialStore, entry_key: &str) -> Result<Map<String, Value>, AuthError> {
    Ok(store.read(entry_key)?.and_then(|v| v.as_object().cloned()).unwrap_or_default())
}

pub fn read(entry_key: &str) -> io::Result<Map<String, Value>> {
    entry(&CredentialStore::new(), entry_key).map_err(error)
}

pub fn update(entry_key: &str, fields: Map<String, Value>) -> io::Result<()> {
    locked(|store| {
        let mut merged = entry(store, entry_key)?;
        merged.extend(fields);
        store.write(entry_key, Some(merged.into()))
    })
}

pub fn clear(entry_key: &str) -> io::Result<()> {
    locked(|store| store.write(entry_key, None))
}

/// Drop every stored sign-in for one server name (it was removed, or its address changed).
pub fn forget_server(scope: &str, name: &str) -> io::Result<()> {
    let prefix = prefix(scope, name);
    locked(|store| {
        for key in store.names()?.iter().filter(|key| key.starts_with(&prefix)) {
            store.write(key, None)?;
        }
        Ok(())
    })
}

/// An unreadable credential file is "not signed in", never a failed status call.
pub fn signed_in(scope: &str, config: &ServerConfig) -> bool {
    read(&key(scope, config))
        .is_ok_and(|entry| entry.get("tokens").and_then(Value::as_object).is_some_and(|t| !t.is_empty()))
}
