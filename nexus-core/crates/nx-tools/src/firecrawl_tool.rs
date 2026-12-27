//! `firecrawl`: scrape, map and crawl through the local Firecrawl, fenced as untrusted data.
//!
//! Three actions and nothing else of Firecrawl. Targets are public addresses only: the URL is checked for shape
//! here, and the server refuses loopback, private and link-local addresses itself, after DNS and at every redirect.

use std::time::Duration;

use nx_types::{MAX_OUTPUT_CHARS, ToolError, ToolOutput};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::firecrawl::{self, Server};
use crate::py;
use crate::web_fetch::{BEGIN, END, defuse, display_url, fenced_page, integer, single_line};
use crate::web_search::safe_url;

const MAX_WINDOW: i64 = 100_000;
const MAP_DEFAULT: i64 = 200;
const MAP_MAX: i64 = 2000;
const CRAWL_DEFAULT: i64 = 10;
const CRAWL_MAX: i64 = 50;
const MAX_DEPTH: i64 = 10;
const MAX_PATTERNS: usize = 20;
const SCRAPE_TIMEOUT: Duration = Duration::from_secs(60);
const MAP_TIMEOUT: Duration = Duration::from_secs(60);
const CRAWL_TIMEOUT: Duration = Duration::from_secs(150);
const POLL: Duration = Duration::from_secs(1);
const MIN_PAGE_CHARS: usize = 800;

/// Python's `str(value or "")`.
fn text(value: &Value) -> String {
    match value {
        Value::Null | Value::Bool(false) => String::new(),
        Value::String(s) => s.clone(),
        v => py::repr(v),
    }
}

fn fail(payload: &Value, status: u16) -> ToolError {
    if text(&payload["code"]) == "BLOCKED_TARGET" {
        return ToolError::new(
            "firecrawl: only public internet addresses can be read; localhost, private networks and link-local \
             addresses are refused",
        );
    }
    let mut message = text(&payload["error"]);
    if message.is_empty() {
        message = format!("HTTP {status}");
    }
    ToolError(format!("firecrawl: {}", single_line(&message, 400)))
}

fn url(args: &Value) -> Result<String, ToolError> {
    let url = args
        .get("url")
        .and_then(Value::as_str)
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| ToolError::new("url must be a non-empty absolute http(s) URL"))?;
    nx_base::net::check_url(url).map_err(|e| ToolError(format!("firecrawl: {}", e.0)))?;
    Ok(url.trim().to_owned())
}

/// An integer in `[low, high]`; `None` when absent with no default, or null.
fn int(args: &Value, name: &str, default: Option<i64>, low: i64, high: i64) -> Result<Option<i64>, ToolError> {
    let value = if args.get(name).is_none() { Some(default) } else { integer(args, name) };
    value
        .filter(|v| v.is_none_or(|v| (low..=high).contains(&v)))
        .ok_or_else(|| ToolError(format!("{name} must be an integer in [{low}, {high}]")))
}

fn boolean(args: &Value, name: &str) -> Result<bool, ToolError> {
    match args.get(name) {
        None => Ok(false),
        Some(v) => v.as_bool().ok_or_else(|| ToolError(format!("{name} must be true or false"))),
    }
}

fn patterns(args: &Value, name: &str) -> Result<Vec<String>, ToolError> {
    let bad =
        || ToolError(format!("{name} must be a list of at most {MAX_PATTERNS} regular expressions (path patterns)"));
    let Some(value) = args.get(name) else { return Ok(Vec::new()) };
    let list = value.as_array().filter(|l| l.len() <= MAX_PATTERNS).ok_or_else(bad)?;
    let items: Vec<String> = list
        .iter()
        .map(|i| i.as_str().filter(|s| !s.is_empty() && py::len(s) <= 200).map(str::to_owned).ok_or_else(bad))
        .collect::<Result<_, _>>()?;
    for item in &items {
        if fancy_regex::Regex::new(item).is_err() {
            return Err(ToolError(format!("{name}: `{}` is not a valid regular expression", single_line(item, 80))));
        }
    }
    Ok(items)
}

/// A URL for the header or a list, without credentials, query or fragment.
fn link(value: &Value) -> String {
    safe_url(value).map_or_else(|| "[not a web address]".into(), |s| display_url(&s))
}

fn first_link<'a>(values: &[&'a Value]) -> Option<&'a Value> {
    values.iter().copied().find(|v| !text(v).is_empty())
}

async fn scrape(server: &Server, args: &Value) -> Result<String, ToolError> {
    let url = url(args)?;
    let offset = int(args, "offset", Some(1), 1, 1_000_000_000)?;
    let limit = int(args, "limit", None, 1, MAX_WINDOW)?;
    let full = boolean(args, "full_page")?;
    let body = json!({"url": url, "formats": ["markdown"], "onlyMainContent": !full,
                      "timeout": (SCRAPE_TIMEOUT.as_secs() - 10) * 1000});
    let (status, payload) = server.request("POST", "/v2/scrape", Some(&body), SCRAPE_TIMEOUT).await?;
    if status >= 400 || payload["success"] != true {
        return Err(fail(&payload, status));
    }
    let data = &payload["data"];
    if !data.is_object() {
        return Err(ToolError::new("firecrawl: the result had no page in it"));
    }
    let meta = &data["metadata"];
    let code = meta["statusCode"].as_i64();
    if let Some(code) = code.filter(|c| *c >= 400) {
        return Err(ToolError(format!("firecrawl: the server returned HTTP {code}")));
    }
    let source = json!(url);
    let target = first_link(&[&meta["url"], &meta["sourceURL"]]).unwrap_or(&source);
    let content_type = Some(text(&meta["contentType"])).filter(|t| !t.is_empty()).unwrap_or("unspecified".into());
    let mut header = vec![
        format!("Source: {}", display_url(&url)),
        format!("Final URL: {}", link(target)),
        format!("HTTP status: {}", code.map_or_else(|| "unknown".into(), |c| c.to_string())),
        format!("Content-Type: {}", single_line(&content_type, 500)),
    ];
    for (value, label, limit) in
        [(&meta["title"], "Title", 500), (&meta["engine"], "Engine", 60), (&data["warning"], "Warning", 400)]
    {
        let value = text(value);
        if !value.is_empty() {
            header.push(format!("{label}: {}", single_line(&value, limit)));
        }
    }
    let markdown = data["markdown"].as_str().unwrap_or_default();
    fenced_page("firecrawl", &header, markdown, offset.unwrap_or(1) as usize, limit.map(|l| l as usize), &[])
}

async fn map(server: &Server, args: &Value) -> Result<String, ToolError> {
    let url = url(args)?;
    let limit = int(args, "limit", Some(MAP_DEFAULT), 1, MAP_MAX)?.unwrap_or(MAP_DEFAULT);
    let search = match args.get("search") {
        None | Some(Value::Null) => "",
        Some(v) => v
            .as_str()
            .filter(|s| py::len(s) <= 200)
            .ok_or_else(|| ToolError::new("search must be text of at most 200 characters"))?
            .trim(),
    };
    let mut body = json!({"url": url, "limit": limit});
    if !search.is_empty() {
        body["search"] = json!(search);
    }
    let (status, payload) = server.request("POST", "/v2/map", Some(&body), MAP_TIMEOUT).await?;
    if status >= 400 || payload["success"] != true {
        return Err(fail(&payload, status));
    }
    let found =
        payload["links"].as_array().ok_or_else(|| ToolError::new("firecrawl: the result had no links in it"))?;
    let mut links: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in found {
        let target = if item.is_object() { &item["url"] } else { item };
        if let Some(safe) = safe_url(target)
            && seen.insert(safe.clone())
        {
            links.push(safe);
        }
    }
    let mut header = vec![format!("Map of: {}", display_url(&url))];
    if !search.is_empty() {
        header.push(format!("Search: {}", single_line(search, 200)));
    }
    let capped = if found.len() as i64 >= limit {
        format!(" (limit {limit} reached; narrow with `search` or map a sub-path)")
    } else {
        String::new()
    };
    let mut lines = vec![format!("URLs: {}{capped}", links.len())];
    let budget = MAX_OUTPUT_CHARS
        .saturating_sub(header.iter().map(|h| py::len(h)).sum::<usize>() + BEGIN.len() + END.len() + 400);
    let (mut size, mut shown) = (0, 0);
    for (index, link) in links.iter().enumerate() {
        let line = defuse(&format!("{}. {link}", index + 1));
        let length = py::len(&line);
        if size + length + 1 > budget {
            break;
        }
        lines.push(line);
        size += length + 1;
        shown += 1;
    }
    if shown < links.len() {
        lines.push(format!("[showing {shown} of {} URLs; use `search` or a more specific url to narrow]", links.len()));
    }
    header.extend([String::new(), BEGIN.into()]);
    header.extend(lines);
    header.push(END.into());
    Ok(header.join("\n"))
}

/// Cancels a crawl that was not seen to end: timed out, failed to poll, or the call was abandoned.
struct Cancel {
    server: &'static Server,
    job: Option<String>,
}

impl Drop for Cancel {
    fn drop(&mut self) {
        let (server, job) = (self.server, self.job.take());
        if let Some(job) = job
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                let path = format!("/v2/crawl/{job}");
                // The crawl ends on its own when the server cannot be told.
                let _ = server.request("DELETE", &path, None, Duration::from_secs(10)).await;
            });
        }
    }
}

async fn crawl(server: &'static Server, args: &Value) -> Result<String, ToolError> {
    let url = url(args)?;
    let pages = int(args, "limit", Some(CRAWL_DEFAULT), 1, CRAWL_MAX)?.unwrap_or(CRAWL_DEFAULT);
    let depth = int(args, "max_depth", None, 0, MAX_DEPTH)?;
    let (include, exclude) = (patterns(args, "include_paths")?, patterns(args, "exclude_paths")?);
    let entire = boolean(args, "entire_domain")?;
    let mut body = json!({"url": url, "limit": pages, "crawlEntireDomain": entire, "includePaths": include,
        "excludePaths": exclude, "scrapeOptions": {"formats": ["markdown"], "onlyMainContent": true}});
    if let Some(depth) = depth {
        body["maxDiscoveryDepth"] = json!(depth);
    }
    let short = Duration::from_secs(30);
    let (status, started) = server.request("POST", "/v2/crawl", Some(&body), short).await?;
    let job = started["id"]
        .as_str()
        .filter(|j| (8..=64).contains(&j.len()) && j.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-')));
    let (Some(job), true) = (job, status < 400 && started["success"] == true) else {
        return Err(fail(&started, status));
    };
    let mut cancel = Cancel { server, job: Some(job.to_owned()) };
    let (poll, patience) = server.crawl.unwrap_or((POLL, CRAWL_TIMEOUT));
    let deadline = Instant::now() + patience;
    let mut stopped = false;
    let result = loop {
        let (status, result) = server.request("GET", &format!("/v2/crawl/{job}"), None, short).await?;
        if status >= 400 || result["success"] != true {
            return Err(fail(&result, status));
        }
        if result["status"] != "scraping" {
            break result;
        }
        if Instant::now() >= deadline {
            stopped = true;
            break result;
        }
        tokio::time::sleep(poll).await;
    };
    if !stopped && !result["status"].is_null() {
        cancel.job = None;
    }
    drop(cancel);
    let empty = Vec::new();
    let errors = result["errors"].as_array().unwrap_or(&empty);
    let documents: Vec<&Value> = result["data"].as_array().unwrap_or(&empty).iter().filter(|d| d.is_object()).collect();
    if documents.is_empty() {
        let why = errors.first().filter(|e| e.is_object()).map(|e| {
            let message = Some(text(&e["error"])).filter(|m| !m.is_empty()).unwrap_or_else(|| py::repr(e));
            format!(" ({})", single_line(&message, 300))
        });
        return Err(ToolError(format!(
            "firecrawl: the crawl of {} found no readable pages{}",
            display_url(&url),
            why.unwrap_or_default()
        )));
    }
    Ok(render_crawl(&url, &documents, errors.len(), &result["status"], stopped, pages))
}

pub(crate) fn render_crawl(
    url: &str,
    documents: &[&Value],
    failed: usize,
    state: &Value,
    stopped: bool,
    limit: i64,
) -> String {
    let mut header =
        vec![format!("Crawl of: {}", display_url(url)), format!("Pages: {} (limit {limit})", documents.len())];
    if failed > 0 {
        header.push(format!("Pages that failed: {failed}"));
    }
    let mut notes = Vec::new();
    if stopped {
        notes.push(format!(
            "[the crawl was stopped after {} seconds; these are the pages read so far]",
            CRAWL_TIMEOUT.as_secs()
        ));
    } else if state == "failed" {
        notes.push("[the crawl failed part-way; these are the pages read before it did]".to_owned());
    } else if state == "cancelled" {
        notes.push("[the crawl was cancelled; these are the pages read before it was]".to_owned());
    }
    let used = header.iter().chain(&notes).map(|h| py::len(h) + 1).sum::<usize>() + BEGIN.len() + END.len() + 600;
    let budget = MAX_OUTPUT_CHARS.saturating_sub(used);
    let shown = documents.len().min(budget / MIN_PAGE_CHARS).max(1);
    let each = (budget / shown).saturating_sub(160); // the page's own title and URL lines
    let mut lines = header;
    lines.extend([String::new(), BEGIN.into()]);
    for (index, document) in documents.iter().take(shown).enumerate() {
        let meta = &document["metadata"];
        let title = single_line(&text(&meta["title"]), 200);
        let body = defuse(nx_base::compat::py_strip(&text(&document["markdown"])));
        let length = py::len(&body);
        lines.push(format!("### {}. {}", index + 1, if title.is_empty() { "(no title)" } else { &title }));
        let target = first_link(&[&meta["url"], &meta["sourceURL"]]).unwrap_or(&Value::Null);
        lines.push(format!("URL: {}", link(target)));
        lines.push(String::new());
        if length > each {
            lines.push(py::head(&body, each).to_owned());
            lines.push(format!("[page cut at {each} of {length} characters; read it whole with action=scrape]"));
        } else {
            lines.push(body);
        }
        lines.push(String::new());
    }
    let rest = &documents[shown.min(documents.len())..];
    if !rest.is_empty() {
        lines.push(format!("[{} more pages were read but do not fit; scrape the ones you need:]", rest.len()));
        lines.extend(rest.iter().take(100).map(|d| format!("- {}", link(&d["metadata"]["url"]))));
    }
    lines.extend(notes);
    lines.push(END.into());
    lines.join("\n")
}

pub async fn run(args: Value) -> Result<ToolOutput, ToolError> {
    run_with(firecrawl::server(), args).await
}

pub(crate) async fn run_with(server: &'static Server, args: Value) -> Result<ToolOutput, ToolError> {
    let result = match args.get("action").and_then(Value::as_str) {
        Some("scrape") => scrape(server, &args).await,
        Some("map") => map(server, &args).await,
        Some("crawl") => crawl(server, &args).await,
        _ => Err(ToolError::new("action must be one of: scrape, map, crawl")),
    };
    result.map(Into::into)
}
