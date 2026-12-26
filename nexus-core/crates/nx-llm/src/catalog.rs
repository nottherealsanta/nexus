//! Model catalog from models.dev, cached locally (`llmhub/catalog.py`).
//!
//! `load()` returns the catalog and where it came from: a fresh download, the cache (younger than `TTL_S`),
//! or a stale cache when the download fails. The download is bounded in size and time. `models_for()` lists
//! one provider's models that can run an agent turn: text output and tool calls, not deprecated, and not a
//! realtime/audio/search variant.
//!
//! Codex has no models.dev entry of its own. It uses the `openai` list filtered to reasoning `gpt-*` models.
//! OpenDesign is not on models.dev either: it lists its models live from `GET /v1/models` when connected, and
//! fills the gaps (prices, effort choices) from the same base model on models.dev.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::anthropic_policy::thinking_policy;
use crate::providers;
use crate::util::{blocking, int_or_zero, obj, py_str, some, truthy};

pub const CATALOG_URL: &str = "https://models.dev/api.json";
pub const TTL_S: f64 = 24.0 * 3600.0;
const MAX_BYTES: usize = 64 * 1024 * 1024;
/// A failed download is remembered for this long, so a turn with many catalog lookups does not retry an
/// unreachable models.dev.
const DOWNLOAD_RETRY_S: u64 = 5 * 60;
const NOT_AGENT_MODELS: [&str; 6] = ["realtime", "audio", "transcribe", "tts", "search-preview", "embedding"];
const OPENDESIGN_MODELS_URL: &str = "https://amr-link.open-design.ai/v1";
/// A listed model set is reused this long (a sign-in, account or catalog change makes a new key).
const DISCOVERY_TTL_S: u64 = 300;
/// Older than this, the cached list is returned at once and refreshed in the background.
const DISCOVERY_REFRESH_S: u64 = 60;
/// An empty answer (usually an unreachable endpoint) is retried sooner.
const DISCOVERY_RETRY_S: u64 = 15;
const OPENDESIGN_EFFORTS: [&str; 4] = ["low", "medium", "high", "max"];
const OPENDESIGN_CATALOG_PREFERENCE: [&str; 3] = ["deepseek", "opencode-go", "opencode"];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelInfo {
    pub provider: String,
    pub id: String,
    pub name: String,
    pub context: Option<i64>,
    pub max_output: Option<i64>,
    pub reasoning: bool,
    pub efforts: Vec<String>,
    /// USD per million tokens, kept as catalog JSON so whole numbers stay integers as Python serializes them.
    pub input_cost: Option<Value>,
    pub output_cost: Option<Value>,
    pub cache_read_cost: Option<Value>,
    pub released: Option<String>,
    /// Prompt sizes where the input price rises (models.dev `cost.tiers`), ascending.
    pub tiers: Vec<i64>,
    /// models.dev `modalities.input` has "image"; unknown models are treated as text-only.
    pub image_input: bool,
}

impl ModelInfo {
    pub fn model_ref(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }

    fn price(value: &Option<Value>) -> Option<f64> {
        value.as_ref().and_then(Value::as_f64)
    }

    pub fn input_cost_f64(&self) -> Option<f64> {
        Self::price(&self.input_cost)
    }

    pub fn output_cost_f64(&self) -> Option<f64> {
        Self::price(&self.output_cost)
    }

    /// The dataclass as a dict, in field order.
    pub fn to_json(&self) -> Value {
        json!({"type": "model_info", "provider": self.provider, "id": self.id, "name": self.name,
               "context": self.context,
               "max_output": self.max_output, "reasoning": self.reasoning, "efforts": self.efforts,
               "input_cost": self.input_cost, "output_cost": self.output_cost,
               "cache_read_cost": self.cache_read_cost, "released": self.released, "tiers": self.tiers,
               "image_input": self.image_input})
    }
}

pub fn cache_path() -> Option<PathBuf> {
    Some(nx_base::paths::home().ok()?.join("cache").join("models.dev.json"))
}

/// The cache file's version; a missing file has its own key so a later one invalidates.
type Identity = (PathBuf, Option<(SystemTime, u64)>);

fn identity(path: &Path) -> Identity {
    let stat = path.metadata().ok().and_then(|m| Some((m.modified().ok()?, m.len())));
    (path.to_owned(), stat)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The parsed cache file. Parsing the multi-MB file takes hundreds of milliseconds, so it is shared;
/// callers treat the returned catalog as read-only.
static PARSED: Mutex<Option<(Identity, Arc<Value>)>> = Mutex::new(None);
/// A recent download failure: cache identity, expiry and error.
static FAILURE: Mutex<Option<(Identity, Instant, String)>> = Mutex::new(None);
/// One download at a time: concurrent lookups wait for the first instead of each starting their own.
static DOWNLOAD: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(Default::default);

fn parsed(key: &Identity) -> Option<Arc<Value>> {
    lock(&PARSED).as_ref().filter(|(k, _)| k == key).map(|(_, v)| v.clone())
}

/// Read (and remember) the cache file. Blocks.
fn read_cache(path: &Path) -> Result<Arc<Value>, String> {
    let key = identity(path);
    if let Some(found) = parsed(&key) {
        return Ok(found);
    }
    let raw = std::fs::read(path).map_err(|e| e.to_string())?;
    let data: Arc<Value> = Arc::new(serde_json::from_slice(&raw).map_err(|e| e.to_string())?);
    *lock(&PARSED) = Some((key, data.clone()));
    Ok(data)
}

/// One model's entry in the cached catalog, if there is one. Blocks on the first read of a changed file.
pub(crate) fn cached_entry(provider: &str, model: &str) -> Option<Value> {
    read_cache(&cache_path()?).ok()?.get(provider)?.get("models")?.get(model).cloned()
}

fn recent_failure(key: &Identity) -> Option<String> {
    let mut failure = lock(&FAILURE);
    match failure.as_ref() {
        Some((failed, deadline, error)) if failed == key && Instant::now() < *deadline => Some(error.clone()),
        // A changed cache or an expiry may try again.
        _ => {
            *failure = None;
            None
        }
    }
}

async fn download(url: &str) -> Result<Value, String> {
    let client = crate::http::client(Duration::from_secs(30), Duration::from_secs(10)).map_err(|e| e.to_string())?;
    let network = |e: reqwest::Error| format!("models.dev: network error: {}", crate::http::error_kind(&e).0);
    let mut response = client.get(url).send().await.map_err(network)?;
    let status = response.status().as_u16();
    if status >= 400 {
        return Err(format!("models.dev: HTTP {status}"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_BYTES {
            return Err("models.dev: catalog exceeds size limit".into());
        }
    }
    // multi-MB: off the runtime
    let data: Value = blocking(move || serde_json::from_slice(&body)).await.map_err(|e| e.to_string())?;
    if !data.is_object() {
        return Err("models.dev: catalog is not an object".into());
    }
    Ok(data)
}

#[derive(Debug)]
pub struct CatalogError(pub String);

impl std::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CatalogError {}

async fn read_off(path: &Path) -> Result<Arc<Value>, String> {
    let path = path.to_owned();
    blocking(move || read_cache(&path)).await
}

async fn fallback(path: &Path, age: Option<f64>, error: String) -> Result<(Arc<Value>, String), CatalogError> {
    let Some(age) = age else {
        return Err(CatalogError(format!("models.dev is unreachable and there is no cache: {error}")));
    };
    let data = read_off(path).await.map_err(CatalogError)?;
    Ok((data, format!("stale cache ({} h old; download failed: {error})", (age / 3600.0) as i64)))
}

fn age_of(path: &Path) -> Option<f64> {
    let modified = path.metadata().ok()?.modified().ok()?;
    Some(modified.elapsed().map_or_else(|e| -e.duration().as_secs_f64(), |d| d.as_secs_f64()))
}

fn from_cache(age: f64) -> String {
    format!("cache ({} min old)", (age / 60.0).floor() as i64)
}

pub async fn load(refresh: bool) -> Result<(Arc<Value>, String), CatalogError> {
    let path = cache_path().ok_or_else(|| CatalogError("the Nexus home is not usable".into()))?;
    load_from(&path, CATALOG_URL, refresh).await
}

/// `load` with the cache file and URL named.
pub async fn load_from(path: &Path, url: &str, refresh: bool) -> Result<(Arc<Value>, String), CatalogError> {
    let mut key = identity(path);
    let mut age = age_of(path);
    if !refresh && age.is_some_and(|a| a < TTL_S) {
        match read_off(path).await {
            Ok(data) => return Ok((data, from_cache(age.unwrap_or_default()))),
            Err(_) => age = None, // corrupt cache: download instead
        }
    }
    if !refresh && let Some(error) = recent_failure(&key) {
        return fallback(path, age, error).await;
    }
    let _guard = DOWNLOAD.lock().await;
    if !refresh {
        // Another task may have refreshed the file while this one waited.
        key = identity(path);
        age = age_of(path);
        if let Some(fresh) = age.filter(|a| *a < TTL_S) {
            match read_off(path).await {
                Ok(data) => return Ok((data, from_cache(fresh))),
                Err(_) => age = None,
            }
        }
        if let Some(error) = recent_failure(&key) {
            return fallback(path, age, error).await;
        }
    }
    let data = match download(url).await {
        Ok(data) => Arc::new(data),
        Err(error) => {
            *lock(&FAILURE) = Some((key, Instant::now() + Duration::from_secs(DOWNLOAD_RETRY_S), error.clone()));
            return fallback(path, age, error).await;
        }
    };
    let (target, saved) = (path.to_owned(), data.clone());
    blocking(move || -> std::io::Result<()> {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temp = target.with_extension("tmp");
        std::fs::write(&temp, nx_base::json::py_dumps(&saved, &Default::default()))?;
        std::fs::rename(&temp, &target)?;
        *lock(&PARSED) = Some((identity(&target), saved));
        Ok(())
    })
    .await
    .map_err(|e| CatalogError(format!("could not save the model catalog: {e}")))?;
    Ok((data, "models.dev (downloaded now)".into()))
}

/// Load the catalog off the turn path; a startup hook may run this as a background task.
pub async fn warm() {
    if let Err(error) = load(false).await {
        tracing::debug!("{error}");
    }
}

fn efforts(entry: &Value) -> Vec<String> {
    let options = entry.get("reasoning_options").and_then(Value::as_array).into_iter().flatten();
    options
        .into_iter()
        .find(|o| o.get("type").is_some_and(|t| t == "effort"))
        .and_then(|o| o.get("values")?.as_array())
        .map(|v| v.iter().map(py_str).collect())
        .unwrap_or_default()
}

/// Prompt sizes where the price rises, from models.dev `cost.tiers`.
fn tiers(entry: &Value) -> Vec<i64> {
    let list = obj(entry, "cost").get("tiers").and_then(Value::as_array).into_iter().flatten();
    let mut out: Vec<i64> =
        list.filter_map(|t| t.get("tier")?.get("size")?.as_i64()).filter(|s| *s > 0).collect();
    out.sort_unstable();
    out.dedup();
    out
}

fn modality(entry: &Value, direction: &str, default: &[&str], wanted: &str) -> bool {
    match some(obj(entry, "modalities"), direction).and_then(Value::as_array) {
        Some(list) => list.iter().any(|m| m == wanted),
        None => default.contains(&wanted),
    }
}

fn scalar(entry: &Value, key: &str) -> Option<String> {
    entry.get(key).filter(|v| !v.is_null()).map(py_str)
}

/// The agent models of one provider. `find_base` resolves an extra account to its provider.
pub fn models_for(catalog: &Value, provider_id: &str) -> Vec<ModelInfo> {
    if provider_id == "claude-code" {
        return models_for(catalog, "claude")
            .into_iter()
            .map(|m| ModelInfo {
                provider: provider_id.into(),
                name: format!("PTY · {}", m.name),
                input_cost: None,
                output_cost: None,
                cache_read_cost: None,
                image_input: false,
                ..m
            })
            .collect();
    }
    if provider_id == "agy" {
        return Vec::new(); // dynamic CLI list, never invented aliases
    }
    let base = if providers::info(provider_id).is_some() {
        provider_id.to_string()
    } else {
        crate::accounts::find_base(provider_id).ok().flatten().unwrap_or_else(|| provider_id.into())
    };
    let Some(info) = providers::info(&base) else { return Vec::new() };
    if base == "mock" {
        return crate::mock::summaries()
            .map(|(name, summary)| ModelInfo {
                provider: "mock".into(),
                id: name.into(),
                name: summary.into(),
                context: Some(200_000),
                max_output: Some(8192),
                reasoning: true,
                efforts: ["low", "medium", "high"].map(String::from).to_vec(),
                input_cost: Some(json!(0.0)),
                output_cost: Some(json!(0.0)),
                cache_read_cost: Some(json!(0.0)),
                ..ModelInfo::default()
            })
            .collect();
    }
    let empty = Map::new();
    let entries = obj(obj(catalog, info.catalog_id), "models").as_object().unwrap_or(&empty);
    let mut out = Vec::new();
    for (model_id, entry) in entries {
        if !entry.is_object()
            || some(entry, "tool_call").is_none()
            || entry["status"] == "deprecated"
            || !modality(entry, "output", &["text"], "text")
            || NOT_AGENT_MODELS.iter().any(|w| model_id.contains(w))
            || (base == "codex" && !(model_id.starts_with("gpt-") && some(entry, "reasoning").is_some()))
        {
            continue;
        }
        let (limit, cost) = (obj(entry, "limit"), obj(entry, "cost"));
        out.push(ModelInfo {
            provider: provider_id.into(),
            id: model_id.clone(),
            name: some(entry, "name").map_or_else(|| model_id.clone(), py_str),
            context: limit["context"].as_i64(),
            max_output: limit["output"].as_i64(),
            reasoning: some(entry, "reasoning").is_some(),
            efforts: if base == "claude" {
                thinking_policy(model_id).efforts.iter().map(|e| (*e).to_string()).collect()
            } else {
                efforts(entry)
            },
            input_cost: cost.get("input").filter(|v| !v.is_null()).cloned(),
            output_cost: cost.get("output").filter(|v| !v.is_null()).cloned(),
            cache_read_cost: cost.get("cache_read").filter(|v| !v.is_null()).cloned(),
            released: scalar(entry, "release_date"),
            tiers: tiers(entry),
            image_input: modality(entry, "input", &[], "image"),
        });
    }
    out.sort_by(|a, b| {
        (b.released.as_deref().unwrap_or(""), &b.id).cmp(&(a.released.as_deref().unwrap_or(""), &a.id))
    });
    out
}

/// The catalog file the answers came from, and the answers.
type Vision = (Option<Identity>, HashMap<String, bool>);

static VISION: LazyLock<Mutex<Vision>> = LazyLock::new(Default::default);

/// Whether the catalog says this model takes images, memoized until the cache file changes.
///
/// Unknown models count as yes: a provider that refuses says so, and silently hiding an image from a model
/// that could read it is worse.
pub async fn image_input(model_ref: &str) -> bool {
    let revision = cache_path().map(|p| identity(&p));
    {
        let mut vision = lock(&VISION);
        if vision.0 != revision {
            *vision = (revision, HashMap::new());
        }
        if let Some(found) = vision.1.get(model_ref) {
            return *found;
        }
    }
    let answer = async {
        let (provider, model) = crate::hub::split_ref(model_ref).ok()?;
        let (data, _) = load(false).await.ok()?;
        models_for(&data, &provider).into_iter().find(|m| m.id == model).map(|m| m.image_input)
    };
    let result = answer.await.unwrap_or(true);
    lock(&VISION).1.insert(model_ref.into(), result);
    result
}

/// OpenDesign ids without deployment suffixes (`-eco`, `-1214` date tags).
fn opendesign_base_ids(model_id: &str) -> Vec<String> {
    let date = Regex::new(r"-[0-9]{4}$").map(|r| r.replace(model_id, "").into_owned()).unwrap_or_default();
    let base = date.strip_suffix("-eco").unwrap_or(&date).to_string();
    let mut out: Vec<String> = Vec::new();
    for candidate in [base, date, model_id.to_string()] {
        if !candidate.is_empty() && !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

fn catalog_rank(entry: &Value) -> [bool; 5] {
    [
        !efforts(entry).is_empty(),
        entry["limit"].is_object(),
        entry["cost"].is_object(),
        some(obj(entry, "modalities"), "input").is_some(),
        some(entry, "tool_call").is_some(),
    ]
}

/// The models.dev entry for an OpenDesign model, matched by its base id.
fn opendesign_entry<'a>(catalog: &'a Value, model_id: &str) -> Option<&'a Value> {
    for candidate in opendesign_base_ids(model_id) {
        let of = |provider: &'a Value| provider.get("models")?.get(&candidate).filter(|e| e.is_object());
        if let Some(entry) = OPENDESIGN_CATALOG_PREFERENCE.iter().find_map(|p| of(catalog.get(p)?)) {
            return Some(entry);
        }
        let best = catalog
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(id, provider)| Some((id, of(provider)?)))
            .max_by_key(|(id, entry)| (catalog_rank(entry), id.as_str()));
        if let Some((_, entry)) = best {
            return Some(entry);
        }
    }
    None
}

fn positive(value: &Value) -> Option<i64> {
    value.as_i64().filter(|v| *v > 0)
}

/// Models the OpenDesign API lists (`GET /v1/models`, OpenAI list format). Context, output limit, image input
/// and reasoning come from the API entry when present, otherwise from the matching models.dev base model
/// (also prices and effort choices, limited to the values the endpoint accepts).
pub async fn discover_opendesign(api_key: &str, base_url: Option<&str>, catalog: &Value) -> Vec<ModelInfo> {
    let base = base_url.filter(|b| !b.is_empty()).unwrap_or(OPENDESIGN_MODELS_URL);
    let fetch = async {
        let client = crate::http::client(Duration::from_secs(5), Duration::from_secs(2)).ok()?;
        let url = format!("{}/models", base.trim_end_matches('/'));
        let response = client.get(url).bearer_auth(api_key).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        serde_json::from_slice::<Value>(&response.bytes().await.ok()?).ok()
    };
    let Some(listing) = fetch.await else { return Vec::new() };
    let mut out = Vec::new();
    for entry in listing.get("data").and_then(Value::as_array).into_iter().flatten() {
        let Some(id) = some(entry, "id").map(py_str) else { continue };
        if id.to_lowercase().contains("embed") {
            continue;
        }
        let found = opendesign_entry(catalog, &id).unwrap_or(&Value::Null);
        let (limit, cost) = (&found["limit"], &found["cost"]);
        let direct = entry["supports_reasoning"].as_bool();
        let reasoning = direct.unwrap_or_else(|| some(found, "reasoning").is_some());
        let mut choices: Vec<String> =
            efforts(found).into_iter().filter(|v| OPENDESIGN_EFFORTS.contains(&v.as_str())).collect();
        if !reasoning || direct == Some(false) {
            choices.clear();
        } else if choices.is_empty() && direct == Some(true) {
            choices = OPENDESIGN_EFFORTS.map(String::from).to_vec();
        }
        let context = positive(&entry["context_length"]).or_else(|| positive(&entry["metadata"]["context_limit"]));
        let max_output = positive(&entry["max_completion_tokens"])
            .or_else(|| positive(&entry["metadata"]["output_budget"]));
        let image_input = match entry["architecture"]["input_modalities"].as_array() {
            Some(inputs) => inputs.iter().any(|i| i == "image"),
            None => modality(found, "input", &[], "image"),
        };
        out.push(ModelInfo {
            provider: "opendesign".into(),
            name: id.clone(),
            id,
            context: context.or_else(|| limit["context"].as_i64()),
            max_output: max_output.or_else(|| limit["output"].as_i64()),
            reasoning,
            efforts: choices,
            input_cost: cost.get("input").filter(|v| !v.is_null()).cloned(),
            output_cost: cost.get("output").filter(|v| !v.is_null()).cloned(),
            cache_read_cost: cost.get("cache_read").filter(|v| !v.is_null()).cloned(),
            released: scalar(found, "release_date"),
            tiers: if truthy(found) { tiers(found) } else { Vec::new() },
            image_input,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

type DiscoveryKey = (String, String, Identity, usize);
type Discovered = HashMap<DiscoveryKey, (Instant, Vec<ModelInfo>)>;
static DISCOVERY: LazyLock<Mutex<Discovered>> = LazyLock::new(Default::default);
/// Keys being listed now.
static INFLIGHT: LazyLock<Mutex<HashSet<DiscoveryKey>>> = LazyLock::new(Default::default);
static DISCOVERED: LazyLock<tokio::sync::Notify> = LazyLock::new(Default::default);

struct Inflight(DiscoveryKey);

impl Drop for Inflight {
    fn drop(&mut self) {
        lock(&INFLIGHT).remove(&self.0);
        DISCOVERED.notify_waiters();
    }
}

/// List in a task of its own (a cancelled waiter does not cancel it), unless one is already running.
fn discover_task(key: &DiscoveryKey, api_key: &str, catalog: &Arc<Value>) {
    if !lock(&INFLIGHT).insert(key.clone()) {
        return;
    }
    let (running, api_key, catalog) = (Inflight(key.clone()), api_key.to_string(), catalog.clone());
    tokio::spawn(async move {
        let found = discover_opendesign(&api_key, None, &catalog).await;
        let mut cache = lock(&DISCOVERY);
        cache.retain(|k, (at, _)| *k == running.0 || at.elapsed().as_secs() < DISCOVERY_TTL_S);
        cache.insert(running.0.clone(), (Instant::now(), found));
    });
}

/// One provider's live model list, cached by credential, catalog file and account. The first listing waits;
/// a cached listing returns at once and refreshes in the background when older than `DISCOVERY_REFRESH_S`.
async fn discover_cached(provider_id: &str, api_key: &str, catalog: &Arc<Value>) -> Vec<ModelInfo> {
    let Some(path) = cache_path() else { return Vec::new() };
    let key = (provider_id.into(), api_key.into(), identity(&path), Arc::as_ptr(catalog) as usize);
    let cached = lock(&DISCOVERY).get(&key).cloned();
    if let Some((at, found)) = cached {
        let age = at.elapsed().as_secs();
        if age < if found.is_empty() { DISCOVERY_RETRY_S } else { DISCOVERY_TTL_S } {
            if age >= DISCOVERY_REFRESH_S {
                discover_task(&key, api_key, catalog);
            }
            return found;
        }
    }
    discover_task(&key, api_key, catalog);
    loop {
        let done = DISCOVERED.notified();
        tokio::pin!(done);
        done.as_mut().enable();
        if !lock(&INFLIGHT).contains(&key) {
            return lock(&DISCOVERY).get(&key).map(|(_, found)| found.clone()).unwrap_or_default();
        }
        done.await;
    }
}

/// `models_for`, plus the providers that list their models themselves. `agy_models` is the external worker's
/// own list.
pub async fn list_models(
    data: &Arc<Value>,
    provider_id: &str,
    agy_models: &[String],
) -> Result<Vec<ModelInfo>, crate::auth::AuthError> {
    if provider_id == "agy" {
        return Ok(agy_models
            .iter()
            .map(|id| ModelInfo {
                provider: "agy".into(),
                id: id.clone(),
                name: format!("ACP · {id}"),
                reasoning: true,
                ..ModelInfo::default()
            })
            .collect());
    }
    if crate::accounts::find_base(provider_id)?.as_deref() == Some("opendesign") {
        let auth = crate::hub::sign_in(provider_id)?;
        let check = auth.clone();
        if !blocking(move || check.logged_in()).await? {
            return Ok(Vec::new());
        }
        let headers = auth.headers().await?;
        let key = crate::http::header(&headers, "authorization").unwrap_or_default();
        let found = discover_cached(provider_id, key.strip_prefix("Bearer ").unwrap_or(key), data).await;
        return Ok(found.into_iter().map(|m| ModelInfo { provider: provider_id.into(), ..m }).collect());
    }
    Ok(models_for(data, provider_id))
}

/// Session token totals and their models.dev cost (USD) from the per-model spend ledger.
///
/// `input` counts every prompt token, `cached` the cache-read part of it, so uncached input is
/// `input - cached`. Output includes reasoning. Prices are the base rates.
pub fn ledger_totals(data: &Value, models: &Map<String, Value>) -> Value {
    let keys = ["input", "cached", "output", "reasoning", "requests"];
    let mut total = [0i64; 5];
    let (mut input, mut cached, mut output) = (0.0, 0.0, 0.0);
    let mut known = true;
    for (model_ref, row) in models {
        for (slot, key) in total.iter_mut().zip(keys) {
            *slot += int_or_zero(row.get(key));
        }
        let info = crate::hub::split_ref(model_ref)
            .ok()
            .and_then(|(provider, model)| models_for(data, &provider).into_iter().find(|m| m.id == model));
        let Some((price_in, price_out, price_read)) = info.and_then(|i| {
            Some((i.input_cost_f64()?, i.output_cost_f64()?, ModelInfo::price(&i.cache_read_cost)))
        })
        else {
            known = false;
            continue;
        };
        let read = int_or_zero(row.get("cached"));
        input += (int_or_zero(row.get("input")) - read).max(0) as f64 * price_in / 1e6;
        cached += read as f64 * price_read.unwrap_or(price_in) / 1e6;
        output += int_or_zero(row.get("output")) as f64 * price_out / 1e6;
    }
    let mut out: Map<String, Value> =
        keys.iter().zip(total).map(|(k, v)| ((*k).to_string(), v.into())).collect();
    let cost = known.then(|| {
        json!({"input": input, "cached": cached, "output": output, "total": input + cached + output})
    });
    out.insert("cost".into(), cost.into());
    out.into()
}
