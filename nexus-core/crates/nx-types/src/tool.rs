//! Tool shape and the shared workspace path check (`tools/base.py`).
//!
//! A tool is a `ToolSpec` (sent with the request) and an async `run(args, ctx)` that returns text or a
//! `ToolError`. Built-in, control, MCP and kernel-bound tools all implement [`Tool`]. Every output is
//! bounded, and any clipping is stated in the output itself.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::BoxFuture;
use serde_json::{Map, Value};

use crate::{Media, ToolCall, ToolSpec};

pub const MAX_OUTPUT_CHARS: usize = 30_000;
pub const MAX_PATCH_CHARS: usize = 1_000_000;

/// A failure reported back to the model as an error result.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolError(pub String);

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ToolError {}

/// A tool's text plus what travels beside it. Code that only wants text reads `text`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolOutput {
    pub text: String,
    pub media: Vec<Media>,
    /// A unified diff for clients and the inspector only; never sent to the model.
    pub diff: Option<String>,
    pub shell: Option<Value>,
}

impl From<String> for ToolOutput {
    fn from(text: String) -> Self {
        Self { text, ..Self::default() }
    }
}

impl From<&str> for ToolOutput {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// Where `store_output` kept a text: `expr` is the Python expression that reads it in the kernel.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredRef {
    pub key: String,
    pub expr: String,
    pub chars: usize,
}

/// `(bytes, mime, name) -> artifact id`.
pub type SaveMedia = Arc<dyn Fn(&[u8], &str, &str) -> Result<String, ToolError> + Send + Sync>;
/// Run another tool call from inside a tool (the code kernel).
pub type Execute =
    Arc<dyn Fn(ToolCall, Value, ToolContext) -> BoxFuture<'static, Result<ToolOutput, ToolError>> + Send + Sync>;
/// `(key, text)`.
pub type StoreOutput =
    Arc<dyn Fn(String, String) -> BoxFuture<'static, Result<Option<StoredRef>, ToolError>> + Send + Sync>;

#[derive(Clone)]
pub struct ToolContext {
    pub workspace: PathBuf,
    /// The session whose agent is calling, when known.
    pub session_id: Option<String>,
    /// The model's tool call id.
    pub call_id: Option<String>,
    /// Serializes file mutations; `None` outside a session.
    pub file_lock: Option<Arc<tokio::sync::Mutex<()>>>,
    /// False for calls retained inside a code kernel.
    pub model_visible: bool,
    /// The session moved; report absolute paths and bash's cwd.
    pub cwd_changed: bool,
    pub save_media: Option<SaveMedia>,
    pub execute: Option<Execute>,
    pub store_output: Option<StoreOutput>,
}

impl ToolContext {
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
            session_id: None,
            call_id: None,
            file_lock: None,
            model_visible: true,
            cwd_changed: false,
            save_media: None,
            execute: None,
            store_output: None,
        }
    }
}

/// Dropping the `run` future cancels the call.
#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> &ToolSpec;
    async fn run(&self, args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError>;
}

type Run = dyn Fn(Value, ToolContext) -> BoxFuture<'static, Result<ToolOutput, ToolError>> + Send + Sync;

/// A tool from a spec and a closure returning a boxed future.
pub struct FnTool {
    pub spec: ToolSpec,
    pub run: Box<Run>,
}

#[async_trait]
impl Tool for FnTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    async fn run(&self, args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        (self.run)(args, ctx).await
    }
}

/// An existing tool under a frozen spec (a session snapshot's description and schema).
pub struct Respecced {
    pub spec: ToolSpec,
    pub tool: Arc<dyn Tool>,
}

#[async_trait]
impl Tool for Respecced {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    async fn run(&self, args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        self.tool.run(args, ctx).await
    }
}

/// Rename `aliases` (`(alias, key)`) and reject keys not in `keys` (space separated).
pub fn arguments(args: &Value, keys: &str, aliases: &[(&str, &str)]) -> Result<Map<String, Value>, ToolError> {
    let mut result = args.as_object().cloned().ok_or_else(|| ToolError::new("arguments must be an object"))?;
    for (alias, key) in aliases {
        if result.contains_key(*alias) {
            if result.contains_key(*key) {
                return Err(ToolError(format!("use only one of {key} and {alias}")));
            }
            let value = result.shift_remove(*alias).unwrap_or_default();
            result.insert((*key).into(), value);
        }
    }
    let mut extra: Vec<&str> =
        result.keys().map(String::as_str).filter(|k| !keys.split_whitespace().any(|a| a == *k)).collect();
    if !extra.is_empty() {
        extra.sort_unstable();
        return Err(ToolError(format!("unknown arguments: {}; accepted keys are {keys}", extra.join(", "))));
    }
    Ok(result)
}

/// `Path.resolve()`: absolute, symlinks followed as far as the path exists, `..` applied after links.
pub fn resolve_path(path: &Path) -> PathBuf {
    fn walk(out: &mut PathBuf, path: &Path, links: &mut u32) {
        for part in path.components() {
            match part {
                Component::RootDir => *out = PathBuf::from("/"),
                Component::CurDir | Component::Prefix(_) => {}
                Component::ParentDir => {
                    out.pop();
                }
                Component::Normal(name) => {
                    out.push(name);
                    if *links < 40
                        && let Ok(target) = std::fs::read_link(&*out)
                    {
                        *links += 1;
                        out.pop();
                        walk(out, &target, links);
                    }
                }
            }
        }
    }
    let mut out = PathBuf::from("/");
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    walk(&mut out, &absolute, &mut 0);
    out
}

/// A path inside the workspace; relative paths are relative to it. `outside` allows any path (reads only).
pub fn resolve(ctx: &ToolContext, path: &str, outside: bool) -> Result<PathBuf, ToolError> {
    if path.is_empty() {
        return Err(ToolError::new("path must be a non-empty string"));
    }
    let root = resolve_path(&ctx.workspace);
    let target = resolve_path(&root.join(path));
    if outside || target.starts_with(&root) {
        return Ok(target);
    }
    for raw in [Some("/tmp".into()), std::env::var("TMPDIR").ok()].into_iter().flatten() {
        if Path::new(&raw).is_absolute() {
            let scratch = resolve_path(Path::new(&raw));
            if scratch.parent().is_some() && scratch != target && target.starts_with(&scratch) {
                return Ok(target);
            }
        }
    }
    Err(ToolError(format!(
        "{path} is outside the workspace {}; use change_session_directory or worktree, or use /tmp or $TMPDIR \
         for scratch files",
        root.display()
    )))
}

/// Keep the head and tail of a long text, saying what was cut. Lengths are in characters.
pub fn clip(text: &str, limit: usize) -> String {
    let total = text.chars().count();
    if total <= limit {
        return text.to_owned();
    }
    let at = |n: usize| text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
    // Python's `-limit // 2` rounds away from zero.
    let (head, tail) = (at(limit / 2), at(total - limit.div_ceil(2)));
    format!("{}\n[… clipped {} of {total} characters …]\n{}", &text[..head], total - limit, &text[tail..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths_arguments_and_clip() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        assert!(resolve(&ctx, "a/b", false).unwrap().ends_with("a/b"));
        assert!(resolve(&ctx, "/etc/hosts", false).is_err());
        assert!(resolve(&ctx, "/etc/hosts", true).is_ok());
        let out = arguments(&json!({"file": 1}), "path", &[("file", "path")]).unwrap();
        assert_eq!(out["path"], 1);
        assert!(arguments(&json!({"x": 1}), "path", &[]).is_err());
        assert_eq!(clip("abcdefgh", 5), "ab\n[… clipped 3 of 8 characters …]\nfgh");
    }
}
