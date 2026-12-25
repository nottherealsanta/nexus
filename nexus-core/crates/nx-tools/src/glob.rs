//! `glob`: workspace paths matching a shell pattern. Respects `.gitignore` in a Git work tree, skips hidden
//! entries unless asked, and never follows symlinks.

use nx_types::{MAX_OUTPUT_CHARS, ToolContext, ToolError, ToolOutput, arguments, clip, resolve_path};
use serde_json::Value;

use crate::walk::{glob_match, pattern_error, prefix_of, resolve_dir, search_base, walk};

const MAX_MATCHES: usize = 200;

/// The first `{a,b}` group without nested braces: `(start, end, inner)`.
fn braces(pattern: &str) -> Option<(usize, usize, &str)> {
    let mut open = None;
    for (i, c) in pattern.char_indices() {
        match c {
            '{' => open = Some(i),
            '}' => {
                if let Some(start) = open.take() {
                    let inner = &pattern[start + 1..i];
                    if inner.contains(',') {
                        return Some((start, i + 1, inner));
                    }
                }
            }
            _ => {}
        }
    }
    None
}

pub async fn run(args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
    arguments(&args, "pattern path include_hidden", &[])?;
    let pattern = args
        .get("pattern")
        .and_then(Value::as_str)
        .filter(|p| !p.trim_matches(['/', ' ']).is_empty())
        .ok_or_else(|| ToolError::new("pattern must be a non-empty string"))?;
    if pattern.starts_with('/') {
        return Err(ToolError::new("pattern must be relative to the search root"));
    }
    if let Some(problem) = pattern_error(pattern) {
        return Err(ToolError(format!("pattern {problem}")));
    }
    // Reads may leave the workspace; permission rules gate them.
    let path = match args.get("path") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().ok_or_else(|| ToolError::new("path must be a non-empty string"))?),
    };
    let root = resolve_dir(&ctx, path, true)?;
    let outside = search_base(&ctx, &root);
    let base = outside.clone().unwrap_or_else(|| resolve_path(&ctx.workspace));
    let mut patterns = vec![pattern.strip_prefix("./").unwrap_or(pattern).to_owned()];
    while patterns.iter().any(|p| braces(p).is_some()) {
        let mut expanded = Vec::new();
        for p in &patterns {
            match braces(p) {
                Some((start, end, inner)) => {
                    for option in inner.split(',') {
                        expanded.push(format!("{}{option}{}", &p[..start], &p[end..]));
                        if expanded.len() > 64 {
                            break;
                        }
                    }
                }
                None => expanded.push(p.clone()),
            }
            if expanded.len() > 64 {
                return Err(ToolError::new("too many brace alternatives (maximum 64)"));
            }
        }
        patterns = expanded;
    }
    let prefix = prefix_of(&base, &root);
    let hidden = args.get("include_hidden").is_some_and(|v| v.as_bool() == Some(true));
    let (entries, cut) = walk(&base, &root, hidden).await?;
    let matches: Vec<String> = entries
        .iter()
        .filter(|(rel, is_dir)| {
            let below = rel.strip_prefix(&prefix).unwrap_or(rel);
            patterns.iter().any(|p| (*is_dir || !p.ends_with('/')) && glob_match(below, p.trim_end_matches('/')))
        })
        .map(|(rel, is_dir)| {
            let mut shown = match &outside {
                Some(_) => base.join(rel).display().to_string(),
                None => rel.clone(),
            };
            if *is_dir {
                shown.push('/');
            }
            shown
        })
        .collect();
    let mut lines: Vec<String> = matches.iter().take(MAX_MATCHES).cloned().collect();
    if matches.len() > MAX_MATCHES || cut {
        let counted = if cut { format!("at least {}", matches.len()) } else { matches.len().to_string() };
        let stopped =
            if cut { format!("; the walk stopped at {} entries", entries.len()) } else { String::new() };
        lines.push(format!(
            "[showing {} of {counted} matches{stopped}; narrow the pattern or path]",
            lines.len()
        ));
    } else if lines.is_empty() {
        lines.push("no matches".into());
    }
    Ok(clip(&lines.join("\n"), MAX_OUTPUT_CHARS).into())
}
