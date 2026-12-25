//! Joins sign-ins (`auth`) to the provider table (`llmhub/hub.py`), and is the entry point the rest of Core
//! uses. External workers are the caller's: their ids are passed in and their providers made by a closure.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use nx_types::{Provider, ProviderError};

use crate::accounts::{self, Account};
use crate::auth::{AuthError, HeaderSource, SignIn, sign_in_for};
use crate::providers;

/// Signed-in providers, each followed by its signed-in extra accounts, then `external` (the connected
/// external workers). Blocks.
pub fn connected(external: &[String]) -> Result<Vec<String>, AuthError> {
    let mut out = Vec::new();
    for provider in providers::table() {
        let signed = provider.id == "mock"
            || match crate::auth::new_sign_in(provider.id, None) {
                Some(auth) => auth.logged_in()?,
                None => false,
            };
        if signed {
            out.push(provider.id.to_string());
        }
        out.extend(extras(provider.id).into_iter().filter(|a| a.state == "active" && logged_in(&a.id)).map(|a| a.id));
    }
    out.extend_from_slice(external);
    Ok(out)
}

/// The accounts of `base` that were not removed; none while the registry is unreadable.
pub fn extras(base: &str) -> Vec<Account> {
    match accounts::list_accounts(Some(base)) {
        Ok(list) => list.into_iter().filter(|a| a.state != "removed").collect(),
        Err(_) => {
            tracing::warn!("extra accounts unavailable");
            Vec::new()
        }
    }
}

fn logged_in(account_id: &str) -> bool {
    // One unreadable account must not hide the other providers.
    sign_in_for(account_id).and_then(|a| a.logged_in()).unwrap_or_else(|_| {
        tracing::warn!("{account_id}: credentials unreadable");
        false
    })
}

/// `provider/model` → `(provider, model)`. A bare model id means codex; the provider may be an extra account.
pub fn split_ref(model_ref: &str) -> Result<(String, String), AuthError> {
    let Some((provider, model)) = model_ref.split_once('/') else {
        return Ok(("codex".into(), model_ref.into()));
    };
    let provider = if provider == "claude-direct" { "claude" } else { provider };
    if accounts::find_base(provider)?.is_none() {
        return Err(accounts::unknown_provider(provider));
    }
    Ok((provider.into(), model.into()))
}

static SIGN_INS: LazyLock<Mutex<HashMap<String, Arc<dyn SignIn>>>> = LazyLock::new(Mutex::default);

fn sign_ins() -> std::sync::MutexGuard<'static, HashMap<String, Arc<dyn SignIn>>> {
    SIGN_INS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One sign-in object per provider or account per process, so access tokens are reused across turns instead
/// of refreshing (and rotating) every time.
pub fn sign_in(provider_id: &str) -> Result<Arc<dyn SignIn>, AuthError> {
    if let Some(found) = sign_ins().get(provider_id) {
        return Ok(found.clone());
    }
    let made = sign_in_for(provider_id)?;
    Ok(sign_ins().entry(provider_id.into()).or_insert(made).clone())
}

pub fn forget(provider_id: &str) {
    sign_ins().remove(provider_id);
}

pub fn sign_out(provider_id: &str) -> Result<(), AuthError> {
    sign_in(provider_id)?.logout()?;
    forget(provider_id);
    Ok(())
}

/// The provider for a model ref and the bare model id. `external` makes the provider of an external worker.
pub fn provider_for(
    model_ref: &str,
    external: &dyn Fn(&str) -> Option<Arc<dyn Provider>>,
) -> Result<(Arc<dyn Provider>, String), ProviderError> {
    let (provider_id, model) = split_ref(model_ref)?;
    if matches!(provider_id.as_str(), "claude-code" | "agy") {
        let provider = external(&provider_id)
            .ok_or_else(|| ProviderError::new(format!("{provider_id} external workers are not available")))?;
        return Ok((provider, model));
    }
    let base = accounts::base_of(&provider_id)?;
    if accounts::is_removed(&provider_id)? {
        return Err(ProviderError::new(format!(
            "{} was removed; choose another model",
            accounts::label_of(&provider_id)?
        )));
    }
    let auth: Option<Arc<dyn HeaderSource>> =
        if base == "mock" { None } else { Some(Arc::new(Shared(sign_in(&provider_id)?))) };
    Ok((providers::make(&base, auth, Some(&model), Some(&provider_id))?, model))
}

struct Shared(Arc<dyn SignIn>);

#[async_trait::async_trait]
impl HeaderSource for Shared {
    async fn headers(&self) -> Result<crate::http::Headers, AuthError> {
        self.0.headers().await
    }
    fn base_url(&self) -> Option<String> {
        self.0.base_url()
    }
}
