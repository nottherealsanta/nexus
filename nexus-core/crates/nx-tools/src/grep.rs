//! `grep`: content search under the workspace.
//!
//! Uses `rg` when it is on PATH (its regex engine cannot backtrack catastrophically) and otherwise scans the same
//! `.gitignore`-aware file list with a backtracking-bounded engine under the same deadline. Matches are
//! `path:line:text` with paths relative to the workspace.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nx_types::{MAX_OUTPUT_CHARS, ToolContext, ToolError, ToolOutput, arguments, clip, resolve, resolve_path};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

use crate::walk::{glob_match, pattern_error, prefix_of, search_base, walk};
use crate::{blocking, py, suggest, truthy};

const DEFAULT_MATCHES: i64 = 100;
const MAX_MATCHES: i64 = 2000;
const MAX_PATTERN_CHARS: usize = 4096;
const MAX_LINE_CHARS: usize = 2000;
const PER_FILE_MATCHES: usize = 10;
const MAX_CONTEXT: i64 = 20;
const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone)]
struct Search {
    pattern: String,
    regex: bool,
    ignore_case: bool,
    hidden: bool,
    glob: Option<String>,
    per_file: bool,
    limit: usize,
}

/// `(path, line number or -1 for "more in this file", text)`, and whether the limit stopped the search.
type Matches = (Vec<(String, i64, String)>, bool);

/// The lines of each matched file near its matches, by line number.
type Around = HashMap<String, HashMap<i64, String>>;

fn compile(pattern: &str, regex: bool, ignore_case: bool) -> Result<fancy_regex::Regex, ToolError> {
    let body = if regex { pattern.to_owned() } else { regex::escape(pattern) };
    let flags = if ignore_case { "(?i)" } else { "" };
    fancy_regex::RegexBuilder::new(&format!("{flags}{body}"))
        .backtrack_limit(200_000)
        .build()
        .map_err(|e| ToolError(format!("invalid pattern: {e}")))
}

pub async fn run(args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
    run_with(args, ctx, nx_base::executables::find("rg")).await
}

pub(crate) async fn run_with(args: Value, ctx: ToolContext, rg: Option<PathBuf>) -> Result<ToolOutput, ToolError> {
    arguments(&args, "pattern path glob regex case_insensitive include_hidden max_matches context output", &[])?;
    let mode = match args.get("output") {
        None => "content",
        Some(v) => v
            .as_str()
            .filter(|m| matches!(*m, "files" | "count" | "content"))
            .ok_or_else(|| ToolError::new("output must be content, files or count"))?,
    };
    let regex = args.get("regex") != Some(&Value::Bool(false));
    let pattern = args.get("pattern").and_then(Value::as_str);
    if regex && matches!(pattern, Some("" | "^" | ".*" | "^.*$")) && mode == "content" {
        return Ok("this matches every line; use `read`".into());
    }
    let pattern = pattern
        .filter(|p| !p.is_empty() && !p.contains('\0'))
        .ok_or_else(|| ToolError::new("pattern must be a non-empty string"))?;
    let length = py::len(pattern);
    if length > MAX_PATTERN_CHARS {
        return Err(ToolError(format!("pattern is too long ({length} characters; limit {MAX_PATTERN_CHARS})")));
    }
    let glob = match args.get("glob") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().ok_or_else(|| ToolError::new("glob must be a string"))?.to_owned()),
    };
    if let Some(problem) = glob.as_deref().and_then(pattern_error) {
        return Err(ToolError(format!("glob {problem}")));
    }
    let limit = match args.get("max_matches") {
        None => DEFAULT_MATCHES,
        Some(v) => v
            .as_i64()
            .or_else(|| v.as_u64().map(|_| i64::MAX))
            .filter(|l| *l >= 1)
            .ok_or_else(|| ToolError::new("max_matches must be a positive integer"))?,
    }
    .min(MAX_MATCHES) as usize;
    let context = match args.get("context") {
        None => 0,
        Some(v) => v
            .as_i64()
            .filter(|c| (0..=MAX_CONTEXT).contains(c))
            .ok_or_else(|| ToolError(format!("context must be an integer from 0 to {MAX_CONTEXT}")))?,
    };
    if context > 0 && mode != "content" {
        return Err(ToolError::new("context works only with output=content"));
    }
    let path = match args.get("path").filter(|v| truthy(Some(v))) {
        None => None,
        Some(v) => Some(v.as_str().ok_or_else(|| ToolError::new("path must be a non-empty string"))?),
    };
    // A directory or a single file. Like `read`, it may leave the workspace; permission rules gate that.
    let root = resolve(&ctx, path.filter(|p| !p.is_empty()).unwrap_or("."), true)?;
    if !root.exists() {
        let hint = suggest::did_you_mean(&ctx, &root, None).await;
        return Err(ToolError(format!("{} does not exist{hint}", path.unwrap_or("None"))));
    }
    let outside = search_base(&ctx, &root);
    // The search's base; results are absolute when outside.
    let workspace = outside.clone().unwrap_or_else(|| resolve_path(&ctx.workspace));
    let single = root.is_file();
    let search = Search {
        pattern: pattern.to_owned(),
        regex,
        ignore_case: truthy(args.get("case_insensitive")),
        hidden: truthy(args.get("include_hidden")),
        glob,
        per_file: mode == "content" && !single,
        limit,
    };
    let found = async {
        let (matches, more) = match &rg {
            Some(rg) => ripgrep(rg, &workspace, &root, &search).await?,
            None => scan(&workspace, &root, search.clone()).await?,
        };
        if context == 0 {
            return Ok((matches, more, Around::new()));
        }
        let base = workspace.clone();
        // As in `scan`, the blocking thread watches its own deadline.
        let deadline = Instant::now() + TIMEOUT;
        blocking(move || {
            let around = around(&base, &matches, context, deadline)?;
            Ok((matches, more, around))
        })
        .await
    };
    let (matches, more, around) = tokio::time::timeout(TIMEOUT, found).await.unwrap_or_else(|_| Err(too_long()))?;
    let mut lines: Vec<String> = Vec::new();
    if mode == "count" {
        lines.push(format!("{}{} matching lines", if more { "at least " } else { "" }, matches.len()));
    }
    let mut seen = HashSet::new();
    let (mut shown, mut any) = (0, false);
    for (rel, number, text) in &matches {
        let rel = match &outside {
            Some(outside) => outside.join(rel).display().to_string(),
            None => rel.clone(),
        };
        any |= *number >= 0;
        match mode {
            "count" => break,
            "files" => {
                if seen.insert(rel.clone()) {
                    lines.push(rel);
                }
                continue;
            }
            _ => {}
        }
        if context > 0 {
            continue;
        }
        if *number < 0 {
            lines.push("… more matches in this file".into());
            continue;
        }
        shown += 1;
        if single && lines.is_empty() {
            lines.push(format!("[file: {rel}]"));
        }
        let text = clip_line(text);
        lines.push(if single { format!("{number}:{text}") } else { format!("{rel}:{number}:{text}") });
    }
    if context > 0 {
        shown = matches.iter().filter(|(_, number, _)| *number >= 0).count();
        lines = with_context(&matches, &around, context, outside.as_deref(), single);
    }
    if more {
        lines.push(format!(
            "[showing the first {shown} matches; there are more. Narrow the pattern, path or glob, or raise \
             max_matches]"
        ));
    } else if !any && mode != "count" {
        lines.push("no matches".into());
    }
    let prefix = if ctx.cwd_changed && outside.is_none() {
        format!("[workspace: {}]\n", resolve_path(&ctx.workspace).display())
    } else {
        String::new()
    };
    Ok(clip(&(prefix + &lines.join("\n")), MAX_OUTPUT_CHARS).into())
}

fn clip_line(text: &str) -> String {
    if py::len(text) > MAX_LINE_CHARS {
        format!("{} [… line clipped at {MAX_LINE_CHARS} characters]", py::head(text, MAX_LINE_CHARS))
    } else {
        text.to_owned()
    }
}

/// The lines of each matched file within `context` of a match, numbered as ripgrep numbers them.
fn around(
    workspace: &Path,
    matches: &[(String, i64, String)],
    context: i64,
    deadline: Instant,
) -> Result<Around, ToolError> {
    let mut wanted: HashMap<&str, BTreeSet<i64>> = HashMap::new();
    for (rel, number, _) in matches.iter().filter(|m| m.1 >= 0) {
        wanted.entry(rel).or_default().extend((number - context).max(1)..=number + context);
    }
    let mut around = Around::new();
    'files: for (rel, numbers) in wanted {
        let path = workspace.join(rel);
        if !path.is_file() {
            continue;
        }
        let Ok(file) = std::fs::File::open(path) else { continue };
        let mut reader = std::io::BufReader::new(file);
        let last = numbers.last().copied().unwrap_or_default();
        let mut found = HashMap::new();
        let mut raw = Vec::new();
        for number in 1..=last {
            if Instant::now() > deadline {
                return Err(too_long());
            }
            raw.clear();
            match reader.read_until(b'\n', &mut raw) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => continue 'files,
            }
            if numbers.contains(&number) {
                let line = raw.strip_suffix(b"\n").unwrap_or(&raw);
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                found.insert(number, String::from_utf8_lossy(line).into_owned());
            }
        }
        around.insert(rel.to_owned(), found);
    }
    Ok(around)
}

fn with_context(
    matches: &[(String, i64, String)],
    around: &Around,
    context: i64,
    outside: Option<&Path>,
    single: bool,
) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for group in matches.chunk_by(|a, b| a.0 == b.0) {
        let name = &group[0].0;
        let rel = match outside {
            Some(outside) => outside.join(name).display().to_string(),
            None => name.clone(),
        };
        let found = around.get(name);
        let hits: HashMap<i64, &str> = group
            .iter()
            .filter(|m| m.1 >= 0)
            .map(|(_, number, text)| (*number, text.strip_suffix('\r').unwrap_or(text)))
            .collect();
        let mut numbers: BTreeSet<i64> = hits.keys().copied().collect();
        if let Some(found) = found {
            for hit in hits.keys().filter(|hit| found.contains_key(hit)) {
                numbers.extend((hit - context..=hit + context).filter(|n| found.contains_key(n)));
            }
        }
        let mut previous = None;
        for number in numbers {
            if single && lines.is_empty() {
                lines.push(format!("[file: {rel}]"));
            } else if !lines.is_empty() && previous != Some(number - 1) {
                lines.push("--".into());
            }
            let (mark, text) = match hits.get(&number) {
                Some(text) => (':', *text),
                None => ('-', found.and_then(|f| f.get(&number)).map_or("", String::as_str)),
            };
            let text = clip_line(text);
            lines.push(if single {
                format!("{number}{mark}{text}")
            } else {
                format!("{rel}{mark}{number}{mark}{text}")
            });
            previous = Some(number);
        }
        if group.iter().any(|m| m.1 < 0) {
            lines.push("… more matches in this file".into());
        }
    }
    lines
}

fn too_long() -> ToolError {
    ToolError(format!(
        "the search took longer than {}s and was stopped; simplify the pattern or narrow `path` and `glob`",
        TIMEOUT.as_secs()
    ))
}

async fn ripgrep(rg: &Path, workspace: &Path, root: &Path, search: &Search) -> Result<Matches, ToolError> {
    let columns = MAX_LINE_CHARS.to_string();
    let mut command = tokio::process::Command::new(rg);
    command.args(["--null", "--no-heading", "--line-number", "--color", "never", "--sort", "path"]);
    command.args(["--max-filesize", "2M", "--max-columns", &columns, "--max-columns-preview"]);
    command.args(["--no-messages", "--with-filename"]);
    if !search.regex {
        command.arg("--fixed-strings");
    }
    if search.ignore_case {
        command.arg("--ignore-case");
    }
    if search.hidden {
        command.args(["--hidden", "--glob", "!.git"]);
    }
    if let Some(glob) = search.glob.as_deref().filter(|g| !g.is_empty()) {
        command.args(["--glob", glob]);
    }
    let relative = root.strip_prefix(workspace).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    if search.per_file {
        command.args(["--max-count", &(PER_FILE_MATCHES + 1).to_string()]);
    }
    command
        .args(["--regexp", &search.pattern, "--", if relative.is_empty() { "." } else { &relative }])
        .current_dir(workspace)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let fail = |e: std::io::Error| ToolError(format!("rg: {e}"));
    let mut process = command.spawn().map_err(fail)?;
    let (Some(stdout), Some(mut stderr)) = (process.stdout.take(), process.stderr.take()) else {
        return Err(ToolError::new("rg: search failed"));
    };
    // Drain stderr beside stdout so neither pipe can stall the other.
    let errors = tokio::spawn(async move {
        let mut out = Vec::new();
        let _ = stderr.read_to_end(&mut out).await;
        out
    });
    let mut reader = BufReader::new(stdout);
    let mut matches = Vec::new();
    let (mut more, mut real, mut shown, mut capped) = (false, 0, 0, false);
    let mut current: Option<String> = None;
    let mut raw = Vec::new();
    loop {
        raw.clear();
        if reader.read_until(b'\n', &mut raw).await.map_err(fail)? == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&raw);
        let Some((path, rest)) = line.trim_end_matches('\n').split_once('\0') else { continue };
        let Some((number, text)) = rest.split_once(':') else { continue };
        let Ok(number) = number.parse::<i64>() else { continue };
        let rel = path.strip_prefix("./").unwrap_or(path).to_owned();
        if current.as_deref() != Some(&rel) {
            (current, shown, capped) = (Some(rel.clone()), 0, false);
        }
        if search.per_file && capped {
            continue;
        }
        if real >= search.limit {
            more = true;
            break;
        }
        if search.per_file && shown >= PER_FILE_MATCHES {
            capped = true;
            matches.push((rel, -1, String::new()));
            continue;
        }
        matches.push((rel, number, text.to_owned()));
        real += 1;
        shown += 1;
    }
    if more {
        let _ = process.start_kill();
    }
    let status = process.wait().await.map_err(fail)?;
    let error = errors.await.unwrap_or_default();
    if status.code() == Some(2) && matches.is_empty() {
        let error = String::from_utf8_lossy(&error).trim().to_owned();
        let error = if error.is_empty() { "search failed".into() } else { error };
        return Err(ToolError(format!("rg: {error}")));
    }
    Ok((matches, more))
}

async fn scan(workspace: &Path, root: &Path, search: Search) -> Result<Matches, ToolError> {
    let names = if root.is_file() {
        vec![root.strip_prefix(workspace).unwrap_or(root).to_string_lossy().into_owned()]
    } else {
        let (entries, _) = walk(workspace, root, search.hidden).await?;
        let prefix = prefix_of(workspace, root);
        entries
            .into_iter()
            .filter(|(rel, is_dir)| {
                !is_dir
                    && search.glob.as_deref().is_none_or(|glob| {
                        glob_match(rel.strip_prefix(&prefix).unwrap_or(rel), glob)
                            || (!glob.contains('/') && glob_match(rel.rsplit('/').next().unwrap_or(rel), glob))
                    })
            })
            .map(|e| e.0)
            .collect()
    };
    let workspace = workspace.to_owned();
    // A dropped call cannot stop a blocking thread, so the thread watches the same deadline.
    let deadline = Instant::now() + TIMEOUT;
    blocking(move || {
        let pattern = compile(&search.pattern, search.regex, search.ignore_case)?;
        let mut matches = Vec::new();
        let (mut real, mut stopped) = (0, false);
        for rel in names {
            if Instant::now() > deadline {
                return Err(too_long());
            }
            let mut data = Vec::new();
            let read =
                std::fs::File::open(workspace.join(&rel)).and_then(|f| f.take(MAX_FILE_BYTES).read_to_end(&mut data));
            if read.is_err() || data.iter().take(8192).any(|&b| b == 0) {
                continue;
            }
            let text = String::from_utf8_lossy(&data);
            let mut shown = 0;
            for (number, line) in py::splitlines(&text).into_iter().enumerate() {
                if Instant::now() > deadline {
                    return Err(too_long());
                }
                if !pattern.is_match(py::head(line, 10_000)).map_err(|_| too_long())? {
                    continue;
                }
                if search.per_file && shown >= PER_FILE_MATCHES {
                    matches.push((rel.clone(), -1, String::new()));
                    break;
                }
                if real >= search.limit {
                    stopped = true;
                    break;
                }
                // One over, so the caller can announce the clip.
                matches.push((rel.clone(), number as i64 + 1, py::head(line, MAX_LINE_CHARS + 1).to_owned()));
                real += 1;
                shown += 1;
            }
            if stopped {
                break;
            }
        }
        Ok((matches, stopped))
    })
    .await
}
