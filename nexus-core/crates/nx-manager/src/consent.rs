//! The once-per-provider privacy notice (docs/manager.md section 9, "Privacy").
//!
//! The Manager can read any session, so session text reaches the provider that runs it. The user acknowledges that
//! once per provider, stored in the preference table as `{"version", "accepted_at"}` per provider or extra account;
//! changing `NOTICE_VERSION`, or switching `[manager] model` to another provider, asks again. An extra account's
//! acknowledgement counts only while the account is active. The offline `mock` provider needs none.
//! Any doubt (an unreadable registry, preference or value) counts as not given.

use nx_base::json::{PyOptions, py_dumps};
use nx_llm::{accounts, providers};
use nx_store::Store;
use serde_json::{Value, json};

use crate::retrieval::Clock;

pub const NOTICE_VERSION: i64 = 1;

pub fn provider_of(reference: &str) -> &str {
    match reference.split_once('/') {
        Some((provider, _)) => provider,
        None => "codex",
    }
}

/// The base provider when the id has the form of an extra account, `<base>-N`.
fn extra_base(provider: &str) -> Option<&str> {
    let (base, number) = provider.rsplit_once('-')?;
    let digits = !number.is_empty() && number.chars().all(|c| c.is_ascii_digit());
    (digits && accounts::SHORT_NAMES.iter().any(|(k, _)| *k == base)).then_some(base)
}

fn account(provider: &str) -> Option<accounts::Account> {
    accounts::get(provider).ok().flatten()
}

fn active(provider: &str) -> bool {
    account(provider).is_some_and(|a| a.state == "active")
}

/// The base provider, and a name for the notice that always says which provider it is.
fn named(provider: &str) -> (String, String) {
    let label = |id: &str| providers::info(id).map(|info| info.label.to_string());
    let Some(base) = extra_base(provider) else {
        let lookup = if provider == "claude-direct" { "claude" } else { provider };
        return (provider.to_owned(), label(lookup).unwrap_or_else(|| provider.to_owned()));
    };
    let own = account(provider).map_or_else(|| provider.to_owned(), |a| a.label);
    (base.to_owned(), format!("{own} ({})", label(base).unwrap_or_else(|| base.to_owned())))
}

pub fn notice(provider: &str) -> String {
    let (base, label) = named(provider);
    let mut text = format!(
        "The Manager can read any of your sessions, so their text (titles, messages, answers, questions, and the \
         commands sessions ask to run) is sent to {label}, which runs it. What it says aloud is generated from that \
         text. Secrets in session text are masked before they reach the model or the speaker, but the masking is a \
         pattern match, not a guarantee."
    );
    if base == "codex" || base == "openai" {
        text.push_str(" With a ChatGPT sign-in this goes to OpenAI.");
    }
    text
}

#[derive(Clone)]
pub struct Consent {
    store: Store,
    clock: Clock,
}

impl Consent {
    pub fn new(store: Store, clock: Clock) -> Self {
        Self { store, clock }
    }

    fn key(provider: &str) -> String {
        format!("manager.consent.{provider}")
    }

    /// Blocks on the store.
    pub fn accepted_at(&self, provider: &str) -> nx_store::Result<Option<f64>> {
        if extra_base(provider).is_some() && !active(provider) {
            return Ok(None);
        }
        let raw = self.store.db().preference(&Self::key(provider))?;
        let data = raw.filter(|r| !r.is_empty()).and_then(|r| serde_json::from_str::<Value>(&r).ok());
        Ok(data
            .filter(|d| d.get("version").and_then(Value::as_i64) == Some(NOTICE_VERSION))
            .and_then(|d| d.get("accepted_at").and_then(Value::as_f64)))
    }

    pub fn status(&self, reference: &str) -> nx_store::Result<Value> {
        let provider = provider_of(reference);
        let given = self.accepted_at(provider)?;
        let required = provider != "mock";
        Ok(json!({
            "provider": provider,
            "version": NOTICE_VERSION,
            "required": required && given.is_none(),
            "accepted_at": given,
            "notice": if required { notice(provider) } else { String::new() },
        }))
    }

    /// `Err` is the message for the client.
    pub fn set(&self, reference: &str, accept: bool) -> Result<Value, String> {
        let provider = provider_of(reference);
        if accept && extra_base(provider).is_some() && !active(provider) {
            return Err(format!(
                "{provider} is not an active account; finish signing in to it or choose another model"
            ));
        }
        let value = accept.then(|| {
            py_dumps(&json!({"version": NOTICE_VERSION, "accepted_at": (self.clock)()}), &PyOptions::default())
        });
        self.store.db().set_preference(&Self::key(provider), value.as_deref()).map_err(|e| e.to_string())?;
        self.status(reference).map_err(|e| e.to_string())
    }
}
