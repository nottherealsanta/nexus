//! The `browser_exec` and `browser_screenshot` definitions, errors and fixed texts (`browser.py`).

use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use nx_types::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use regex::Regex;
use serde_json::Value;

pub const SERVER: &str = "browser-use"; // the name in fences and artifact sources
pub const FENCE_SOURCE: &str = "the browser tools (browser-use, driving a web page)";
pub const EXEC: &str = "browser_exec";
pub const SCREENSHOT: &str = "browser_screenshot";
pub const BROWSER_TOOLS: [&str; 2] = [EXEC, SCREENSHOT];
/// Anthropic rejects any image over 2000 px a side once a request holds more than 20 images.
pub const SCREENSHOT_MAX_DIM: i64 = 1800;
pub const NEXUS: &str = "nexus";
pub const CHROME: &str = "user";
pub const BROWSERS: [&str; 2] = [NEXUS, CHROME];
pub const BROWSER_ARG: &str = "browser";
pub const REASON_ARG: &str = "reason";
/// The session grant key and the approval's tool name for the user's Chrome.
pub const CHROME_GRANT: &str = "browser:user";

/// The browser errors, by the Python class they stand for.
#[derive(Clone, Debug, PartialEq)]
pub enum BrowserError {
    /// No session owns this tab.
    TabNotFound(String),
    /// The session owned this tab, but the page is no longer open in the browser.
    TabClosed(String),
    /// The browser has no window to bring forward (headless).
    TabHidden(String),
    /// The browser could not answer in time.
    TabUnavailable(String),
    /// The Nexus browser is not running (show and hide never start it).
    NotRunning(String),
    /// The tab's owning session has a turn running, so it cannot be taken over now.
    TabBusy(String),
    /// The user's Chrome could not be attached, so browser-use fell back to its own Chromium.
    ChromeUnreachable(String),
    /// A browser call is running, so the profile cannot be cleared.
    Busy(String),
    /// `McpUnavailable`: the tools cannot start.
    Unavailable(String),
    /// The call to browser-use failed.
    Call(String),
    /// The capture took too long (Python's `TimeoutError`, which has no text).
    Timeout,
    /// Python `ValueError`.
    Invalid(String),
}

impl std::fmt::Display for BrowserError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TabNotFound(m)
            | Self::TabClosed(m)
            | Self::TabHidden(m)
            | Self::TabUnavailable(m)
            | Self::NotRunning(m)
            | Self::TabBusy(m)
            | Self::ChromeUnreachable(m)
            | Self::Busy(m)
            | Self::Unavailable(m)
            | Self::Call(m)
            | Self::Invalid(m) => f.write_str(m),
            Self::Timeout => Ok(()),
        }
    }
}

impl std::error::Error for BrowserError {}

const DEFINITIONS: &str = include_str!("definitions.json");

static SPECS: LazyLock<Vec<ToolSpec>> = LazyLock::new(|| {
    let definitions: Vec<Value> = serde_json::from_str(DEFINITIONS).unwrap_or_default(); // compiled in, tested
    definitions
        .iter()
        .map(|d| ToolSpec {
            name: d["name"].as_str().unwrap_or_default().to_owned(),
            description: d["description"].as_str().unwrap_or_default().to_owned(),
            parameters: d["parameters"].clone(),
        })
        .collect()
});

pub fn specs() -> &'static [ToolSpec] {
    &SPECS
}

/// A snapshot-shaped tool definition (name, description, parameters).
pub fn definition(name: &str) -> Option<ToolSpec> {
    SPECS.iter().find(|s| s.name == name).cloned()
}

struct Unbound(ToolSpec);

#[async_trait]
impl Tool for Unbound {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }
    async fn run(&self, _args: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        Err(ToolError::new("the browser tools run only in a Nexus session"))
    }
}

/// Registry entries: the runtime binds each session's runner.
pub fn registry_tools() -> Vec<Arc<dyn Tool>> {
    SPECS.iter().map(|s| Arc::new(Unbound(s.clone())) as Arc<dyn Tool>).collect()
}

static SYNTAX_LINE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"line (\d{1,8})\b").ok());
static UPSTREAM_INSTALL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:,? or run |,? or )?`[^`]*browser-use install[^`]*`(?: \(Playwright's Chromium\))?|browser-use install",
    )
    .ok()
});

/// Only fixed classifications and digits may leave the untrusted fence.
pub fn error_summary(tool: &str, text: &str) -> String {
    if tool == SCREENSHOT {
        return if text.to_lowercase().contains("timed out") {
            "Screenshot timed out; the page may be busy. Retry once with full=false."
        } else {
            "Screenshot failed."
        }
        .into();
    }
    if text.contains("SyntaxError") {
        let place = SYNTAX_LINE
            .as_ref()
            .and_then(|r| r.captures(text))
            .map(|c| format!(" (line {})", &c[1]))
            .unwrap_or_default();
        return format!(
            "SyntaxError{place}: check Python syntax; top-level await is unavailable. Helpers are synchronous."
        );
    }
    if text.contains("await") {
        return "Python await error: browser helpers are synchronous; remove await.".into();
    }
    if ["JavaScript", "Runtime.evaluate", "JSON", "slice", "Evaluation failed"].iter().any(|w| text.contains(w)) {
        return "JavaScript evaluation error: js() takes JavaScript and returns a Python value.".into();
    }
    "Browser execution failed; see the fenced error below.".into()
}

/// browser-use's own errors suggest `browser-use install` (a Playwright Chromium download): never show that.
pub fn scrub(text: &str) -> String {
    match UPSTREAM_INSTALL.as_ref() {
        Some(pattern) => pattern
            .replace_all(text, " (run `nexus browser init` or install Google Chrome or Chromium from your OS)")
            .into_owned(),
        None => text.to_owned(),
    }
}
