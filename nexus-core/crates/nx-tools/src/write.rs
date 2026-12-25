//! `write`: create or overwrite a whole file.
//!
//! An existing destination is overwritten; a new file is created exclusively, so a destination that appears
//! meanwhile is never overwritten by a create.

use std::io::Write;
use std::path::Path;

use nx_types::{ToolContext, ToolError, ToolOutput, arguments, resolve};
use serde_json::Value;

use crate::{blocking, display, file_lock, io_error};

pub async fn run(args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
    let args = arguments(&args, "path content", &[("file_text", "content")])?;
    let given = args.get("path").and_then(Value::as_str).unwrap_or_default().to_owned();
    let path = resolve(&ctx, &given, false)?;
    let shown = display(&ctx, &path, &given);
    let Some(content) = args.get("content").and_then(Value::as_str).map(str::to_owned) else {
        return Err(ToolError::new("content must be a string"));
    };
    let guard = file_lock(&ctx).await;
    blocking(move || {
        // The guard moves with the write, so an abandoned call cannot release it mid-write.
        let _guard = guard;
        write(&shown, &path, &content)
    })
    .await
    .map(Into::into)
}

fn write(shown: &str, path: &Path, content: &str) -> Result<String, ToolError> {
    let existed = path.exists();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_error(parent))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if existed {
        options.create(true).truncate(true);
    } else {
        options.create_new(true);
    }
    let mut file = options.open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            ToolError(format!("{shown} appeared while it was being created"))
        } else {
            io_error(path)(e)
        }
    })?;
    file.write_all(content.as_bytes()).map_err(io_error(path))?;
    let lines = content.matches('\n').count() + usize::from(!content.is_empty() && !content.ends_with('\n'));
    let verb = if existed { "overwrote" } else { "created" };
    Ok(format!("{verb} {shown} ({lines} lines, {} bytes)", content.len()))
}
