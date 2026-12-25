//! `edit`: ordered, atomic replacements in one file, with conservative matching tiers.

use std::collections::HashMap;
use std::path::Path;

use nx_base::compat::py_strip;
use nx_types::{ToolContext, ToolError, ToolOutput, arguments, resolve};
use serde_json::{Map, Value};

use crate::read::{MAX_LINE_CHARS, file_version};
use crate::{blocking, display, file_lock, io_error, py, suggest};

const CONTEXT_MARGIN: i64 = 3; // lines of margin around each requested range in a stale-version error
const CONTEXT_MAX_LINES: usize = 200;
const CONTEXT_MAX_CHARS: usize = 20_000;

/// Matching tiers only normalize typography and line endings, never indentation.
fn typographic(c: char) -> char {
    match c {
        '“' | '”' => '"',
        '‘' | '’' => '\'',
        '–' | '—' => '-',
        other => other,
    }
}

struct Normalized {
    text: String,
    /// Per character: its byte offset in `text` and its byte span in the source.
    spans: Vec<(usize, usize, usize)>,
}

fn normalized(text: &str, whitespace: bool) -> Normalized {
    let mut out = Normalized { text: String::new(), spans: Vec::new() };
    let strip = |out: &mut Normalized| {
        while out.text.ends_with([' ', '\t']) {
            out.text.pop();
            out.spans.pop();
        }
    };
    let mut chars = text.char_indices().peekable();
    while let Some((start, mut c)) = chars.next() {
        let mut end = start + c.len_utf8();
        if whitespace && c == '\r' && chars.peek().is_some_and(|&(_, n)| n == '\n') {
            c = '\n';
            chars.next();
            end += 1;
        }
        if whitespace && c == '\n' {
            strip(&mut out);
        }
        out.spans.push((out.text.len(), start, end));
        out.text.push(typographic(c));
    }
    if whitespace {
        strip(&mut out);
    }
    out
}

fn matches(text: &str, old: &str) -> (Vec<(usize, usize)>, bool) {
    let exact: Vec<_> = text.match_indices(old).map(|(at, _)| (at, at + old.len())).collect();
    if !exact.is_empty() {
        return (exact, false);
    }
    for whitespace in [false, true] {
        let haystack = normalized(text, whitespace);
        let needle = normalized(old, whitespace).text;
        if needle.is_empty() {
            continue;
        }
        let span = |byte: usize| haystack.spans.binary_search_by_key(&byte, |s| s.0).unwrap_or_else(|i| i.saturating_sub(1));
        let found: Vec<_> = haystack
            .text
            .match_indices(&needle)
            .map(|(at, _)| (haystack.spans[span(at)].1, haystack.spans[span(at + needle.len() - 1)].2))
            .collect();
        if !found.is_empty() {
            return (found, true);
        }
    }
    (Vec::new(), false)
}

fn numbered(lines: &[&str], number: usize) -> String {
    let line = lines[number - 1].trim_end_matches(['\r', '\n']);
    let count = py::len(line);
    if count > MAX_LINE_CHARS {
        // The same clip as `read`.
        return format!(
            "{number:>6}\t{} [… line clipped at {MAX_LINE_CHARS} of {count} characters]",
            py::head(line, MAX_LINE_CHARS)
        );
    }
    format!("{number:>6}\t{line}")
}

/// The first of the longest items, as Python's `max(key=len)`.
fn longest<'a>(items: impl Iterator<Item = &'a str>) -> Option<(&'a str, usize)> {
    items.fold(None, |best, s| {
        let n = py::len(s);
        if best.is_none_or(|(_, b)| n > b) { Some((s, n)) } else { best }
    })
}

/// Prefer a surviving context line. Bound fuzzy scoring even for generated files.
pub fn near_miss(text: &str, wanted: &str) -> String {
    let lines = py::splitlines(text);
    if lines.is_empty() {
        return " (empty file)".into();
    }
    let targets: Vec<&str> = py::splitlines(wanted).into_iter().map(py_strip).filter(|s| !s.is_empty()).collect();
    let mut exact: HashMap<&str, usize> = HashMap::new();
    let mut order: Vec<&str> = Vec::new();
    for i in (0..lines.len()).rev() {
        let key = py_strip(lines[i]);
        if exact.insert(key, i).is_none() {
            order.push(key);
        }
    }
    let mut anchor = longest(targets.iter().copied().filter(|s| exact.contains_key(s))).map(|b| b.0);
    if anchor.is_none() {
        let needle = py::head(longest(targets.iter().copied()).map_or("", |b| b.0), 160);
        let recent = &order[order.len().saturating_sub(5000)..];
        let pool = recent.iter().copied().filter(|s| py::len(s) <= 320);
        anchor = py::close_matches(needle, pool, 1, 0.4).first().copied();
    }
    let start = anchor.and_then(|a| exact.get(a)).map_or(0, |i| i.saturating_sub(10));
    let mut rows = Vec::new();
    let mut size = 0;
    for i in start + 1..=lines.len().min(start + 50) {
        let row = numbered(&lines, i);
        size += py::len(&row) + 1;
        if size > 24000 {
            break;
        }
        rows.push(row);
    }
    format!("\nCurrent file near match:\n{}", rows.join("\n"))
}

pub(crate) fn read_text(path: &Path) -> Result<String, ToolError> {
    String::from_utf8(std::fs::read(path).map_err(io_error(path))?).map_err(|e| {
        let at = e.utf8_error().valid_up_to();
        ToolError(format!(
            "'utf-8' codec can't decode byte 0x{:02x} in position {at}: invalid utf-8",
            e.as_bytes().get(at).copied().unwrap_or(0)
        ))
    })
}

pub(crate) fn crlf_only(text: &str) -> bool {
    text.contains("\r\n") && !text.replace("\r\n", "").contains('\n')
}

fn replace_now(shown: &str, path: &Path, edits: &[Map<String, Value>]) -> Result<ToolOutput, ToolError> {
    if !path.is_file() {
        return Err(ToolError(format!("{shown} does not exist")));
    }
    let original = read_text(path)?;
    let mut text = original.clone();
    let (mut total, mut unchanged, mut fuzzy_any) = (0, 0, false);
    for edit in edits {
        let old = edit.get("old_string").and_then(Value::as_str).filter(|s| !s.is_empty());
        let (Some(old), Some(new)) = (old, edit.get("new_string").and_then(Value::as_str)) else {
            return Err(ToolError::new("old_string (non-empty) and new_string must be strings"));
        };
        if old == new && edits.len() == 1 {
            return Err(ToolError::new("old_string and new_string are identical"));
        }
        let (found, fuzzy) = matches(&text, old);
        if found.is_empty() {
            return Err(ToolError(format!("old_string was not found in {shown}{}", near_miss(&original, old))));
        }
        if old == new {
            // One no-op entry in a list should not discard the real ones; it must still match.
            unchanged += 1;
            continue;
        }
        let replace_all = edit.get("replace_all").is_some_and(truthy);
        if found.len() > 1 && !replace_all {
            let mut rows = found
                .iter()
                .take(50)
                .map(|(i, _)| (text[..*i].matches('\n').count() + 1).to_string())
                .collect::<Vec<_>>()
                .join(", ");
            if found.len() > 50 {
                rows.push_str(", …");
            }
            return Err(ToolError(format!(
                "old_string occurs {} times in {shown} (lines {rows}); add context or set replace_all",
                found.len()
            )));
        }
        // Preserve CRLF files when a fallback matched a prompt using LF line endings.
        let new = if fuzzy && crlf_only(&text) {
            new.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            new.to_owned()
        };
        for &(start, end) in found.iter().rev() {
            // Spans from normalized matching never overlap, so earlier offsets stay valid.
            text.replace_range(start..end, &new);
        }
        total += found.len();
        fuzzy_any |= fuzzy;
    }
    if unchanged == edits.len() {
        return Err(ToolError::new("every old_string is identical to its new_string; nothing would change"));
    }
    // Every edit is validated in memory first: a failed later edit writes nothing.
    std::fs::write(path, &text).map_err(io_error(path))?;
    let mut suffix = if fuzzy_any { "; normalized matching".to_owned() } else { String::new() };
    if unchanged > 0 {
        suffix.push_str(&format!(
            "; skipped {unchanged} entr{} whose old_string and new_string are identical",
            if unchanged != 1 { "ies" } else { "y" }
        ));
    }
    Ok(format!(
        "edited {shown} ({total} replacement{}{suffix}); version now {}",
        if total != 1 { "s" } else { "" },
        file_version(text.as_bytes())
    )
    .into())
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn current_lines(lines: &[&str], ranges: &[(i64, i64)]) -> String {
    let mut ranges = ranges.to_vec();
    ranges.sort_unstable();
    let mut windows: Vec<(i64, i64)> = Vec::new();
    for (start, end) in ranges {
        let low = start.saturating_sub(CONTEXT_MARGIN).max(1);
        let high = (lines.len() as i64).min(end.max(start).saturating_add(CONTEXT_MARGIN));
        match windows.last_mut() {
            Some(last) if low <= last.1 + 1 => last.1 = last.1.max(high),
            _ => windows.push((low, high)),
        }
    }
    let mut out: Vec<String> = Vec::new();
    let (mut used, mut rows) = (0, 0);
    for (low, high) in windows {
        if !out.is_empty() {
            out.push("…".into());
        }
        for number in low..=high {
            let row = numbered(lines, number as usize);
            used += py::len(&row);
            if rows >= CONTEXT_MAX_LINES || used > CONTEXT_MAX_CHARS {
                out.push("[… more lines omitted; use `read` for the rest]".into());
                return out.join("\n");
            }
            rows += 1;
            out.push(row);
        }
    }
    out.join("\n")
}

fn plural(count: usize) -> String {
    format!("{count} line{}", if count != 1 { "s" } else { "" })
}

fn replace_lines(shown: &str, path: &Path, version: &Value, ranges: &Value) -> Result<ToolOutput, ToolError> {
    let version = version
        .as_str()
        .map(py_strip)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| ToolError::new("version must be the [version …] value from `read`"))?;
    let ranges = ranges
        .as_array()
        .filter(|r| (1..=64).contains(&r.len()) && r.iter().all(Value::is_object))
        .ok_or_else(|| ToolError::new("lines must contain between 1 and 64 {start, end, text} objects"))?;
    let mut items: Vec<(i64, i64, &str)> = Vec::new();
    for item in ranges {
        arguments(item, "start end text", &[])?;
        let int = |key: &str| item.get(key).and_then(Value::as_i64);
        let (Some(start), Some(end), Some(new)) = (int("start"), int("end"), item.get("text").and_then(Value::as_str))
        else {
            return Err(ToolError::new("each lines entry needs integer start and end and a string text"));
        };
        items.push((start, end, new));
    }
    if !path.is_file() {
        return Err(ToolError(format!("{shown} does not exist")));
    }
    let data = std::fs::read(path).map_err(io_error(path))?;
    let current = file_version(&data);
    let lower = version.to_lowercase();
    let wanted = lower.strip_prefix("[version ").unwrap_or(&lower);
    let wanted = py_strip(wanted.strip_suffix(']').unwrap_or(wanted));
    let text = String::from_utf8(data)
        .map_err(|_| ToolError(format!("{shown} is not valid UTF-8; line ranges cannot edit it")))?;
    let lines = py::splitlines_keep(&text); // the numbering `read` shows
    let total = lines.len() as i64;
    if wanted != current {
        if total == 0 {
            return Err(ToolError(format!(
                "{shown} changed since version {wanted} (now {current}) and is now empty; nothing was edited"
            )));
        }
        let spans: Vec<(i64, i64)> = items.iter().map(|i| (i.0, i.1)).collect();
        return Err(ToolError(format!(
            "{shown} changed since version {wanted} (now {current}); nothing was edited. Lines around the requested \
             ranges as they are now (retry with version {current}):\n{}",
            current_lines(&lines, &spans)
        )));
    }
    items.sort_by_key(|r| (r.0, r.1));
    let mut previous: Option<(i64, i64)> = None;
    for &(start, end, _) in &items {
        if start < 1 || end < start - 1 || start > total + 1 || end > total {
            return Err(ToolError(format!(
                "lines {start}–{end} are outside {shown} ({total} lines) or not a valid range (end may be start - 1 \
                 only to insert before start)"
            )));
        }
        if let Some((from, to)) = previous
            && (to >= start || (to == from - 1 && to == start - 1 && to == end))
        {
            return Err(ToolError(format!("ranges {from}–{to} and {start}–{end} overlap")));
        }
        previous = Some((start, end));
        for number in start..=end {
            if py::len(lines[number as usize - 1].trim_end_matches(['\r', '\n'])) > MAX_LINE_CHARS {
                return Err(ToolError(format!(
                    "line {number} of {shown} is longer than {MAX_LINE_CHARS} characters and `read` clips it; use \
                     old_string/new_string for it"
                )));
            }
        }
    }
    let eol = if crlf_only(&text) { "\r\n" } else { "\n" };
    // The last line has no line ending.
    let unterminated = lines.last().is_some_and(|l| py::strip_end(l) == *l);
    let appending = items.iter().any(|i| i.0 == total + 1);
    let mut result: Vec<String> = lines.iter().map(|l| (*l).to_owned()).collect();
    let mut summary = Vec::new();
    for &(start, end, new) in items.iter().rev() {
        let mut body = new.replace("\r\n", "\n").replace('\n', eol);
        let touches_last = end == total && (start <= end || start == total + 1);
        if !body.is_empty()
            && !body.ends_with(['\n', '\r'])
            && !(touches_last && unterminated && (start == total + 1 || !appending))
        {
            body.push_str(eol);
        }
        if start == total + 1
            && unterminated
            && !body.is_empty()
            && let Some(last) = result.last_mut()
        {
            last.push_str(eol); // appending after an unterminated last line
        }
        let from = (start as usize - 1).min(result.len());
        let to = (end.max(0) as usize).clamp(from, result.len());
        result.splice(from..to, (!body.is_empty()).then_some(body));
        let count = py::splitlines(new).len();
        summary.push(if end < start {
            if start == total + 1 {
                format!("appended {}", plural(count))
            } else {
                format!("inserted {} before line {start}", plural(count))
            }
        } else {
            let span = if start == end { format!("line {start}") } else { format!("lines {start}–{end}") };
            format!("{span} → {}", plural(count))
        });
    }
    summary.reverse();
    let updated = result.concat();
    if updated == text {
        return Err(ToolError::new("the ranges would not change the file"));
    }
    std::fs::write(path, &updated).map_err(io_error(path))?;
    let diff = py::unified_diff(
        &py::splitlines(&text),
        &py::splitlines(&updated),
        &format!("a/{shown}"),
        &format!("b/{shown}"),
    )
    .join("\n");
    let mut label = summary.join("; ");
    if summary.len() > 1 {
        label = format!("{} ranges: {label}", summary.len());
    }
    Ok(ToolOutput {
        text: format!("edited {shown} ({label}; version now {})", file_version(updated.as_bytes())),
        diff: Some(diff),
        ..ToolOutput::default()
    })
}

pub async fn run(args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
    if args.get("patch").is_some_and(|p| !p.is_null()) {
        return Err(ToolError::new("edit takes path, old_string and new_string; for a patch use the `patch` tool"));
    }
    let args = arguments(
        &args,
        "path old_string new_string replace_all version lines edits",
        &[("new_str", "new_string")],
    )?;
    let given = args.get("path").and_then(Value::as_str).unwrap_or_default().to_owned();
    let path = resolve(&ctx, &given, false)?;
    let shown = display(&ctx, &path, &given);
    let any = |keys: &[&str]| keys.iter().any(|k| args.contains_key(*k));
    let by_lines = any(&["lines", "version"]);
    let mut edits = Vec::new();
    if by_lines {
        if any(&["old_string", "new_string", "replace_all", "edits"]) {
            return Err(ToolError::new("use either version + lines, edits, or old_string/new_string, not a mix"));
        }
        if !(args.contains_key("lines") && args.contains_key("version")) {
            return Err(ToolError::new("version and lines go together"));
        }
    } else if let Some(list) = args.get("edits") {
        if any(&["old_string", "new_string", "replace_all"]) {
            return Err(ToolError::new("use either edits or old_string/new_string, not both"));
        }
        let list = list
            .as_array()
            .filter(|l| (1..=64).contains(&l.len()) && l.iter().all(Value::is_object))
            .ok_or_else(|| ToolError::new("edits must contain between 1 and 64 replacement objects"))?;
        for edit in list {
            edits.push(arguments(edit, "old_string new_string replace_all", &[("new_str", "new_string")])?);
        }
    } else {
        edits.push(args.clone());
    }
    // Checked again under the lock; this one can name likely paths.
    if !path.is_file() {
        let hint = suggest::did_you_mean(&ctx, &path, Some(false)).await;
        return Err(ToolError(format!("{shown} does not exist{hint}")));
    }
    let guard = file_lock(&ctx).await;
    blocking(move || {
        let _guard = guard;
        if by_lines {
            replace_lines(&shown, &path, &args["version"], &args["lines"])
        } else {
            replace_now(&shown, &path, &edits)
        }
    })
    .await
}
