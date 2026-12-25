//! `web_search`: results from the local SearXNG service.
//!
//! The endpoint is `[web] search_url`. Core starts the local service when it runs; when it still cannot be reached
//! the error says why. Results are untrusted data, fenced like `web_fetch` content, and result links are never
//! fetched here. Only JSON is read.

use std::time::Duration;

use nx_types::{MAX_OUTPUT_CHARS, ToolError, ToolOutput};
use serde_json::Value;

use crate::web_fetch::{flatten, split_url};
use crate::{Settings, py, searchservice};

const BEGIN: &str = "<<< BEGIN UNTRUSTED SEARCH RESULTS >>>";
const END: &str = "<<< END UNTRUSTED SEARCH RESULTS >>>";
const MAX_QUERY: usize = 1000;
const MAX_RESULTS: i64 = 10;
const MAX_PAGE: i64 = 2;
const MAX_RESPONSE_BYTES: usize = 512_000;
const TIMEOUT: Duration = Duration::from_secs(15);

fn truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false)) && value.as_str() != Some("") && value.as_f64() != Some(0.0)
}

fn line(value: &Value, limit: usize) -> String {
    let raw = match value {
        v if !truthy(v) => String::new(),
        Value::String(s) => s.clone(),
        v => py::repr(v),
    };
    let text = flatten(&htmlize::unescape(raw.as_str()))
        .replace(BEGIN, "‹‹‹ BEGIN UNTRUSTED SEARCH RESULTS ›››")
        .replace(END, "‹‹‹ END UNTRUSTED SEARCH RESULTS ›››");
    py::head(&text, limit).to_owned()
}

/// An http(s) URL with a host, no credentials and no white space, without its fragment.
pub(crate) fn safe_url(value: &Value) -> Option<String> {
    let url = nx_base::compat::py_strip(value.as_str()?);
    if url.chars().any(|c| (c as u32) < 33 || c == '\x7f') {
        return None;
    }
    let (scheme, netloc, path, query) = split_url(url);
    if !matches!(scheme.as_str(), "http" | "https") || netloc.contains('@') {
        return None;
    }
    let port = match netloc.rfind(']') {
        Some(close) => netloc[close + 1..].strip_prefix(':'),
        None => netloc.split_once(':').map(|p| p.1),
    };
    let host = port.map_or(netloc, |p| &netloc[..netloc.len() - p.len() - 1]);
    if host.is_empty() || port.is_some_and(|p| !p.is_empty() && p.parse::<u16>().is_err()) {
        return None;
    }
    let query = if query.is_empty() { String::new() } else { format!("?{query}") };
    Some(format!("{scheme}://{netloc}{path}{query}"))
}

struct Hit {
    title: String,
    url: String,
    snippet: String,
    source: String,
    date: String,
}

fn normalize(items: &[Value], limit: usize) -> Vec<Hit> {
    let mut results: Vec<Hit> = Vec::new();
    for item in items.iter().filter(|i| i.is_object()) {
        let title = line(&item["title"], 500);
        let Some(url) = safe_url(&item["url"]) else { continue };
        if title.is_empty() || results.iter().any(|r| r.url == url) {
            continue;
        }
        let engines = if truthy(&item["engines"]) && item["engines"].as_array().is_none_or(|a| !a.is_empty()) {
            &item["engines"]
        } else {
            &item["engine"]
        };
        let source = match engines.as_array() {
            Some(list) => list.iter().take(20).map(|e| line(e, 100)).collect::<Vec<_>>().join(", "),
            None => line(engines, 200),
        };
        results.push(Hit {
            title,
            url,
            snippet: line(&item["content"], 1200),
            source: py::head(&source, 200).to_owned(),
            date: line(&item["publishedDate"], 64),
        });
        if results.len() >= limit {
            break;
        }
    }
    results
}

fn render(results: &[Hit], query: &str, provider: &str) -> String {
    let mut lines = vec![
        format!("Search query: {}", line(&Value::from(query), MAX_QUERY)),
        format!("Provider: {provider}"),
        String::new(),
        BEGIN.to_owned(),
    ];
    if results.is_empty() {
        lines.push("Results: 0 (a valid search with no matching results)".into());
    } else {
        lines.push(format!("Results: {}", results.len()));
        let or = |s: &str| if s.is_empty() { "not provided".to_owned() } else { s.to_owned() };
        for (index, result) in results.iter().enumerate() {
            lines.push(format!("{}. {}", index + 1, result.title));
            lines.push(format!("   URL: {}", result.url));
            lines.push(format!("   Snippet: {}", result.snippet));
            lines.push(format!("   Source: {}", or(&result.source)));
            lines.push(format!("   Date: {}", or(&result.date)));
        }
    }
    let mut out = lines.join("\n");
    let room = MAX_OUTPUT_CHARS - END.len() - 100;
    if py::len(&out) > room {
        out = format!("{}\n[results clipped]", py::head(&out, room));
    }
    format!("{out}\n{END}")
}

async fn get(url: &str, query: &str, page: i64) -> Result<Vec<u8>, ToolError> {
    let fail = |e: reqwest::Error| {
        ToolError::new(if e.is_timeout() {
            "web_search: the search service timed out"
        } else if e.is_decode() || e.is_builder() {
            "web_search: bad response (HTTPError)"
        } else {
            "web_search: connection failed (NetworkError)"
        })
    };
    let client = searchservice::client(TIMEOUT).map_err(fail)?;
    let mut parsed = reqwest::Url::parse(url).map_err(|_| ToolError::new("web_search: bad response (InvalidURL)"))?;
    parsed
        .query_pairs_mut()
        .clear()
        .append_pair("q", query)
        .append_pair("pageno", &page.to_string())
        .append_pair("format", "json")
        .append_pair("categories", "general")
        .append_pair("language", "en");
    let response = client.get(parsed).header("Accept-Encoding", "identity").send().await;
    let mut response = match response {
        Err(e) if e.is_connect() && !e.is_timeout() => return Err(not_running(url).await),
        other => other.map_err(fail)?,
    };
    match response.status().as_u16() {
        429 => Err(ToolError::new("web_search: the search service is rate limited (HTTP 429); try again later")),
        403 => Err(ToolError::new(
            "web_search: the search service refused JSON output (HTTP 403); enable the `json` format in the \
             searched service's settings.yml",
        )),
        200 => {
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(fail)? {
                body.extend_from_slice(&chunk);
                if body.len() > MAX_RESPONSE_BYTES {
                    return Err(ToolError::new("web_search: the search response was too large"));
                }
            }
            Ok(body)
        }
        status => Err(ToolError(format!("web_search: the search service returned HTTP {status}"))),
    }
}

async fn not_running(url: &str) -> ToolError {
    let found = searchservice::service().status(url).await;
    let detail = found["detail"].as_str().filter(|d| !d.is_empty());
    let why = if !searchservice::is_local(url) {
        format!("the configured search server at {url} is not reachable")
    } else if found["state"] == "starting" {
        format!("the search service is still starting ({})", detail.unwrap_or("starting"))
    } else {
        detail.unwrap_or("the local search service is not answering").to_owned()
    };
    ToolError(format!(
        "web_search: search could not be started: {why}. Do not start it yourself or retry; use web_fetch on a URL \
         you know, or tell the user. (The user can retry in Settings › Tools, with `nexus search start`, or set \
         [web] search_url.)"
    ))
}

pub async fn run(args: Value, settings: &dyn Settings) -> Result<ToolOutput, ToolError> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(nx_base::compat::py_strip)
        .filter(|q| !q.is_empty())
        .ok_or_else(|| ToolError::new("query must be non-empty text"))?;
    let length = py::len(query);
    if length > MAX_QUERY {
        return Err(ToolError(format!("query is too long ({length} characters; limit {MAX_QUERY})")));
    }
    let bounded = |name: &str, default: i64, max: i64| match args.get(name) {
        None => Ok(default),
        Some(v) => v
            .as_i64()
            .filter(|v| (1..=max).contains(v))
            .ok_or_else(|| ToolError(format!("{name} must be in [1, {max}]"))),
    };
    let limit = bounded("limit", MAX_RESULTS, MAX_RESULTS)?;
    let page = bounded("page", 1, MAX_PAGE)?;
    let url = settings.web_search_url();
    let body = get(&url, query, page).await?;
    let payload: Option<Value> = serde_json::from_slice(&body).ok();
    let results = payload
        .as_ref()
        .and_then(|p| p["results"].as_array())
        .ok_or_else(|| ToolError::new("web_search: the search service returned something that is not SearXNG JSON"))?;
    Ok(render(&normalize(results, limit as usize), query, &url).into())
}
