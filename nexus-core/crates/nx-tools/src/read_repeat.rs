//! A repeated identical `read` returns one short line.
//!
//! The read runs and hashes the file as usual; only the body is replaced, and only when a full, unclipped result
//! of the same canonical path, version and normalized range is still in the session's live messages. Any doubt
//! keeps the full content.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use nx_types::{Message, Part, Tool, ToolContext, ToolError, ToolOutput, ToolSpec, resolve_path};
use regex::Regex;
use serde_json::Value;

use crate::read::DEFAULT_LIMIT;

fn range(args: &Value) -> Option<(u64, u64)> {
    let get = |key: &str, default: u64| match args.get(key) {
        None | Some(Value::Null) => Some(default),
        Some(v) => v.as_u64().map(|v| if v == 0 { default } else { v }),
    };
    Some((get("offset", 1)?, get("limit", DEFAULT_LIMIT as u64)?))
}

/// `(version, last line shown, total lines)` of an unclipped text result.
fn full(output: &str, offset: u64, limit: u64) -> Option<(&str, u64, u64)> {
    static ROW: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"(?m)^ *(\d+)\t").ok());
    static FOOTER: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"\n\[lines \d+–\d+ of (\d+)(?:; continue at offset=\d+)?\]$").ok());
    let rest = output.strip_prefix("[version ")?;
    let version = rest.get(..6).filter(|v| v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))?;
    let mut body = rest.get(6..)?.strip_prefix("]\n")?;
    if let Some(after) = body.strip_prefix("[path: ") {
        let (line, after) = after.split_once('\n')?;
        line.ends_with(']').then_some(())?;
        body = after;
    }
    let first = body.trim_start_matches(' ');
    let digits = first.len() - first.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 || !first[digits..].starts_with('\t') || output.contains("[… line clipped at") {
        return None;
    }
    let last: u64 = ROW.as_ref()?.captures_iter(output).last()?.get(1)?.as_str().parse().ok()?;
    let total = match FOOTER.as_ref()?.captures(output) {
        Some(footer) => footer.get(1)?.as_str().parse().ok()?,
        None => last,
    };
    // Output clipped at 30,000 characters ends early.
    (last >= total.min(offset.saturating_add(limit) - 1)).then_some((version, last, total))
}

fn key(args: &Value, workspace: &Path) -> Option<(PathBuf, u64, u64)> {
    let path = args.get("path")?.as_str().filter(|p| !p.is_empty())?;
    let (offset, limit) = range(args)?;
    Some((resolve_path(&resolve_path(workspace).join(path)), offset, limit))
}

/// The short line for a repeat of an earlier full read in `messages`, or `None` to keep `output`.
pub fn unchanged_read_line(
    messages: &[Message],
    call_id: Option<&str>,
    args: &Value,
    output: &str,
    workspace: &Path,
) -> Option<String> {
    let wanted = key(args, workspace)?;
    let call_id = call_id?;
    let (_, offset, limit) = wanted;
    let now = full(output, offset, limit)?;
    let mut calls: HashMap<&str, Value> = HashMap::new();
    let mut found = None;
    for part in messages.iter().flat_map(|m| &m.parts) {
        match part {
            Part::ToolCall(call) if call.name == "read" => {
                let text = if call.arguments.is_empty() { "{}" } else { &call.arguments };
                if let Ok(data @ Value::Object(_)) = serde_json::from_str(text) {
                    calls.insert(&call.id, data);
                }
            }
            Part::ToolResult(result) if result.call_id != call_id => {
                let Some(args) = calls.get(result.call_id.as_str()) else { continue };
                if result.is_error || !result.media.is_empty() || key(args, workspace).as_ref() != Some(&wanted) {
                    continue;
                }
                if full(&result.output, offset, limit).is_some_and(|before| before.0 == now.0) {
                    found = Some(&result.call_id);
                }
            }
            _ => {}
        }
    }
    let found = found?;
    Some(format!(
        "[version {}] unchanged since your read at call {found}; content omitted (same lines {offset}–{} of {})",
        now.0, now.1, now.2
    ))
}

struct Guard {
    read: Arc<dyn Tool>,
    messages: Box<dyn Fn() -> Vec<Message> + Send + Sync>,
}

#[async_trait]
impl Tool for Guard {
    fn spec(&self) -> &ToolSpec {
        self.read.spec()
    }
    async fn run(&self, args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        let (visible, call_id, workspace) = (ctx.model_visible, ctx.call_id.clone(), ctx.workspace.clone());
        let output = self.read.run(args.clone(), ctx).await?;
        if !visible || !output.media.is_empty() {
            return Ok(output);
        }
        match unchanged_read_line(&(self.messages)(), call_id.as_deref(), &args, &output.text, &workspace) {
            Some(line) => Ok(line.into()),
            None => Ok(output),
        }
    }
}

/// Wrap `read` so a model-visible repeat of a read still in `messages()` returns the short line.
pub fn guard(read: Arc<dyn Tool>, messages: impl Fn() -> Vec<Message> + Send + Sync + 'static) -> Arc<dyn Tool> {
    Arc::new(Guard { read, messages: Box::new(messages) })
}
