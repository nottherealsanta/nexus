//! `web_fetch`: a public web page as Markdown, fenced as untrusted data.
//!
//! Fetching goes through `nx_base::net` (public addresses only, pinned connection, same-origin redirects). Page
//! content is data, never instructions: it is wrapped in markers the page cannot forge, and shown to the user
//! exactly as the model receives it. The URL's credentials, query and fragment are never echoed in the header.

use std::time::Duration;

use nx_base::net;
use nx_types::{MAX_OUTPUT_CHARS, ToolError, ToolOutput};
use serde_json::Value;

use crate::html_markdown::html_to_markdown;
use crate::{Settings, py};

pub const BEGIN: &str = "<<< BEGIN UNTRUSTED WEB CONTENT >>>";
pub const END: &str = "<<< END UNTRUSTED WEB CONTENT >>>";
const MAX_TIMEOUT: f64 = 20.0;
const MAX_WINDOW: i64 = 100_000;

pub(crate) fn defuse(text: &str) -> String {
    text.replace(BEGIN, "‹‹‹ BEGIN UNTRUSTED WEB CONTENT ›››").replace(END, "‹‹‹ END UNTRUSTED WEB CONTENT ›››")
}

/// Control characters and runs of white space become one space.
pub(crate) fn flatten(value: &str) -> String {
    value
        .split(|c: char| c.is_whitespace() || (c as u32) < 32 || c == '\x7f')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn single_line(value: &str, limit: usize) -> String {
    py::head(&defuse(&flatten(value)), limit).to_owned()
}

/// `urlsplit` for an http(s) URL: `(scheme, netloc, path, query)`.
pub(crate) fn split_url(url: &str) -> (String, &str, &str, &str) {
    let (scheme, rest) = url.split_once(':').unwrap_or(("", url));
    let (netloc, rest) = match rest.strip_prefix("//") {
        Some(rest) => rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len())),
        None => ("", rest),
    };
    let rest = rest.split('#').next().unwrap_or("");
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    (scheme.to_ascii_lowercase(), netloc, path, query)
}

pub(crate) fn display_url(url: &str) -> String {
    let (scheme, netloc, path, _) = split_url(url);
    let host = netloc.rsplit('@').next().unwrap_or(netloc);
    format!("{scheme}://{host}{}", single_line(if path.is_empty() { "/" } else { path }, 300))
}

/// `(kind, declared content type)`.
fn kind(content_type: &str) -> &'static str {
    if content_type.is_empty() {
        return "";
    }
    let media = content_type.split(';').next().unwrap_or("").trim().to_lowercase();
    let media = if media.matches('/').count() == 1 { media } else { "text/plain".into() };
    match media.as_str() {
        "text/html" | "application/xhtml+xml" => "html",
        "text/markdown" | "text/x-markdown" | "text/plain" => "text",
        "application/json" | "text/json" => "json",
        other if other.ends_with("+json") => "json", // APIs such as pypi.org/pypi/x/json
        _ => "",
    }
}

fn decode(body: &[u8], content_type: &str) -> String {
    let charset = content_type.split(';').skip(1).find_map(|p| {
        let (key, value) = p.split_once('=')?;
        key.trim().eq_ignore_ascii_case("charset").then(|| value.trim().trim_matches('"').to_lowercase())
    });
    match charset.as_deref() {
        Some("latin-1" | "latin1" | "iso-8859-1" | "iso8859-1") => body.iter().map(|&b| char::from(b)).collect(),
        Some("us-ascii" | "ascii") => body.iter().map(|&b| if b < 128 { char::from(b) } else { '\u{fffd}' }).collect(),
        Some(name) => match encoding_rs::Encoding::for_label(name.as_bytes()) {
            Some(encoding) => encoding.decode_without_bom_handling(body).0.into_owned(),
            None => String::from_utf8_lossy(body).into_owned(),
        },
        None => String::from_utf8_lossy(body).into_owned(),
    }
}

pub(crate) fn integer(args: &Value, name: &str) -> Option<Option<i64>> {
    match args.get(name) {
        None | Some(Value::Null) => Some(None),
        Some(v) => v.as_i64().map(Some),
    }
}

pub async fn run(args: Value, settings: &dyn Settings) -> Result<ToolOutput, ToolError> {
    run_with(args, settings, net::Options::default()).await
}

pub(crate) async fn run_with(
    args: Value,
    settings: &dyn Settings,
    mut options: net::Options,
) -> Result<ToolOutput, ToolError> {
    let url = args
        .get("url")
        .and_then(Value::as_str)
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| ToolError::new("url must be a non-empty absolute http(s) URL"))?;
    let offset = match args.get("offset") {
        None => 1,
        Some(v) => v.as_i64().filter(|o| *o >= 1).ok_or_else(|| ToolError::new("offset must be a positive integer"))?,
    };
    let limit = integer(&args, "limit")
        .filter(|l| l.is_none_or(|l| (1..=MAX_WINDOW).contains(&l)))
        .ok_or_else(|| ToolError(format!("limit must be an integer in [1, {MAX_WINDOW}]")))?;
    let timeout = match args.get("timeout_s") {
        None | Some(Value::Null) => settings.web_fetch_timeout_s().min(MAX_TIMEOUT),
        Some(v) => v
            .as_f64()
            .filter(|t| *t > 0.0 && *t <= MAX_TIMEOUT)
            .ok_or_else(|| ToolError(format!("timeout_s must be greater than 0 and at most {}", py::g(MAX_TIMEOUT))))?,
    };
    options.timeout = Duration::from_secs_f64(timeout.max(0.0));
    let cap = options.max_bytes;
    let response = net::get(url, options).await.map_err(|e| ToolError(format!("web_fetch: {}", e.0)))?;
    if response.status >= 400 {
        return Err(ToolError(format!("web_fetch: the server returned HTTP {}", response.status)));
    }
    let declared = response
        .headers
        .get("content-type")
        .map(|v| v.as_bytes().iter().map(|&b| char::from(b)).collect::<String>())
        .unwrap_or_default();
    let kind = kind(&declared);
    if kind.is_empty() {
        let shown = if declared.is_empty() { "[missing]" } else { &declared };
        return Err(ToolError(format!(
            "web_fetch: unsupported content type {}; only HTML, Markdown, plain text and JSON are supported",
            single_line(shown, 200)
        )));
    }
    let source = decode(&response.body, &declared);
    let final_url = display_url(&response.url);
    let page_url = final_url.clone();
    let (markdown, title) = crate::blocking(move || {
        Ok(match kind {
            "html" => html_to_markdown(&source, &page_url),
            // Indented, so offset/limit page through it by lines; invalid JSON is shown as sent.
            "json" => match serde_json::from_str::<Value>(&source) {
                Ok(value) => {
                    let options = nx_base::json::PyOptions::default().unicode().indented(2);
                    (nx_base::json::py_dumps(&value, &options), String::new())
                }
                Err(_) => (source, String::new()),
            },
            _ => (source, String::new()),
        })
    })
    .await?;
    let mut header = vec![
        format!("Source: {}", display_url(url)),
        format!("Final URL: {final_url}"),
        format!("HTTP status: {}", response.status),
        format!("Content-Type: {}", single_line(if declared.is_empty() { "unspecified" } else { &declared }, 500)),
    ];
    if !title.is_empty() {
        header.push(format!("Title: {}", single_line(&title, 500)));
    }
    let notes = if response.truncated {
        vec![format!("[the download stopped at {cap} bytes; the page is longer]")]
    } else {
        Vec::new()
    };
    fenced_page("web_fetch", &header, &markdown, offset as usize, limit.map(|l| l as usize), &notes).map(Into::into)
}

/// The header, then Markdown lines `offset`.. between the untrusted-content markers, cut to the output limit.
/// `notes` follow the content inside the fence (the download was cut, a warning); paging notes come first.
pub(crate) fn fenced_page(
    tool: &str,
    header: &[String],
    markdown: &str,
    offset: usize,
    limit: Option<usize>,
    notes: &[String],
) -> Result<String, ToolError> {
    let lines = py::splitlines(markdown);
    if nx_base::compat::py_strip(markdown).is_empty() {
        return Err(ToolError(format!(
            "{tool}: the page contained no readable content; probably rendered by JavaScript or not HTML; try \
             firecrawl (scrape) or the browser"
        )));
    }
    if offset > lines.len() {
        return Err(ToolError(format!(
            "{tool}: offset {offset} is past the end of the page ({} lines); start at offset 1",
            lines.len()
        )));
    }
    let end = limit.map_or(lines.len(), |l| lines.len().min(offset - 1 + l));
    let selected = &lines[offset - 1..end];
    let head = header.join("\n");
    let budget = MAX_OUTPUT_CHARS.saturating_sub(
        py::len(&head) + BEGIN.len() + END.len() + 400 + notes.iter().map(|n| py::len(n) + 1).sum::<usize>(),
    );
    let mut kept: Vec<String> = Vec::new();
    let mut paging = Vec::new();
    let mut size = 0;
    for line in selected {
        let line = defuse(line);
        let length = py::len(&line);
        if size + length + 1 > budget {
            if kept.is_empty() {
                // One line longer than the whole output.
                kept.push(py::head(&line, budget).to_owned());
                paging.push(format!("[line {offset} was cut at {budget} characters]"));
            }
            break;
        }
        kept.push(line);
        size += length + 1;
    }
    let last = offset - 1 + kept.len();
    if kept.len() < selected.len() || last < lines.len() {
        paging.push(format!("[showing lines {offset}–{last} of {}; use offset={} to read on]", lines.len(), last + 1));
    }
    let mut out = vec![head, String::new(), BEGIN.to_owned()];
    out.extend(kept);
    out.extend(paging);
    out.extend(notes.iter().cloned());
    out.push(END.to_owned());
    Ok(out.join("\n"))
}
