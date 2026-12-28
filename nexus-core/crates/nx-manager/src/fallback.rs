//! The Manager's fallback model: eligibility for status and the episode's `model_fallbacks` snapshot record.
//!
//! The runtime's ordinary fallback loop does the switching; this only records which model is usable and why not.
//! The fallback is skipped when it equals the primary, its provider is not signed in, the catalog does not list
//! the model, or the Manager's privacy notice for that provider has not been accepted.

use serde_json::{Value, json};

use crate::service::ManagerService;

pub(crate) struct Check {
    pub usable: bool,
    pub reason: String,
}

fn usable(reason: impl Into<String>) -> Check {
    Check { usable: false, reason: reason.into() }
}

/// Whether the cached catalog lists the model; no cache or an empty provider list counts as listed.
fn catalog_lists(provider: &str, model: &str) -> bool {
    let cached = nx_llm::catalog::cache_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok());
    let Some(cached) = cached else { return true };
    let models = nx_llm::catalog::models_for(&cached, provider);
    models.is_empty() || models.iter().any(|m| m.id == model)
}

impl ManagerService {
    pub(crate) fn fallback_check(&self, primary: &str, fallback: &str) -> Check {
        if fallback.is_empty() {
            return usable("no fallback model configured");
        }
        if fallback == primary {
            return usable("same as the primary model");
        }
        let status = match self.consent.status(fallback) {
            Ok(status) => status,
            Err(error) => return usable(format!("consent status is unavailable: {error}")),
        };
        if status.get("required").and_then(Value::as_bool).unwrap_or(true) {
            let provider = status.get("provider").and_then(Value::as_str).unwrap_or("the provider");
            return usable(format!("privacy notice for {provider} is not accepted"));
        }
        let (provider, model) = match nx_llm::hub::split_ref(fallback) {
            Ok(parts) => parts,
            Err(error) => return usable(format!("cannot use {fallback}: {error}")),
        };
        let live = match nx_llm::hub::connected(&[]) {
            Ok(live) => live,
            Err(error) => return usable(format!("sign-in status is unavailable: {error}")),
        };
        if !live.iter().any(|id| id == &provider) {
            return usable(format!("{provider} is not signed in"));
        }
        if !catalog_lists(&provider, &model) {
            return usable(format!("{model} is not available for {provider}"));
        }
        Check { usable: true, reason: String::new() }
    }

    /// The `model_fallbacks` snapshot record, or `None` when no fallback is configured.
    pub(crate) fn fallback_snapshot_record(&self, primary: &str) -> Option<Value> {
        let fallback = self.settings().fallback_model;
        if fallback.is_empty() {
            return None;
        }
        if fallback == primary {
            return Some(json!({"primary": primary, "models": [], "skipped": []}));
        }
        let check = self.fallback_check(primary, &fallback);
        if check.usable {
            Some(json!({"primary": primary, "models": [fallback], "skipped": []}))
        } else {
            Some(json!({"primary": primary, "models": [], "skipped": [fallback]}))
        }
    }

    /// Replace only `model_fallbacks` in an episode's frozen snapshot; the prompt and tools are left as they were.
    pub(crate) fn refresh_fallbacks(&self, session_id: &str, primary: &str) -> nx_store::Result<()> {
        let Some(mut snapshot) = self.store.db().snapshot(session_id)? else { return Ok(()) };
        match self.fallback_snapshot_record(primary) {
            Some(record) => {
                if snapshot.get("model_fallbacks") == Some(&record) {
                    return Ok(());
                }
                snapshot["model_fallbacks"] = record;
            }
            None => {
                if snapshot.get("model_fallbacks").is_none() {
                    return Ok(());
                }
                if let Some(map) = snapshot.as_object_mut() {
                    map.remove("model_fallbacks");
                }
            }
        }
        self.store.db().set_snapshot(session_id, &snapshot)
    }

    /// The usable fallback for `primary`, or `None`.
    pub(crate) fn usable_fallback(&self, primary: &str) -> Option<String> {
        let fallback = self.settings().fallback_model;
        (!fallback.is_empty() && fallback != primary && self.fallback_check(primary, &fallback).usable)
            .then_some(fallback)
    }

    /// `GET /api/manager`'s `fallback` object.
    pub(crate) fn fallback_status(&self, primary: &str) -> Value {
        let model = self.settings().fallback_model;
        if model.is_empty() {
            return json!({"model": "", "usable": false, "reason": "no fallback model configured",
                          "consent": Value::Null});
        }
        let check = self.fallback_check(primary, &model);
        let consent = self.consent.status(&model).unwrap_or(Value::Null);
        json!({"model": model, "usable": check.usable, "reason": check.reason, "consent": consent})
    }
}
