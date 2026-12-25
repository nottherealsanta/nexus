//! Extra accounts per provider, in `<home>/accounts.json`, no secrets (`llmhub/accounts.py`).
//!
//! An account is a provider instance: `claude-2/<model>` uses the `claude` wire dialect and catalog with its
//! own credentials. The first account of a provider is the provider itself and has no record. Records are
//! kept after removal, so the number of an account that was ever active is never reused.
//!
//! Everything here blocks (files and file locks, some of them the credential locks a token refresh holds
//! across a request): call it from a blocking thread when a runtime is running.

use std::collections::HashSet;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::auth::store::{FileLock, flock, home};
use crate::auth::{AuthError, AuthErrorKind, CredentialStore};
use crate::providers;

pub const WORKER_LABELS: [(&str, &str); 2] =
    [("claude-code", "PTY · Claude Code"), ("agy", "ACP · Antigravity")];
pub const SHORT_NAMES: [(&str, &str); 9] = [("codex", "ChatGPT"), ("claude", "Claude"), ("grok", "Grok"),
    ("copilot", "Copilot"), ("opencode", "OpenCode"), ("openai", "OpenAI"), ("groq", "Groq"),
    ("nvidia", "NVIDIA"), ("opendesign", "OpenDesign")];
const STATES: [&str; 3] = ["pending", "active", "removed"];
pub const MAX_LABEL: usize = 40;

fn lookup(table: &[(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

pub fn worker_label(id: &str) -> Option<&'static str> {
    lookup(&WORKER_LABELS, id)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub id: String,
    pub base: String,
    pub label: String,
    /// `pending`, `active` or `removed`.
    pub state: String,
}

impl Account {
    pub fn number(&self) -> u64 {
        self.id.rsplit('-').next().and_then(|n| n.parse().ok()).unwrap_or(0)
    }
}

fn error(message: impl Into<String>) -> AuthError {
    AuthError { message: message.into(), kind: AuthErrorKind::Accounts }
}

struct Registry {
    path: PathBuf,
    store: CredentialStore,
}

impl Registry {
    fn new() -> Result<Self, AuthError> {
        let path = home()?.join("accounts.json");
        Ok(Self { store: CredentialStore::at(&path), path })
    }

    fn records(&self) -> Result<Vec<Account>, AuthError> {
        let data = self.store.read_value().map_err(|e| error(e.message))?;
        let invalid = || error(format!("{} is not a valid account registry", self.path.display()));
        let mut found = Vec::new();
        for (key, entry) in data.as_object().ok_or_else(invalid)? {
            let (base, number) = key.rsplit_once('-').ok_or_else(invalid)?;
            let number: u64 = number.parse().map_err(|_| invalid())?;
            let text = |k: &str| entry.get(k).and_then(Value::as_str);
            let (state, label) = (text("state"), text("label"));
            let (Some(state), Some(label)) = (state.filter(|s| STATES.contains(s)), label) else {
                return Err(invalid());
            };
            if lookup(&SHORT_NAMES, base).is_none()
                || *key != format!("{base}-{number}")
                || number < 2
                || text("base") != Some(base)
            {
                return Err(invalid());
            }
            found.push(Account { id: key.clone(), base: base.into(), label: label.into(), state: state.into() });
        }
        found.sort_by(|a, b| (&a.base, a.number()).cmp(&(&b.base, b.number())));
        Ok(found)
    }

    fn put(&self, account: Account) -> Result<Account, AuthError> {
        let entry = json!({"base": account.base, "label": account.label, "state": account.state});
        self.store.write(&account.id, Some(entry))?;
        Ok(account)
    }

    fn locked(&self) -> Result<FileLock, AuthError> {
        // `read_value` creates and checks the directory.
        self.store.read_value().map_err(|e| error(e.message))?;
        flock(&self.path.with_file_name("accounts.lock"))
    }
}

/// Extra accounts, removed ones included, ordered by number within a provider.
pub fn list_accounts(base: Option<&str>) -> Result<Vec<Account>, AuthError> {
    let registry = Registry::new()?;
    if std::fs::symlink_metadata(&registry.path).is_err() {
        return Ok(Vec::new());
    }
    let mut records = registry.records()?;
    records.retain(|a| base.is_none_or(|b| a.base == b));
    Ok(records)
}

pub fn get(account_id: &str) -> Result<Option<Account>, AuthError> {
    Ok(list_accounts(None)?.into_iter().find(|a| a.id == account_id))
}

pub fn find_base(provider_id: &str) -> Result<Option<String>, AuthError> {
    if provider_id == "claude-direct" {
        return Ok(Some("claude".into()));
    }
    if providers::info(provider_id).is_some() || worker_label(provider_id).is_some() {
        return Ok(Some(provider_id.into()));
    }
    Ok(get(provider_id)?.map(|a| a.base))
}

pub(crate) fn unknown_provider(provider_id: &str) -> AuthError {
    let known: Vec<&str> = providers::table().iter().map(|p| p.id).collect();
    AuthError::new(format!(
        "unknown provider {}; known: {}",
        nx_base::compat::py_repr(provider_id),
        known.join(", ")
    ))
}

pub fn base_of(provider_id: &str) -> Result<String, AuthError> {
    find_base(provider_id)?.ok_or_else(|| unknown_provider(provider_id))
}

pub fn label_of(provider_id: &str) -> Result<String, AuthError> {
    let base = base_of(provider_id)?;
    if base != provider_id
        && let Some(account) = get(provider_id)?
    {
        return Ok(account.label);
    }
    providers::info(&base)
        .map(|p| p.label)
        .or_else(|| worker_label(&base))
        .map(str::to_owned)
        .ok_or_else(|| unknown_provider(provider_id))
}

pub fn is_removed(provider_id: &str) -> Result<bool, AuthError> {
    if providers::info(provider_id).is_some() || worker_label(provider_id).is_some() {
        return Ok(false);
    }
    Ok(get(provider_id)?.is_some_and(|a| a.state == "removed"))
}

fn taken(records: &[Account], but: Option<&str>) -> HashSet<String> {
    SHORT_NAMES
        .iter()
        .map(|(_, v)| *v)
        .chain(providers::table().iter().map(|p| p.label))
        .chain(WORKER_LABELS.iter().map(|(_, v)| *v))
        .chain(
            records.iter().filter(|a| a.state != "removed" && Some(a.id.as_str()) != but).map(|a| a.label.as_str()),
        )
        .map(str::to_lowercase)
        .collect()
}

fn clean_label(label: &str, records: &[Account], but: Option<&str>) -> Result<String, AuthError> {
    let label = nx_base::compat::py_strip(label);
    let control = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    if label.is_empty() || label.chars().count() > MAX_LABEL || label.chars().any(control) {
        return Err(AuthError::new(format!(
            "an account name needs 1 to {MAX_LABEL} characters and no control characters"
        )));
    }
    if taken(records, but).contains(&label.to_lowercase()) {
        return Err(AuthError::new(format!(
            "the account name {} is already used",
            nx_base::compat::py_repr(label)
        )));
    }
    Ok(label.into())
}

fn delete_credentials(base: &str, account_id: &str) -> Result<(), AuthError> {
    let store = if base == "claude" { CredentialStore::direct() } else { CredentialStore::new() };
    if store.path()?.exists() {
        let _lock = store.locked()?;
        if store.read(account_id)?.is_some() {
            store.write(account_id, None)?;
        }
    }
    crate::hub::forget(account_id);
    Ok(())
}

pub fn create(base: &str, label: Option<&str>) -> Result<Account, AuthError> {
    let short = lookup(&SHORT_NAMES, base).ok_or_else(|| {
        AuthError::new(format!("{} does not support more accounts", nx_base::compat::py_repr(base)))
    })?;
    let registry = Registry::new()?;
    let _lock = registry.locked()?;
    let records = registry.records()?;
    let mut number = 2u64;
    while records.iter().any(|a| a.id == format!("{base}-{number}")) {
        number += 1;
    }
    let label = label.map_or_else(
        || {
            let default = format!("{short} {number}");
            let used = taken(&records, None);
            let mut label = default.clone();
            let mut extra = 2;
            while used.contains(&label.to_lowercase()) {
                label = format!("{default} ({extra})");
                extra += 1;
            }
            label
        },
        str::to_owned,
    );
    let id = format!("{base}-{number}");
    let label = clean_label(&label, &records, None)?;
    delete_credentials(base, &id)?; // left behind by an earlier dropped sign-in
    registry.put(Account { id, base: base.into(), label, state: "pending".into() })
}

fn change(
    account_id: &str,
    change: impl FnOnce(&mut Account, &[Account]) -> Result<(), AuthError>,
) -> Result<Account, AuthError> {
    let registry = Registry::new()?;
    let _lock = registry.locked()?;
    let records = registry.records()?;
    let Some(mut account) = records.iter().find(|a| a.id == account_id).cloned() else {
        return Err(AuthError::new(format!(
            "{} is not an extra account",
            nx_base::compat::py_repr(account_id)
        )));
    };
    if account.state == "removed" {
        return Err(AuthError::new(format!("{} was removed", account.label)));
    }
    change(&mut account, &records)?;
    registry.put(account)
}

pub fn activate(account_id: &str) -> Result<Account, AuthError> {
    change(account_id, |a, _| {
        a.state = "active".into();
        Ok(())
    })
}

pub fn rename(account_id: &str, label: &str) -> Result<Account, AuthError> {
    change(account_id, |a, records| {
        a.label = clean_label(label, records, Some(&a.id))?;
        Ok(())
    })
}

/// Forget an account whose first sign-in did not finish; false when it is not pending.
pub fn drop_pending(account_id: &str) -> Result<bool, AuthError> {
    let registry = Registry::new()?;
    let _lock = registry.locked()?;
    let Some(account) = registry.records()?.into_iter().find(|a| a.id == account_id && a.state == "pending") else {
        return Ok(false);
    };
    registry.store.write(account_id, None)?;
    delete_credentials(&account.base, account_id)?;
    Ok(true)
}

pub fn purge_pending() -> Result<Vec<String>, AuthError> {
    let mut dropped = Vec::new();
    for account in list_accounts(None)? {
        if account.state == "pending" && drop_pending(&account.id)? {
            dropped.push(account.id);
        }
    }
    Ok(dropped)
}

/// Delete the credentials and keep a `removed` record, so refs still parse. A pending account is dropped.
pub fn remove(account_id: &str) -> Result<(), AuthError> {
    if drop_pending(account_id)? {
        return Ok(());
    }
    let registry = Registry::new()?;
    let _lock = registry.locked()?;
    let Some(mut account) = registry.records()?.into_iter().find(|a| a.id == account_id) else {
        return Err(AuthError::new(format!(
            "{} is not an extra account",
            nx_base::compat::py_repr(account_id)
        )));
    };
    // Marked first: a sign-in that checks afterwards cannot write, an earlier write is deleted below.
    account.state = "removed".into();
    let base = registry.put(account)?.base;
    delete_credentials(&base, account_id)
}

/// Refuse to store credentials for an extra account that was dropped or removed meanwhile. Call while
/// holding the credential lock.
pub fn check_storable(base: &str, account_id: &str) -> Result<(), AuthError> {
    if account_id == base {
        return Ok(());
    }
    match get(account_id)? {
        Some(account) if account.state != "removed" => Ok(()),
        _ => Err(AuthError::new(format!("{base}: this account was removed; add it again"))),
    }
}

/// Fail when another account of `base` already holds this identity. Call while holding the credential lock.
pub fn refuse_duplicate(
    base: &str,
    account_id: &str,
    entry: &Value,
    store: &CredentialStore,
    first_key: &str,
    identity: impl Fn(&Value) -> Option<(String, String)>,
) -> Result<(), AuthError> {
    let of = |id: &str| -> Result<Option<(String, String)>, AuthError> {
        let key = if id == base { first_key } else { id };
        Ok(store.read(key)?.and_then(|e| identity(&e)))
    };
    let new = identity(entry);
    if new.is_none() || of(account_id)? == new {
        return Ok(());
    }
    let mut others = vec![base.to_string()];
    others.extend(list_accounts(Some(base))?.into_iter().filter(|a| a.state != "removed").map(|a| a.id));
    for other in others {
        if other != account_id && of(&other)? == new {
            let name = match lookup(&SHORT_NAMES, base) {
                Some(short) if other == base => short.to_string(),
                _ => label_of(&other)?,
            };
            return Err(AuthError::new(format!("{base}: already signed in as {name}")));
        }
    }
    Ok(())
}
