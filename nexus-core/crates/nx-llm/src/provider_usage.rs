//! Usage for every connected provider (`provider_usage.py`).
//!
//! Each signed-in account gets a row: `{id, base, label, source, plan, windows, notes, error}`. Providers
//! that expose plan limits are asked for them concurrently; the rest say so in `notes`. A window is
//! `{label, used_percent, resets_at (epoch seconds or null), period_seconds, kind, detail}` where `kind` is
//! `five_hour`, `weekly`, `monthly` or `other` (per-model side quotas are `other`).
//!
//! Only signed-in providers are asked, each bounded in time and size. A failure is that row's `error` (a
//! short reason, never a credential).

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use jiff::tz::TimeZone;
use jiff::{Timestamp, civil};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use crate::accounts;
use crate::auth::claude::{child_env, cli_path, cli_version, status as claude_status};
use crate::auth::{AuthError, AuthErrorKind, SIGN_IN_IDS, SignIn, sign_in_for};
use crate::claude_usage::{ProbeTimes, interactive_usage, oauth_credentials};
use crate::providers;
use crate::util::{blocking, commas, head, now, py_str, some, title, truthy};

const CODEX_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const CODEX_RESET_CREDITS_URL: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";
const CLAUDE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
/// Claude lists limit resets only for a recent CLI version; used when no installed CLI reports one.
const CLAUDE_CLI_VERSION: &str = "2.1.339";
const MAX_RESET_EXPIRIES: usize = 8;
const COPILOT_URL: &str = "https://api.github.com/copilot_internal/user";
const OPENCODE_URL: &str = "https://opencode.ai/zen/go/v1/usage";
const OPENDESIGN_API_BASE: &str = "https://amr-api.open-design.ai";
pub const OPENDESIGN_NO_CONTROL_NOTE: &str =
    "Sign in with Open Design (Providers → OpenDesign) to see plan limits; an API key alone cannot read them.";
pub const OPENDESIGN_NO_PLAN_NOTE: &str = "No Coding Plan on this workspace.";
const XAI_BILLING_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
const XAI_SETTINGS_URL: &str = "https://cli-chat-proxy.grok.com/v1/settings";
pub const NO_LIMITS_NOTE: &str = "Plan limits are not exposed here; token usage is in the session totals.";
const MAX_BODY: usize = 512 * 1024;
const MAX_WINDOWS: usize = 16;
const FIVE_HOURS: i64 = 18_000;
const WEEK: i64 = 604_800;
const ROW_TIMEOUT: Duration = Duration::from_secs(40);
const CLAUDE_USAGE_TIMEOUT: Duration = Duration::from_secs(30);
const AGY_USAGE_TIMEOUT: Duration = Duration::from_secs(20);
/// The table of the durable snapshot, for the store that implements `UsageStore`.
pub const CREATE_SQL: &str =
    "create table if not exists provider_usage_cache (id integer primary key, snapshot text not null)";
pub const SELECT_SQL: &str = "select snapshot from provider_usage_cache where id = 1";
pub const SAVE_SQL: &str = "insert or replace into provider_usage_cache (id, snapshot) values (1, ?)";

fn dashboard_url(base: &str) -> &'static str {
    match base {
        "codex" => "https://chatgpt.com/settings/usage?tab=overview",
        "claude" => "https://claude.ai/settings/usage",
        "copilot" => "https://github.com/settings/copilot",
        "opencode" => "https://opencode.ai/auth",
        "opendesign" => "https://open-design.ai/cloud",
        _ => "",
    }
}

fn source(base: &str) -> &'static str {
    match base {
        "codex" => "chatgpt.com · wham/usage",
        "claude" => "Claude OAuth · api/oauth/usage",
        "grok" => "cli-chat-proxy.grok.com · v1/billing",
        "copilot" => "api.github.com · copilot_internal/user",
        "opencode" => "opencode.ai · zen/go/v1/usage",
        "opendesign" => "amr-api.open-design.ai · billing/preflight",
        "agy" => "agy · /usage (external worker, off by default)",
        _ => "",
    }
}

/// A short, user-facing reason a provider's usage could not be read.
#[derive(Clone, Debug)]
pub struct UsageError(pub String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

fn usage_error(message: impl Into<String>) -> UsageError {
    UsageError(message.into())
}

fn text(value: &Value, limit: usize) -> String {
    match value {
        Value::Null => String::new(),
        other => head(&py_str(other), limit).to_string(),
    }
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
    .filter(|v| v.is_finite())
}

fn percent(value: f64) -> f64 {
    value.clamp(0.0, 100.0)
}

fn percent_of(value: &Value) -> Option<f64> {
    number(value).map(percent)
}

/// `round(value, places)`.
fn round(value: f64, places: usize) -> f64 {
    format!("{value:.places$}").parse().unwrap_or(value)
}

/// Epoch seconds from seconds, milliseconds or an ISO-8601 string.
fn epoch(value: &Value) -> Option<i64> {
    if let Some(n) = number(value) {
        let n = if n > 1e11 { n / 1000.0 } else { n };
        return (n > 0.0).then_some(n as i64);
    }
    value.as_str().and_then(nx_base::time::parse_iso).map(|t| t as i64)
}

pub fn window_kind(seconds: Option<i64>) -> &'static str {
    match seconds {
        None => "other",
        Some(s) if s as f64 <= FIVE_HOURS as f64 * 1.1 => "five_hour",
        Some(s) if s as f64 <= WEEK as f64 * 1.1 => "weekly",
        Some(s) if s <= 31 * 86_400 => "monthly",
        Some(_) => "other",
    }
}

/// `18000` -> `5-hour`; `604800` -> `Weekly`.
pub fn window_label(seconds: Option<f64>) -> String {
    let Some(value) = seconds.filter(|v| *v > 0.0) else { return "Limit".into() };
    if value == WEEK as f64 {
        "Weekly".into()
    } else if value % 86_400.0 == 0.0 {
        let days = (value / 86_400.0) as i64;
        if days == 1 { "Daily".into() } else { format!("{days}-day") }
    } else if value % 3600.0 == 0.0 {
        format!("{}-hour", (value / 3600.0) as i64)
    } else {
        format!("{}-minute", ((value / 60.0).round_ties_even() as i64).max(1))
    }
}

/// Seconds in the calendar month that ends at `resets_at` (UTC).
pub fn month_before(resets_at: Option<i64>) -> Option<i64> {
    let end = Timestamp::from_second(resets_at?).ok()?.to_zoned(TimeZone::UTC);
    let start = end.checked_sub(jiff::Span::new().months(1)).ok()?;
    Some(end.timestamp().as_second() - start.timestamp().as_second())
}

fn window(
    label: &str,
    used: Option<f64>,
    resets_at: Option<i64>,
    period: Option<i64>,
    kind: Option<&str>,
    detail: &str,
) -> Value {
    let seconds = period.filter(|p| *p > 0);
    let label = head(label, 80);
    json!({"label": if label.is_empty() { "Limit" } else { label }, "used_percent": used, "resets_at": resets_at,
           "period_seconds": seconds, "kind": kind.unwrap_or_else(|| window_kind(seconds)),
           "detail": head(detail, 160)})
}

fn capped(mut windows: Vec<Value>) -> Vec<Value> {
    windows.truncate(MAX_WINDOWS);
    windows
}

fn result(plan: impl Into<String>, windows: Vec<Value>, notes: Vec<String>) -> Value {
    json!({"plan": plan.into(), "windows": capped(windows), "notes": notes})
}

/// The first non-null of these keys.
fn first<'a>(item: &'a Value, keys: &[&str]) -> &'a Value {
    keys.iter().filter_map(|k| item.get(*k)).find(|v| !v.is_null()).unwrap_or(&Value::Null)
}

fn add_windows(windows: &mut Vec<Value>, limits: &Value, prefix: &str, kind: Option<&str>) {
    for key in ["primary_window", "secondary_window"] {
        let item = &limits[key];
        if item.is_object() {
            let seconds = number(&item["limit_window_seconds"]);
            windows.push(window(
                &format!("{prefix}{}", window_label(seconds)),
                percent_of(&item["used_percent"]),
                epoch(&item["reset_at"]),
                seconds.map(|s| s as i64),
                kind,
                "",
            ));
        }
    }
}

pub fn parse_codex(data: &Value) -> Value {
    let mut windows = Vec::new();
    add_windows(&mut windows, &data["rate_limit"], "", None);
    windows.extend(codex_individual_limit(data));
    for item in data["additional_rate_limits"].as_array().into_iter().flatten().take(8) {
        if item.is_object() {
            let name = text(some(item, "limit_name").unwrap_or(&item["metered_feature"]), 60);
            let prefix = if name.is_empty() { name } else { format!("{name} ") };
            // Side quotas never gate the provider.
            add_windows(&mut windows, &item["rate_limit"], &prefix, Some("other"));
        }
    }
    add_windows(&mut windows, &data["code_review_rate_limit"], "Code review ", Some("other"));
    result(title(&text(&data["plan_type"], 40)), windows, Vec::new())
}

pub fn parse_codex_reset_credits(data: &Value, at: Option<f64>) -> Option<Value> {
    let credits = data["credits"].as_array()?;
    let at = at.unwrap_or_else(now);
    let expires: Vec<i64> = credits
        .iter()
        .filter(|item| item["status"] == "available")
        .map(|item| epoch(&item["expires_at"]))
        .filter(|end| end.is_none_or(|end| end as f64 > at))
        .map(|end| end.unwrap_or(0))
        .collect();
    let mut live: Vec<i64> = expires.iter().copied().filter(|e| *e != 0).collect();
    live.sort_unstable();
    Some(json!({"available": expires.len(), "expires_at": live}))
}

pub fn parse_claude_reset_credits(data: &Value, at: Option<f64>) -> Option<Value> {
    if data["eligible"] != true {
        return None;
    }
    let grants = data["grants"].as_array().filter(|g| g.len() <= 200)?;
    let at = at.unwrap_or_else(now);
    let (mut available, mut expires) = (0i64, Vec::new());
    for grant in grants {
        // Claude leaves `paused` out of some grants; the CLI reads that as not paused.
        if !grant.is_object() || !(grant["paused"].is_null() || grant["paused"] == false) {
            continue;
        }
        let Some(left) = grant["resets_left"].as_i64().filter(|l| *l >= 0) else { continue };
        let total = &grant["resets_total"];
        if !total.is_null() && total.as_i64().is_none_or(|t| t < left) {
            continue;
        }
        let (start, end) = (epoch(&grant["starts_at"]), epoch(&grant["ends_at"]));
        if (!grant["starts_at"].is_null() && start.is_none()) || (!grant["ends_at"].is_null() && end.is_none()) {
            continue;
        }
        if left == 0 || start.is_some_and(|s| s as f64 > at) || end.is_some_and(|e| e as f64 <= at) {
            continue;
        }
        if available.saturating_add(left) > 50 {
            return None;
        }
        available += left;
        if let Some(end) = end {
            expires.extend(std::iter::repeat_n(end, (left as usize).min(MAX_RESET_EXPIRIES)));
        }
    }
    expires.sort_unstable();
    expires.truncate(MAX_RESET_EXPIRIES);
    (available > 0).then(|| json!({"available": available, "expires_at": expires}))
}

pub fn codex_individual_limit(data: &Value) -> Option<Value> {
    for parent in [data, &data["rate_limit"], first(data, &["spend_control", "spendControl"])] {
        let item = first(parent, &["individual_limit", "individualLimit"]);
        if !item.is_object() {
            continue;
        }
        let Some(limit) = number(&item["limit"]).filter(|l| *l > 0.0) else { continue };
        let used = number(&item["used"]).filter(|u| *u >= 0.0);
        let value = percent_of(first(item, &["used_percent", "usedPercent"]))
            .or_else(|| percent_of(first(item, &["remaining_percent", "remainingPercent"])).map(|r| 100.0 - r))
            .or_else(|| used.map(|u| percent(u / limit * 100.0)));
        let reset = epoch(first(item, &["reset_at", "resets_at", "resetsAt"]));
        let detail = match used {
            Some(used) => format!("{} of {} credits used", commas(used, 2), commas(limit, 2)),
            None => format!("{} credit limit", commas(limit, 2)),
        };
        return Some(window("Monthly credits", value, reset, month_before(reset), Some("monthly"), &detail));
    }
    None
}

pub fn parse_codex_monthly(data: &Value) -> Result<Option<Value>, UsageError> {
    let cap = &data["effective_monthly_limit"];
    if !cap.is_object() {
        return Err(usage_error("monthly spend controls did not report a limit"));
    }
    let mode = cap.get("enforcement_mode").map(py_str).unwrap_or_default().to_lowercase();
    if matches!(mode.as_str(), "none" | "off" | "disabled" | "no_limit") {
        return Ok(None);
    }
    let limits = json!({"individual_limit": {"limit": cap["limit"], "used": data["current_month_usage"]}});
    codex_individual_limit(&limits)
        .map(Some)
        .ok_or_else(|| usage_error("monthly spend controls reported an unreadable limit"))
}

pub fn parse_copilot(data: &Value) -> Value {
    let snapshots = &data["quota_snapshots"];
    let resets_at = epoch(some(data, "quota_reset_date_utc").unwrap_or(&data["quota_reset_date"]));
    let (mut windows, mut notes) = (Vec::new(), Vec::new());
    let quotas = [("premium_interactions", "Premium requests"), ("chat", "Chat"), ("completions", "Completions")];
    for (key, label) in quotas {
        let item = &snapshots[key];
        if !item.is_object() {
            continue;
        }
        if item["unlimited"] == true {
            notes.push(format!("{label}: unlimited"));
            continue;
        }
        let (entitlement, remaining) = (number(&item["entitlement"]), number(&item["remaining"]));
        let counts = entitlement.filter(|e| *e != 0.0).zip(remaining);
        let left =
            percent_of(&item["percent_remaining"]).or_else(|| counts.map(|(e, r)| percent(r / e * 100.0)));
        let mut detail =
            counts.map(|(e, r)| format!("{} of {} left", commas(r, 0), commas(e, 0))).unwrap_or_default();
        if let Some(over) = number(&item["overage_count"]).filter(|o| *o != 0.0) {
            detail = format!("{detail} · {} over quota", commas(over, 0));
            detail = detail.trim_start_matches([' ', '·']).to_string();
        }
        let used = left.map(|l| round(100.0 - l, 2));
        let label = format!("{label} (monthly)");
        windows.push(window(&label, used, resets_at, month_before(resets_at), Some("monthly"), &detail));
    }
    let credits = number(&snapshots["premium_interactions"]["credits_used"]);
    if data["token_based_billing"] == true
        && let Some(credits) = credits
    {
        notes.push(format!("AI credits used this period: {}", commas(credits, 0)));
    }
    json!({"plan": title(&text(&data["copilot_plan"], 40)), "windows": windows, "notes": notes})
}

pub fn parse_opencode(data: &Value, at: Option<f64>) -> Result<Value, UsageError> {
    let usage = &data["usage"];
    if !usage.is_object() {
        return Err(usage_error("the OpenCode usage response had no usage"));
    }
    let at = at.unwrap_or_else(now);
    let mut windows = Vec::new();
    let kinds =
        [("rolling", "5-hour", "five_hour"), ("weekly", "Weekly", "weekly"), ("monthly", "Monthly", "monthly")];
    for (key, label, kind) in kinds {
        let item = &usage[key];
        if !item.is_object() {
            continue;
        }
        let names = ["usagePercent", "usedPercent", "percentUsed", "percent", "usage_percent", "used_percent"];
        let mut used = percent_of(first(item, &names));
        if used.is_none()
            && let Some(limit) = number(&item["limit"]).filter(|l| *l != 0.0)
        {
            used = Some(percent(number(&item["used"]).unwrap_or(0.0) / limit * 100.0));
        }
        let reset_in = number(first(item, &["resetInSec", "resetInSeconds", "reset_in_sec", "resetsInSec"]));
        let resets_at = match reset_in.filter(|r| *r >= 0.0) {
            Some(reset_in) => Some((at + reset_in) as i64),
            None => epoch(first(item, &["resetAt", "resetsAt", "reset_at", "resets_at"])),
        };
        let period = match key {
            "rolling" => Some(FIVE_HOURS),
            "weekly" => Some(WEEK),
            _ => month_before(resets_at),
        };
        windows.push(window(label, used, resets_at, period, Some(kind), ""));
    }
    if windows.is_empty() {
        return Err(usage_error("the OpenCode usage response had no windows"));
    }
    Ok(json!({"plan": "", "windows": windows, "notes": []}))
}

fn decimal(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(_) | Value::Null => None,
        other => py_str(other).trim().parse::<f64>().ok().filter(|v| v.is_finite()),
    }
}

fn opendesign_kind(seconds: Option<i64>) -> &'static str {
    match seconds {
        Some(FIVE_HOURS) => "five_hour",
        Some(WEEK) => "weekly",
        Some(s) if (28 * 86_400..=31 * 86_400).contains(&s) => "monthly",
        _ => "other",
    }
}

pub fn parse_opendesign(data: &Value) -> Value {
    let plan = &data["codingPlan"];
    if !plan.is_object() {
        return json!({"plan": "", "windows": [], "notes": [OPENDESIGN_NO_PLAN_NOTE]});
    }
    let name = plan["tier"].as_str().map(|t| title(head(t, 40))).unwrap_or_default();
    let mut windows = Vec::new();
    let raw = plan["windows"].as_array().filter(|_| plan["eligible"] != false);
    for item in raw.into_iter().flatten().take(MAX_WINDOWS) {
        let Some(limit) = decimal(&item["limitCredits"]).filter(|l| *l > 0.0) else { continue };
        let used = decimal(&item["usedCredits"]).map(|used| percent(round(used / limit * 100.0, 2)));
        let seconds = number(&item["durationSeconds"]).filter(|d| *d > 0.0).map(|d| d as i64);
        let kind = opendesign_kind(seconds);
        let label = match kind {
            "five_hour" => "5-hour".into(),
            "weekly" => "Weekly".into(),
            "monthly" => "Monthly".into(),
            _ => window_label(seconds.map(|s| s as f64)),
        };
        windows.push(window(&label, used, epoch(&item["resetsAt"]), seconds, Some(kind), ""));
    }
    let notes: Vec<&str> = if windows.is_empty() { vec![OPENDESIGN_NO_PLAN_NOTE] } else { Vec::new() };
    json!({"plan": name, "windows": windows, "notes": notes})
}

fn period_label(seconds: Option<i64>) -> &'static str {
    let Some(days) = seconds.map(|s| s as f64 / 86_400.0) else { return "Credits" };
    if (6.5..=7.5).contains(&days) {
        "Weekly"
    } else if (27.5..=31.5).contains(&days) {
        "Monthly"
    } else {
        "Credits"
    }
}

pub fn parse_xai(data: &Value, plan: &str, at: Option<f64>) -> Result<Value, UsageError> {
    let config = &data["config"];
    if !config.is_object() {
        return Err(usage_error("the xAI billing response had no config"));
    }
    let at = at.unwrap_or_else(now);
    let current = &config["currentPeriod"];
    let end = epoch(&current["end"]);
    // Never mix the current period's end with the billing period's start.
    let start = if end.is_some() { epoch(&current["start"]) } else { epoch(&config["billingPeriodStart"]) };
    let end = end.or_else(|| epoch(&config["billingPeriodEnd"]));
    let period = start.zip(end).filter(|(s, e)| s < e && *s as f64 <= at).map(|(s, e)| e - s);
    let mut used = percent_of(&config["creditUsagePercent"]);
    let mut detail = "";
    if used.is_none() {
        let cap = number(&config["onDemandCap"]["val"]);
        let spent = number(&config["onDemandUsed"]["val"]);
        match (cap, spent) {
            (Some(cap), Some(spent)) if cap != 0.0 => used = Some(percent(spent / cap * 100.0)),
            (None, None) if end.is_some() => {
                used = Some(0.0);
                detail = "xAI omits a zero usage percent";
            }
            _ => {}
        }
    }
    if used.is_none() && end.is_none() {
        return Err(usage_error("the xAI billing response had no usage or period"));
    }
    let windows = vec![window(period_label(period), used, end, period, None, detail)];
    let mut notes = Vec::new();
    if let Some(balance) = config["prepaidBalance"].as_object() {
        let cents = balance.get("val").map_or(Some(0.0), number);
        if let Some(cents) = cents.filter(|c| *c >= 0.0) {
            notes.push(format!("Prepaid credits: ${}", commas(cents / 100.0, 2)));
        }
    }
    let name = [&Value::from(plan), &config["subscriptionTier"], &data["subscriptionTier"]]
        .into_iter()
        .find(|v| truthy(v))
        .map_or_else(|| "SuperGrok".into(), |v| text(v, 40));
    Ok(json!({"plan": name, "windows": windows, "notes": notes}))
}

macro_rules! regex {
    ($name:ident, $pattern:expr) => {
        static $name: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new($pattern).ok());
    };
}

regex!(CLAUDE_USAGE, r"^\s*(?P<label>[A-Za-z][^:\n]{0,79}):\s*(?P<used>[0-9]{1,3}(?:\.[0-9]+)?)%\s+used(?:\s*·\s*(?P<reset>[^\n]{1,120}))?\s*$");
regex!(CLAUDE_RESET, r"(?i)^(?:(?P<month>[A-Z][a-z]{2})\s+(?P<day>[0-9]{1,2})(?:,\s*(?P<year>[0-9]{4}))?\s+at\s+)?(?P<hour>[0-9]{1,2})(?::(?P<minute>[0-9]{2}))?\s*(?P<half>am|pm)\s*\((?P<zone>[A-Za-z0-9_+\-/]{1,64})\)$");
regex!(HEADING, r"(?i)^\s*Current (?:session|week)(?:\s*\([^:\n]+\))?\s*$");
regex!(BLOCK_END, r"(?i)Current (?:session|week)|Usage credits|Usage insights");
regex!(PERCENT_USED, r"([0-9]{1,3}(?:\.[0-9]+)?)%\s+used");
regex!(RESETS, r"[Rr]esets\s+(.+)");
regex!(LABEL, r"(?i)^Current (?:session|week)(?:\s*\([^:]+\))?$");
regex!(SPEND, r"^\s*\$([0-9,]+(?:\.[0-9]+)?)\s*/\s*\$([0-9,]+(?:\.[0-9]+)?)\s+spent(?:\s*·\s*Resets[^\n]*)?\s*$");

fn matches(pattern: &LazyLock<Option<Regex>>, text: &str) -> bool {
    pattern.as_ref().is_some_and(|p| p.is_match(text))
}

fn group(pattern: &LazyLock<Option<Regex>>, text: &str) -> Option<String> {
    Some(pattern.as_ref()?.captures(text)?.get(1)?.as_str().to_string())
}

/// `Current session` -> `5-hour session`; `Current week (Sonnet only)` -> `Weekly (Sonnet only)`.
pub fn claude_label(label: &str) -> String {
    for (prefix, name) in [("current session", "5-hour session"), ("current week", "Weekly")] {
        if label.get(..prefix.len()).is_some_and(|h| h.eq_ignore_ascii_case(prefix)) {
            return format!("{name}{}", &label[prefix.len()..]);
        }
    }
    label.into()
}

/// `Oct 15 at 8:30pm (Asia/Calcutta)` or `12pm (Asia/Calcutta)` -> epoch seconds.
///
/// The CLI omits the year (and the date for a reset later today), so the earliest matching moment no more than
/// a day in the past is chosen.
pub fn claude_reset_at(reset: &str, at: Option<f64>) -> Option<i64> {
    let found = CLAUDE_RESET.as_ref()?.captures(nx_base::compat::py_strip(reset))?;
    let get = |name: &str| found.name(name).map(|m| m.as_str());
    let zone = TimeZone::get(get("zone")?).ok()?;
    let pm = get("half")?.eq_ignore_ascii_case("pm");
    let hour = (get("hour")?.parse::<u32>().ok()? % 12 + if pm { 12 } else { 0 }) as i8;
    let minute: i8 = get("minute").map_or(Ok(0), str::parse).ok()?;
    if minute > 59 {
        return None;
    }
    let at = at.unwrap_or_else(now);
    let local = Timestamp::from_second(at as i64).ok()?.to_zoned(zone.clone());
    let moment = |date: civil::Date| {
        let zoned = date.at(hour, minute, 0, 0).to_zoned(zone.clone()).ok()?;
        Some(zoned.timestamp().as_second())
    };
    let month = get("month");
    let candidates: Vec<i64> = if let Some(month) = month {
        const MONTHS: [&str; 12] =
            ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
        let month = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(month))? as i8 + 1;
        let day: i8 = get("day")?.parse().ok()?;
        let years = match get("year") {
            Some(year) => vec![year.parse().ok()?],
            None => vec![local.year() - 1, local.year(), local.year() + 1],
        };
        years.into_iter().filter_map(|y| moment(civil::Date::new(y, month, day).ok()?)).collect()
    } else {
        let today = local.date();
        [Some(today), today.tomorrow().ok()].into_iter().flatten().filter_map(moment).collect()
    };
    // A dated reset may be slightly stale (a day of slack); a bare time is the next one.
    let floor = if month.is_some() { at - 86_400.0 } else { at };
    candidates.into_iter().filter(|c| *c as f64 >= floor).min()
}

pub fn parse_claude(panel: &str, at: Option<f64>) -> Result<Value, UsageError> {
    let lines: Vec<&str> = panel.lines().take(200).collect();
    let mut normalized = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if !matches(&HEADING, line) {
            normalized.push((*line).to_string());
            continue;
        }
        let following: Vec<&str> =
            lines.iter().skip(index + 1).take(12).take_while(|l| !matches(&BLOCK_END, l)).copied().collect();
        let block = following.iter().map(|l| l.trim()).collect::<Vec<_>>().join(" ");
        if let Some(used) = group(&PERCENT_USED, &block) {
            let reset = following.iter().find_map(|l| group(&RESETS, l.trim()));
            let reset = reset.map(|r| format!(" · resets {}", r.trim())).unwrap_or_default();
            normalized.push(format!("{}: {used}% used{reset}", line.trim()));
        }
    }
    let mut windows = Vec::new();
    for line in &normalized {
        let Some(found) = CLAUDE_USAGE.as_ref().and_then(|p| p.captures(line)) else { continue };
        let name = found.name("label").map_or("", |m| m.as_str()).trim();
        if !matches(&LABEL, name) {
            continue;
        }
        let label = claude_label(name);
        let reset = found.name("reset").map_or("", |m| m.as_str()).trim();
        let reset = reset.strip_prefix("resets ").unwrap_or(reset).trim();
        let lower = label.to_lowercase();
        let period = if lower.starts_with("5-hour") {
            Some(FIVE_HOURS)
        } else {
            lower.starts_with("weekly").then_some(WEEK)
        };
        let kind = if lower.starts_with("5-hour") {
            "five_hour"
        } else if matches!(lower.as_str(), "weekly" | "weekly (all models)") {
            "weekly"
        } else {
            "other"
        };
        let resets_at = claude_reset_at(reset, at);
        let used = found.name("used").and_then(|m| m.as_str().parse().ok()).map(percent);
        let detail = if resets_at.is_some() { "" } else { reset };
        windows.push(window(&label, used, resets_at, period, Some(kind), detail));
        if windows.len() >= MAX_WINDOWS {
            break;
        }
    }
    if let Some(heading) = lines.iter().rposition(|l| l.trim() == "Usage credits") {
        let spend = lines.iter().skip(heading + 1).take(6).find_map(|l| SPEND.as_ref()?.captures(l));
        if let Some(spend) = spend {
            let amount = |i: usize| spend.get(i).and_then(|m| m.as_str().replace(',', "").parse::<f64>().ok());
            if let (Some(used), Some(cap)) = (amount(1), amount(2).filter(|c| *c > 0.0)) {
                let detail = format!("USD {} of {}", commas(used, 2), commas(cap, 2));
                let used = Some(percent(used / cap * 100.0));
                windows.push(window("Spend limit", used, None, None, Some("monthly"), &detail));
            }
        }
    }
    if windows.is_empty() {
        return Err(usage_error("the Claude CLI reported no recognizable subscription usage"));
    }
    Ok(json!({"plan": "", "windows": windows, "notes": []}))
}

pub fn parse_claude_oauth(data: &Value, plan: &str) -> Value {
    let mut windows = Vec::new();
    for (key, item) in data.as_object().into_iter().flatten() {
        let known = key == "five_hour" || key.starts_with("seven_day");
        if !known || !item.is_object() || key == "seven_day_breakdown" {
            continue;
        }
        let used = percent_of(&item["utilization"]);
        if key != "five_hour" && used.is_none() {
            continue;
        }
        let (label, period, kind) = if key == "five_hour" {
            ("5-hour session".to_string(), FIVE_HOURS, "five_hour")
        } else if key == "seven_day" {
            ("Weekly".to_string(), WEEK, "weekly")
        } else {
            let rest = key.strip_prefix("seven_day_").unwrap_or("").replace('_', " ");
            (format!("Weekly ({})", title(&rest)), WEEK, "other")
        };
        windows.push(window(&label, used, epoch(&item["resets_at"]), Some(period), Some(kind), ""));
    }
    let mut notes = Vec::new();
    let extra = &data["extra_usage"];
    if extra["is_enabled"] == true {
        let (cap, used) = (number(&extra["monthly_limit"]), number(&extra["used_credits"]));
        let value = percent_of(&extra["utilization"]).or_else(|| {
            let cap = cap.filter(|c| *c > 0.0)?;
            Some(percent(used.filter(|u| *u >= 0.0)? / cap * 100.0))
        });
        let currency = some(extra, "currency").map_or_else(|| "USD".into(), |c| text(c, 8)).to_uppercase();
        let detail = cap
            .zip(used)
            .map(|(cap, used)| format!("{currency} {} of {}", commas(used / 100.0, 2), commas(cap / 100.0, 2)))
            .unwrap_or_default();
        if cap.is_some_and(|c| c > 0.0) {
            let label = if windows.is_empty() || plan.to_lowercase() == "enterprise" {
                "Spend limit"
            } else {
                "Monthly extra usage"
            };
            windows.push(window(label, value, None, None, Some("monthly"), &detail));
        } else {
            notes.push("Extra usage is enabled; no monthly cap reported.".to_string());
        }
    }
    if windows.is_empty() && notes.is_empty() {
        notes.push("No subscription usage or limit windows reported by Claude.".to_string());
    }
    let mut out = result(title(head(plan, 40)), windows, notes);
    out["reset_credits"] = parse_claude_reset_credits(&data["cedar_ember"], None).into();
    out
}

/// `agy --print /usage --output-format json`: `command.data.groups[].buckets[]` with `remaining_fraction`.
pub fn parse_agy(data: &Value) -> Result<Value, UsageError> {
    let mut windows = Vec::new();
    for group in data["command"]["data"]["groups"].as_array().into_iter().flatten() {
        for bucket in group["buckets"].as_array().into_iter().flatten().filter(|b| b.is_object()) {
            let used = number(&bucket["remaining_fraction"]).map(|r| round((1.0 - r).clamp(0.0, 1.0) * 100.0, 1));
            let period = match bucket["window"].as_str() {
                Some("5h") => Some(FIVE_HOURS),
                Some("weekly") => Some(WEEK),
                _ => None,
            };
            let resets_at = bucket["reset_time"].as_str().and_then(nx_base::time::parse_iso).map(|t| t as i64);
            let label = format!(
                "{} · {}",
                group.get("name").map_or_else(|| "Models".into(), py_str),
                bucket.get("name").map_or_else(|| "Limit".into(), py_str).replace(" Remaining", "")
            );
            let detail = some(bucket, "description").map(py_str).unwrap_or_default();
            windows.push(window(&label, used, resets_at, period, None, &detail));
        }
    }
    if windows.is_empty() {
        return Err(usage_error("Antigravity /usage returned no limit windows"));
    }
    Ok(json!({"plan": "", "windows": capped(windows), "notes": []}))
}

enum Fail {
    Usage(String),
    Auth(AuthError),
    Network,
}

impl From<UsageError> for Fail {
    fn from(error: UsageError) -> Self {
        Self::Usage(error.0)
    }
}

impl From<AuthError> for Fail {
    fn from(error: AuthError) -> Self {
        Self::Auth(error)
    }
}

impl From<reqwest::Error> for Fail {
    fn from(_: reqwest::Error) -> Self {
        Self::Network
    }
}

struct Reply {
    status: u16,
    retry_after: String,
    body: Vec<u8>,
}

async fn send(client: &reqwest::Client, url: &str, headers: &[(&str, &str)]) -> Result<Reply, Fail> {
    let mut request = client.get(crate::util::endpoint(url).as_ref());
    for (key, value) in headers {
        request = request.header(*key, *value);
    }
    let mut response = request.send().await?;
    let status = response.status().as_u16();
    let retry_after =
        response.headers().get("retry-after").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_BODY {
            break;
        }
    }
    Ok(Reply { status, retry_after, body })
}

fn object(reply: &Reply, what: &str) -> Result<Value, UsageError> {
    if reply.body.len() > MAX_BODY {
        return Err(usage_error(format!("the {what} response was too large")));
    }
    let value: Value = serde_json::from_slice(&reply.body)
        .map_err(|_| usage_error(format!("the {what} response was not JSON")))?;
    if !value.is_object() {
        return Err(usage_error(format!("the {what} response had an unexpected shape")));
    }
    Ok(value)
}

async fn get(client: &reqwest::Client, url: &str, headers: &[(&str, &str)]) -> Result<Value, Fail> {
    let reply = send(client, url, headers).await?;
    let status = reply.status;
    if matches!(status, 401 | 403) {
        return Err(Fail::Usage(format!("HTTP {status}: sign in again in Settings")));
    }
    if status != 200 {
        return Err(Fail::Usage(format!("HTTP {status} from the usage endpoint")));
    }
    Ok(object(&reply, "usage")?)
}

fn auth_of(account: &str) -> Result<Arc<dyn SignIn>, AuthError> {
    if SIGN_IN_IDS.contains(&account)
        && let Some(auth) = crate::auth::new_sign_in(account, None)
    {
        return Ok(auth);
    }
    sign_in_for(account)
}

async fn headers_of(account: &str) -> Result<Vec<(String, String)>, Fail> {
    let id = account.to_string();
    let auth = blocking(move || auth_of(&id)).await?;
    Ok(auth.headers().await?)
}

fn borrowed<'a>(headers: &'a [(String, String)], extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).chain(extra.iter().copied()).collect()
}

async fn optional(client: &reqwest::Client, url: &str, headers: &[(&str, &str)], seconds: u64) -> Option<Value> {
    tokio::time::timeout(Duration::from_secs(seconds), get(client, url, headers)).await.ok()?.ok()
}

async fn codex(client: &reqwest::Client, pid: &str) -> Result<Value, Fail> {
    let headers = headers_of(pid).await?;
    let all = borrowed(&headers, &[("accept", "application/json")]);
    let data = get(client, CODEX_URL, &all).await?;
    let mut out = parse_codex(&data);
    out["reset_credits"] = optional(client, CODEX_RESET_CREDITS_URL, &all, 4)
        .await
        .and_then(|d| parse_codex_reset_credits(&d, None))
        .into();
    let account = all.iter().find(|(k, _)| k.eq_ignore_ascii_case("chatgpt-account-id")).map_or("", |(_, v)| *v);
    if account.is_empty() || some(&data, "account_id").is_some_and(|other| other.as_str() != Some(account)) {
        return Ok(out);
    }
    let spend = first(&data, &["spend_control", "spendControl"]);
    if spend.is_object() && codex_individual_limit(&data).is_none() {
        let mut url = reqwest::Url::parse("https://chatgpt.com/backend-api/accounts").map_err(|_| Fail::Network)?;
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.extend([account, "spend-controls", "current-user", "monthly-usage"]);
        }
        let found = optional(client, url.as_str(), &all, 4).await;
        if let Some(Ok(Some(monthly))) = found.map(|d| parse_codex_monthly(&d))
            && let Some(windows) = out["windows"].as_array_mut()
        {
            windows.insert(0, monthly);
            windows.truncate(MAX_WINDOWS);
        }
    }
    Ok(out)
}

async fn copilot(client: &reqwest::Client, pid: &str) -> Result<Value, Fail> {
    let headers = headers_of(pid).await?;
    let authorization = crate::http::header(&headers, "authorization").unwrap_or_default();
    let agent = crate::http::header(&headers, "user-agent").unwrap_or("nexus/0.10");
    let all = [("authorization", authorization), ("accept", "application/json"), ("user-agent", agent)];
    Ok(parse_copilot(&get(client, COPILOT_URL, &all).await?))
}

async fn opencode(client: &reqwest::Client, pid: &str) -> Result<Value, Fail> {
    let headers = headers_of(pid).await?;
    let all = borrowed(&headers, &[("accept", "application/json")]);
    Ok(parse_opencode(&get(client, OPENCODE_URL, &all).await?, None)?)
}

async fn opendesign_get(client: &reqwest::Client, url: &str, key: &str) -> Result<Value, Fail> {
    let bearer = format!("Bearer {key}");
    let headers = [
        ("authorization", bearer.as_str()),
        ("user-agent", "open-design-cli/1.0.0"),
        ("content-type", "application/json"),
        ("accept", "application/json"),
    ];
    let reply = send(client, url, &headers).await?;
    let status = reply.status;
    if matches!(status, 401 | 403) {
        return Err(Fail::Usage(format!(
            "OpenDesign rejected the control key (HTTP {status}); sign in with Open Design again"
        )));
    }
    if status != 200 {
        return Err(Fail::Usage(format!("HTTP {status} from the OpenDesign usage endpoint")));
    }
    Ok(object(&reply, "OpenDesign usage")?)
}

async fn opendesign(client: &reqwest::Client, pid: &str) -> Result<Value, Fail> {
    let id = pid.to_string();
    let key = blocking(move || auth_of(&id).map(|a| a.control_key())).await?;
    let Some(key) = key.filter(|k| !k.is_empty()) else {
        return Ok(json!({"plan": "", "windows": [], "notes": [OPENDESIGN_NO_CONTROL_NOTE]}));
    };
    let base = format!("{OPENDESIGN_API_BASE}/api/v1/workspaces");
    let workspace = opendesign_get(client, &format!("{base}/current"), &key).await?;
    let id = some(&workspace, "workspaceId").or_else(|| some(&workspace, "activeWorkspaceId"));
    let Some(id) = id.and_then(Value::as_str) else {
        return Err(usage_error("the OpenDesign workspace response had no workspace id").into());
    };
    let mut url = reqwest::Url::parse(&base).map_err(|_| Fail::Network)?;
    if let Ok(mut segments) = url.path_segments_mut() {
        segments.extend([id, "billing", "preflight"]);
    }
    Ok(parse_opendesign(&opendesign_get(client, url.as_str(), &key).await?))
}

async fn grok(client: &reqwest::Client, pid: &str) -> Result<Value, Fail> {
    let headers = headers_of(pid).await?;
    let all = borrowed(&headers, &[("accept", "application/json")]);
    let (billing, settings) =
        tokio::join!(get(client, XAI_BILLING_URL, &all), optional(client, XAI_SETTINGS_URL, &all, 3));
    // `SuperGrok`/`SuperGrok Lite`/`SuperGrok Heavy` from settings; empty on any failure.
    let plan = settings.map(|s| text(&s["subscription_tier_display"], 40)).unwrap_or_default();
    Ok(parse_xai(&billing?, &plan, None)?)
}

static CLAUDE_CACHE: LazyLock<Mutex<HashMap<String, Value>>> = LazyLock::new(Default::default);
static CLAUDE_BLOCKED: LazyLock<Mutex<HashMap<String, f64>>> = LazyLock::new(Default::default);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn stale(key: &str) -> Result<Value, Fail> {
    let Some(mut out) = lock(&CLAUDE_CACHE).get(key).cloned() else {
        return Err(Fail::Usage("HTTP 429: Claude usage is rate limited; try again later".into()));
    };
    out["stale"] = true.into();
    if let Some(notes) = out["notes"].as_array_mut() {
        notes.push("Claude usage is stale while the endpoint is rate limited.".into());
    }
    Ok(out)
}

async fn claude_fetch(client: &reqwest::Client, token: &str, plan: &str, pid: &str) -> Result<Value, Fail> {
    let digest: String = Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let key = format!("{pid}:{digest}");
    if lock(&CLAUDE_BLOCKED).get(&key).is_some_and(|until| *until > now()) {
        return stale(&key);
    }
    // Extra accounts never start the CLI, not even for its version.
    let version =
        if pid == "claude" { blocking(|| cli_path().and_then(|p| cli_version(&p))).await } else { None };
    let version = version.unwrap_or_else(|| CLAUDE_CLI_VERSION.into());
    let bearer = format!("Bearer {token}");
    let agent = format!("claude-cli/{version} (external, cli)");
    let mut headers = [
        ("authorization", bearer.as_str()),
        ("accept", "application/json"),
        ("content-type", "application/json"),
        ("anthropic-beta", "oauth-2025-04-20"),
        ("user-agent", agent.as_str()),
    ];
    let mut reply = send(client, &format!("{CLAUDE_URL}?cedar_ember=1"), &headers).await?;
    let plain =
        reply.status == 400 || (reply.status == 403 && !reply.body.windows(12).any(|w| w == b"user:profile"));
    if plain {
        headers[4].1 = "claude-code/2.1.0";
        reply = send(client, CLAUDE_URL, &headers).await?;
    }
    if reply.status == 429 {
        let at = now();
        let until = reply
            .retry_after
            .parse::<f64>()
            .ok()
            .map(|s| at + s)
            .or_else(|| crate::http::http_date(&reply.retry_after))
            .filter(|u| u.is_finite() && *u > at)
            .unwrap_or(at + 300.0);
        lock(&CLAUDE_BLOCKED).insert(key.clone(), until);
        return stale(&key);
    }
    if reply.status != 200 {
        return Err(Fail::Usage(format!("HTTP {} from the usage endpoint", reply.status)));
    }
    let mut out = parse_claude_oauth(&object(&reply, "usage")?, plan);
    if plain {
        out["reset_credits"] = Value::Null;
    }
    lock(&CLAUDE_BLOCKED).remove(&key);
    lock(&CLAUDE_CACHE).insert(key, out.clone());
    Ok(out)
}

async fn claude(client: &reqwest::Client, pid: &str) -> Result<Value, Fail> {
    let id = pid.to_string();
    let auth = blocking(move || auth_of(&id)).await?;
    if pid != "claude" {
        // Never the CLI: its profile and /usage belong to the first account.
        let headers = auth.headers().await?;
        let value = crate::http::header(&headers, "authorization").unwrap_or_default();
        return claude_fetch(client, value.strip_prefix("Bearer ").unwrap_or(value), "", pid).await;
    }
    let expired = || Fail::Usage("Claude OAuth credentials expired; sign in again with Claude Code".into());
    let token = blocking(move || auth.claude_token()).await.map_err(|_| expired())?;
    if let Some(token) = token {
        return claude_fetch(client, &token, "", pid).await;
    }
    claude_cli(client).await
}

async fn claude_cli(client: &reqwest::Client) -> Result<Value, Fail> {
    let Some(executable) = cli_path() else { return Err(Fail::Usage("Claude Code is not installed".into())) };
    let status = blocking(claude_status).await;
    let plan = status.as_ref().and_then(|s| s["subscriptionType"].as_str()).unwrap_or_default().to_string();
    let env = child_env();
    let probe = env.clone();
    let credential = blocking(move || oauth_credentials(&probe))
        .await
        .map_err(|_| Fail::Usage("Claude OAuth credentials expired; sign in again with Claude Code".into()))?;
    if let Some((token, credential_plan)) = credential {
        let plan = if plan.is_empty() { &credential_plan } else { &plan };
        match claude_fetch(client, &token, plan, "claude").await {
            Err(Fail::Usage(m)) if m.starts_with("HTTP 401") || m.starts_with("HTTP 403") => {}
            other => return other,
        }
    }
    let Some(panel) = interactive_usage(&executable, &env, CLAUDE_USAGE_TIMEOUT, ProbeTimes::default()).await
    else {
        return Err(Fail::Usage(
            "Claude CLI usage unavailable; open `claude` and run /usage to check sign-in or setup".into(),
        ));
    };
    let mut out = parse_claude(&panel, None)?;
    out["plan"] = title(head(&plan, 40)).into();
    Ok(out)
}

/// The Antigravity CLI and the environment its worker runs with; passed in only while it is enabled and found.
#[derive(Clone, Debug)]
pub struct Agy {
    pub executable: PathBuf,
    pub env: Vec<(String, String)>,
}

/// External-worker usage from the CLI's own `/usage` command; no model turn, no credential read.
async fn agy_usage(agy: &Agy) -> Result<Value, Fail> {
    let mut child = tokio::process::Command::new(&agy.executable)
        .args(["--print", "/usage", "--output-format", "json"])
        .env_clear()
        .envs(agy.env.iter().map(|(k, v)| (k, v)))
        .current_dir("/tmp")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| Fail::Network)?;
    let stdout = child.stdout.take().ok_or(Fail::Network)?;
    let mut raw = Vec::new();
    let read = tokio::time::timeout(AGY_USAGE_TIMEOUT, stdout.take(MAX_BODY as u64).read_to_end(&mut raw)).await;
    let _ = child.start_kill();
    let _ = child.wait().await;
    match read {
        Err(_) => return Err(Fail::Usage("Antigravity /usage timed out; run `agy` and check sign-in".into())),
        Ok(Err(_)) => return Err(Fail::Network),
        Ok(Ok(_)) => {}
    }
    let data: Value = serde_json::from_slice(&raw)
        .map_err(|_| Fail::Usage("Antigravity /usage was not readable; run `agy` and check sign-in".into()))?;
    Ok(parse_agy(&data)?)
}

fn signed_in(account: &str) -> bool {
    // An unreadable credential store means "not connected" here.
    auth_of(account).and_then(|a| a.logged_in()).unwrap_or(false)
}

fn extra_accounts(base: &str) -> Vec<String> {
    // First accounts need no registry; doctor reports the broken file.
    let list = accounts::list_accounts(Some(base)).unwrap_or_default();
    list.into_iter().filter(|a| a.state == "active").map(|a| a.id).collect()
}

/// Every signed-in account, in the provider table's order, extra accounts after their provider. Blocks.
pub fn connected_providers(agy: bool) -> Vec<String> {
    let mut out = Vec::new();
    for provider in providers::table().iter().filter(|p| SIGN_IN_IDS.contains(&p.id)) {
        let all = std::iter::once(provider.id.to_string()).chain(extra_accounts(provider.id));
        out.extend(all.filter(|a| signed_in(a)));
    }
    if agy {
        out.push("agy".into());
    }
    out
}

fn label_of(id: &str) -> (String, String) {
    let fixed = providers::info(id).filter(|p| p.id != "mock").map(|p| p.label);
    match fixed.or_else(|| (id == "agy").then_some("ACP · Antigravity")) {
        Some(label) => (id.to_string(), label.to_string()),
        None => (
            accounts::base_of(id).unwrap_or_else(|_| id.to_string()),
            accounts::label_of(id).unwrap_or_else(|_| id.to_string()),
        ),
    }
}

async fn row(provider: String, client: reqwest::Client, agy: Option<Agy>) -> Value {
    let id = provider.clone();
    let (base, label) = blocking(move || label_of(&id)).await;
    let mut row = json!({"id": provider, "base": base, "label": label, "source": source(&base), "plan": "",
                         "windows": [], "notes": [], "error": null, "dashboard_url": dashboard_url(&base),
                         "reset_credits": null});
    let fetch = async {
        let pid = provider.as_str();
        Ok::<_, Fail>(Some(match base.as_str() {
            "codex" => codex(&client, pid).await?,
            "claude" => claude(&client, pid).await?,
            "grok" => grok(&client, pid).await?,
            "copilot" => copilot(&client, pid).await?,
            "opencode" => opencode(&client, pid).await?,
            "opendesign" => opendesign(&client, pid).await?,
            "agy" => match &agy {
                Some(agy) => agy_usage(agy).await?,
                None => return Err(Fail::Usage("Antigravity CLI is not installed".into())),
            },
            _ => return Ok(None),
        }))
    };
    let error = match tokio::time::timeout(ROW_TIMEOUT, fetch).await {
        Ok(Ok(Some(Value::Object(found)))) => {
            if let Value::Object(row) = &mut row {
                row.extend(found);
            }
            None
        }
        Ok(Ok(_)) => {
            row["notes"] = json!([NO_LIMITS_NOTE]);
            None
        }
        Ok(Err(Fail::Usage(message))) => Some(message),
        Ok(Err(Fail::Auth(e))) if e.kind == AuthErrorKind::Auth => Some(head(&e.message, 120).to_string()),
        Ok(Err(Fail::Network)) => Some("could not reach the provider".into()),
        // A row never leaks a traceback or a credential.
        Ok(Err(Fail::Auth(_))) => Some("could not read usage".into()),
        Err(_) => Some("timed out".into()),
    };
    if let Some(error) = error {
        row["error"] = error.into();
    }
    row
}

/// One row per connected provider; limit windows where the provider reports them.
pub async fn providers_usage(agy: Option<Agy>) -> Result<Value, UsageError> {
    let has_agy = agy.is_some();
    let wanted = blocking(move || connected_providers(has_agy)).await;
    let fifteen = Duration::from_secs(15);
    let client = blocking(move || crate::http::client(fifteen, fifteen))
        .await
        .map_err(|_| usage_error("could not create an HTTP client"))?;
    let rows = futures::future::join_all(wanted.into_iter().map(|p| row(p, client.clone(), agy.clone()))).await;
    Ok(json!({"fetched": now(), "providers": rows}))
}

/// A saved row as it applies now, from local files only; `None` when its account is gone. It must not start
/// the CLI or a Keychain lookup.
fn current_row(row: &Value) -> Option<Value> {
    let (account, base) = (row["id"].as_str(), row["base"].as_str());
    let (Some(account), Some(base)) = (account, base.filter(|b| SIGN_IN_IDS.contains(b))) else {
        return Some(row.clone()); // agy, or a row saved before rows named their base
    };
    if account != base {
        let record = accounts::get(account).ok().flatten()?;
        if record.state != "active" || !signed_in(account) {
            return None;
        }
        let mut row = row.as_object().cloned().unwrap_or_else(Map::new);
        row.insert("label".into(), record.label.into());
        return Some(row.into());
    }
    let present = if base == "claude" {
        // `logged_in()` asks the Keychain for a CLI profile; a disconnect removes the stored entry.
        auth_of(account).and_then(|a| a.has_entry()).unwrap_or(false)
    } else {
        signed_in(account)
    };
    present.then(|| row.clone())
}

/// Where the snapshot lives: the Core's SQLite database (`CREATE_SQL`, `SELECT_SQL`, `SAVE_SQL`).
#[async_trait]
pub trait UsageStore: Send + Sync {
    /// Create the table and return the saved snapshot. Blocks.
    fn load(&self) -> Option<String>;
    async fn save(&self, snapshot: String) -> Result<(), UsageError>;
}

/// One durable snapshot shared by clients and the daemon's periodic refresh.
pub struct UsageCache {
    store: Arc<dyn UsageStore>,
    /// Minutes.
    interval: Box<dyn Fn() -> u64 + Send + Sync>,
    agy: Box<dyn Fn() -> Option<Agy> + Send + Sync>,
    value: Mutex<(u64, Value)>,
    refreshing: tokio::sync::Mutex<()>,
}

impl UsageCache {
    pub fn new(
        store: Arc<dyn UsageStore>,
        interval: Box<dyn Fn() -> u64 + Send + Sync>,
        agy: Box<dyn Fn() -> Option<Agy> + Send + Sync>,
    ) -> Self {
        let value = store
            .load()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({"fetched": null, "providers": []}));
        Self { store, interval, agy, value: Mutex::new((0, value)), refreshing: Default::default() }
    }

    /// The saved numbers for the accounts that are still signed in, under their current names. Blocks.
    pub fn snapshot(&self) -> Value {
        let mut value = lock(&self.value).1.clone();
        let rows: Vec<Value> =
            value["providers"].as_array().into_iter().flatten().filter_map(current_row).collect();
        value["providers"] = rows.into();
        value
    }

    pub async fn refresh(self: &Arc<Self>) -> Result<Value, UsageError> {
        let seen = lock(&self.value).0;
        let _guard = self.refreshing.lock().await;
        if lock(&self.value).0 == seen {
            let value = providers_usage((self.agy)()).await?;
            self.store.save(nx_base::json::py_dumps(&value, &Default::default())).await?;
            *lock(&self.value) = (seen + 1, value);
        }
        let cache = self.clone();
        Ok(blocking(move || cache.snapshot()).await)
    }

    pub async fn run(self: Arc<Self>) {
        loop {
            let fetched = lock(&self.value).1["fetched"].as_f64().unwrap_or(0.0);
            if now() >= fetched + ((self.interval)() * 60) as f64 && self.refresh().await.is_err() {
                // Retain the last snapshot and retry later.
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}
