//! Content search for the editor's find-in-files panel (`content_search.py`).
//!
//! Uses `rg` when it is found, else a scan over the same visible file list. Visibility matches the project name
//! search: Git tracked plus untracked (not ignored), hidden entries, `.git`, symlinks, files over 1 MiB and
//! binary files skipped. Both engines stop on a 10 second deadline, when the future is dropped (a newer request
//! or a gone client) and after their match budget is filled.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::process::Command;

use crate::error::FileError;
use crate::proc::{self, Limits, ProcError};
use crate::{sys, walk};

pub const MAX_FILE_BYTES: usize = 1024 * 1024;
pub const MAX_MATCHES: i64 = 2000;
pub const PER_FILE_MATCHES: usize = 200;
pub const DEFAULT_LIMIT: i64 = 200;
pub const MAX_PATTERN_CHARS: usize = 4096;
pub const MAX_LINE_TEXT: usize = 300;
pub const CONTEXT_BEFORE: usize = 80;
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// rg emits one JSON line per matching line, so a near-1 MiB source line can be larger once escaped.
const STREAM_LIMIT: usize = 16 * 1024 * 1024;

type Result<T> = std::result::Result<T, FileError>;

/// `(path, line, column, length, line text)`, columns and lengths in characters.
type Match = (String, u64, usize, usize, String);

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub regex: bool,
    pub case: bool,
    pub word: bool,
    pub include: Option<String>,
    pub exclude: Option<String>,
    pub limit: Option<i64>,
}

fn parse_globs(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or("")
        .split(',')
        .map(nx_base::compat::py_strip)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

fn validate(query: &str, regex: bool) -> Result<()> {
    if query.contains('\0') {
        return Err(FileError::value("q must not contain a NUL byte"));
    }
    let length = query.chars().count();
    if length > MAX_PATTERN_CHARS {
        return Err(FileError::Value(format!("q is too long ({length} characters; limit {MAX_PATTERN_CHARS})")));
    }
    if regex && let Err(error) = fancy_regex::Regex::new(query) {
        return Err(FileError::Value(format!("invalid regular expression: {error}")));
    }
    Ok(())
}

/// The line, or a window around the match, and the 0-based character offset of the window.
pub fn clip_line(line: &str, column0: usize) -> (String, usize) {
    let length = line.chars().count();
    if length <= MAX_LINE_TEXT {
        return (line.to_string(), 0);
    }
    let mut start = column0.saturating_sub(CONTEXT_BEFORE);
    let end = length.min(start + MAX_LINE_TEXT);
    if end.saturating_sub(start) < MAX_LINE_TEXT {
        start = end.saturating_sub(MAX_LINE_TEXT);
    }
    (line.chars().skip(start).take(end - start).collect(), start)
}

fn response(query: &str, entries: &[Match], truncated: bool, engine: &str) -> Value {
    let mut files: Map<String, Value> = Map::new();
    let mut clipped: HashMap<(&str, u64), (String, usize)> = HashMap::new();
    for (path, line_no, column, length, line) in entries {
        let (text, offset) =
            clipped.entry((path, *line_no)).or_insert_with(|| clip_line(line, column.saturating_sub(1)));
        let mut item = json!({"line": line_no, "column": column, "length": length, "text": text});
        if *offset > 0 {
            item["text_offset"] = (*offset).into();
        }
        if let Some(list) = files.entry(path.clone()).or_insert_with(|| json!([])).as_array_mut() {
            list.push(item);
        }
    }
    let grouped: Vec<Value> =
        files.into_iter().map(|(path, matches)| json!({"path": path, "matches": matches})).collect();
    let count = grouped.len();
    json!({"query": query, "files": grouped, "file_count": count, "match_count": entries.len(),
           "truncated": truncated, "engine": engine})
}

fn rg_args(query: &str, options: &Options, include: &[String], exclude: &[String]) -> Vec<String> {
    let per_file = (PER_FILE_MATCHES + 1).to_string();
    let mut args: Vec<String> = [
        "--json",
        "--sort",
        "path",
        "--max-filesize",
        "1M",
        "--no-messages",
        "--max-count",
        &per_file,
        "--line-number",
    ]
    .map(String::from)
    .to_vec();
    for (on, flag) in
        [(!options.regex, "--fixed-strings"), (!options.case, "--ignore-case"), (options.word, "--word-regexp")]
    {
        if on {
            args.push(flag.into());
        }
    }
    for pattern in include {
        args.extend(["--glob".into(), pattern.clone()]);
    }
    for pattern in exclude {
        args.extend(["--glob".into(), format!("!{pattern}")]);
    }
    args.extend(["-e", query, "--", "."].map(String::from));
    args
}

#[derive(Default)]
struct Collected {
    matches: Vec<Match>,
    per_file: HashMap<String, usize>,
    truncated: bool,
}

impl Collected {
    /// One `rg --json` line; false once the budget is filled.
    fn event(&mut self, raw: &[u8], limit: usize) -> bool {
        let Ok(event) = serde_json::from_slice::<Value>(raw) else { return true };
        if event["type"] != "match" {
            return true;
        }
        let data = &event["data"];
        let (Some(path), Some(text), Some(line_no), Some(submatches)) = (
            data["path"]["text"].as_str(),
            data["lines"]["text"].as_str(),
            data["line_number"].as_u64().filter(|n| *n > 0),
            data["submatches"].as_array(),
        ) else {
            return true;
        };
        let path = path.strip_prefix("./").unwrap_or(path);
        let line = text.trim_end_matches('\n').trim_end_matches('\r');
        let bytes = text.as_bytes();
        for submatch in submatches {
            let seen = self.per_file.entry(path.to_string()).or_default();
            if *seen >= PER_FILE_MATCHES {
                self.truncated = true;
                continue;
            }
            if self.matches.len() >= limit {
                self.truncated = true;
                return false;
            }
            let at = |key: &str| (submatch[key].as_u64().unwrap_or(0) as usize).min(bytes.len());
            let (start, end) = (at("start"), at("end"));
            let column = String::from_utf8_lossy(&bytes[..start]).chars().count() + 1;
            let length = String::from_utf8_lossy(&bytes[start..end.max(start)]).chars().count();
            self.matches.push((path.to_string(), line_no, column, length, line.to_string()));
            *seen += 1;
        }
        true
    }
}

fn timed_out() -> FileError {
    FileError::Value(format!(
        "the search took longer than {}s and was stopped; narrow the pattern or add include/exclude globs",
        TIMEOUT.as_secs()
    ))
}

async fn rg_search(
    rg: &Path,
    root: &Path,
    query: &str,
    options: &Options,
    include: &[String],
    exclude: &[String],
    limit: usize,
) -> Result<(Vec<Match>, bool)> {
    let mut command = Command::new(rg);
    command.args(rg_args(query, options, include, exclude)).current_dir(root);
    let limits = Limits { timeout: TIMEOUT, new_session: false, ..Limits::default() };
    let mut found = Collected::default();
    let mut buffer = Vec::new();
    let mut overlong = false;
    let done = proc::run(command, None, limits, |chunk| {
        let mut searched = buffer.len();
        buffer.extend_from_slice(chunk);
        let mut start = 0;
        while let Some(offset) = buffer[searched..].iter().position(|b| *b == b'\n') {
            let end = searched + offset;
            if !found.event(&buffer[start..end], limit) {
                return false;
            }
            (start, searched) = (end + 1, end + 1);
        }
        buffer.drain(..start);
        overlong = buffer.len() > STREAM_LIMIT;
        !overlong
    })
    .await;
    let done = match done {
        Ok(done) => done,
        Err(ProcError::Timeout) => return Err(timed_out()),
        Err(ProcError::Spawn(e)) => return Err(FileError::Value(format!("search failed: {e}"))),
    };
    if overlong {
        return Err(FileError::value("search failed: an output line is too long"));
    }
    if done.code == 2 && found.matches.is_empty() {
        let error = String::from_utf8_lossy(&done.stderr);
        let error = nx_base::compat::py_strip(&error);
        let detail = error.strip_prefix("regex parse error:").map_or(error, str::trim_start);
        let detail = if detail.is_empty() { "search failed" } else { detail };
        let words = ["regex", "pattern", "escape", "repetition", "unclosed", "look-around", "backreference"];
        let lower = error.to_lowercase();
        let kind = if words.iter().any(|w| lower.contains(w)) { "invalid regular expression" } else { "search failed" };
        return Err(FileError::Value(format!("{kind}: {detail}")));
    }
    Ok((found.matches, found.truncated))
}

/// `str.splitlines`.
fn splitlines(text: &str) -> Vec<&str> {
    let boundary =
        |c: char| matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(boundary) {
        out.push(&rest[..at]);
        let width =
            if rest[at..].starts_with("\r\n") { 2 } else { rest[at..].chars().next().map_or(1, char::len_utf8) };
        rest = &rest[at + width..];
    }
    if !rest.is_empty() {
        out.push(rest);
    }
    out
}

struct Scan {
    root: PathBuf,
    files: Vec<String>,
    pattern: fancy_regex::Regex,
    word: bool,
    limit: usize,
    stop: Arc<AtomicBool>,
}

impl Scan {
    fn run(&self) -> Result<(Vec<Match>, bool)> {
        let deadline = Instant::now() + TIMEOUT;
        let is_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        let mut matches = Vec::new();
        let mut truncated = false;
        for rel in &self.files {
            if self.stop.load(Ordering::Relaxed) || Instant::now() > deadline {
                return Err(timed_out());
            }
            let Ok(file) = std::fs::File::open(self.root.join(rel)) else { continue };
            let mut data = Vec::new();
            if file.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut data).is_err()
                || data.len() > MAX_FILE_BYTES
                || data.contains(&0)
            {
                continue;
            }
            let text = String::from_utf8_lossy(&data);
            let mut found = 0;
            'lines: for (number, line) in splitlines(&text).into_iter().enumerate() {
                if self.stop.load(Ordering::Relaxed) || Instant::now() > deadline {
                    return Err(timed_out());
                }
                for item in self.pattern.find_iter(line) {
                    let item = item.map_err(|e| FileError::Value(format!("search failed: {e}")))?;
                    let (before, after) = (&line[..item.start()], &line[item.end()..]);
                    if self.word && (is_word(before.chars().next_back()) || is_word(after.chars().next())) {
                        continue;
                    }
                    if found >= PER_FILE_MATCHES {
                        truncated = true;
                        break 'lines;
                    }
                    if matches.len() >= self.limit {
                        return Ok((matches, true));
                    }
                    let column = before.chars().count() + 1;
                    let length = item.as_str().chars().count();
                    matches.push((rel.clone(), number as u64 + 1, column, length, line.to_string()));
                    found += 1;
                }
            }
        }
        Ok((matches, truncated))
    }
}

struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

async fn scan_search(
    root: &Path,
    query: &str,
    options: &Options,
    include: &[String],
    exclude: &[String],
    limit: usize,
) -> Result<(Vec<Match>, bool)> {
    let (entries, capped) = walk::walk(root, root, false).await;
    let matches_any = |rel: &str, bare: &str, globs: &[String]| {
        globs.iter().any(|g| walk::glob_match(rel, g) || (!g.contains('/') && walk::glob_match(bare, g)))
    };
    let files = entries
        .into_iter()
        .filter(|(rel, is_dir)| {
            let bare = rel.rsplit('/').next().unwrap_or(rel);
            !is_dir && (include.is_empty() || matches_any(rel, bare, include)) && !matches_any(rel, bare, exclude)
        })
        .map(|(rel, _)| rel)
        .collect();
    let mut source = if options.regex { query.to_string() } else { fancy_regex::escape(query).into_owned() };
    if !options.case {
        source = format!("(?i){source}");
    }
    let pattern =
        fancy_regex::Regex::new(&source).map_err(|e| FileError::Value(format!("invalid regular expression: {e}")))?;
    let stop = Arc::new(AtomicBool::new(false));
    let _guard = StopOnDrop(stop.clone());
    let scan = Scan { root: root.to_path_buf(), files, pattern, word: options.word, limit, stop };
    let (matches, truncated) = tokio::task::spawn_blocking(move || scan.run())
        .await
        .map_err(|e| FileError::Value(format!("search worker failed: {e}")))??;
    Ok((matches, truncated || capped))
}

pub async fn search(root: &Path, query: &str, options: &Options) -> Result<Value> {
    search_with(root, query, options, nx_base::executables::find("rg")).await
}

/// `search` with a chosen engine: `rg`, or the built-in scan.
pub async fn search_with(root: &Path, query: &str, options: &Options, rg: Option<PathBuf>) -> Result<Value> {
    let limit = options.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_MATCHES) as usize;
    let root = sys::realpath(root);
    if !root.is_dir() {
        return Err(FileError::value("workspace root is not a directory"));
    }
    validate(query, options.regex)?;
    let engine = if rg.is_some() { "rg" } else { "python" };
    if query.is_empty() {
        return Ok(response(query, &[], false, engine));
    }
    let include = parse_globs(options.include.as_deref());
    let exclude = parse_globs(options.exclude.as_deref());
    let run = async {
        match &rg {
            Some(rg) => rg_search(rg, &root, query, options, &include, &exclude, limit).await,
            None => scan_search(&root, query, options, &include, &exclude, limit).await,
        }
    };
    let (matches, truncated) = tokio::time::timeout(TIMEOUT, run).await.map_err(|_| timed_out())??;
    // The scan lists files in the walk's order, and rg sorts by path: both already grouped.
    let mut seen = HashSet::new();
    debug_assert!(matches.chunk_by(|a, b| a.0 == b.0).all(|group| seen.insert(group[0].0.clone())));
    Ok(response(query, &matches, truncated, engine))
}
