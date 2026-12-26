//! Layout-preserving `config.toml` edits, matching what the Python Core does through tomlkit.
//!
//! The input is always validated by `toml_edit` first; this module only finds statements in it and
//! splices text, so comments, order and spacing outside the edited value are untouched.

use std::ops::Range;

use serde_json::{Map, Value};

#[derive(Debug)]
struct Kv {
    /// Full path: the header's path plus the (possibly dotted) key.
    path: Vec<String>,
    /// Index into `headers`, `None` for the root table.
    header: Option<usize>,
    dotted: usize,
    lines: Range<usize>,
    value: Range<usize>,
}

#[derive(Debug)]
struct Header {
    path: Vec<String>,
    /// Header line through the line before the next header.
    section: Range<usize>,
    body: usize,
}

struct Scan {
    kvs: Vec<Kv>,
    headers: Vec<Header>,
}

/// The end of a value starting at `i` (strings, arrays and inline tables may span lines).
fn skip_value(b: &[u8], mut i: usize, inline: bool) -> usize {
    let mut depth = 0usize;
    let mut end = i;
    while i < b.len() {
        match b[i] {
            q @ (b'"' | b'\'') => {
                let triple = b[i..].starts_with(&[q, q, q]);
                let width = if triple { 3 } else { 1 };
                i += width;
                while i < b.len() {
                    if q == b'"' && b[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if b[i] == q && (!triple || b[i..].starts_with(&[q, q, q])) {
                        break;
                    }
                    i += 1;
                }
                i += width;
                // Up to two quotes may precede the closing delimiter of a multiline string.
                while triple && i < b.len() && b[i] == q {
                    i += 1;
                }
                end = i.min(b.len());
                continue;
            }
            b'[' | b'{' => depth += 1,
            b']' | b'}' => {
                if depth == 0 {
                    return end;
                }
                depth -= 1;
            }
            b',' if inline && depth == 0 => return end,
            b'#' => {
                if depth == 0 {
                    return end;
                }
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'\n' if depth == 0 => return end,
            b' ' | b'\t' | b'\r' | b'\n' => {
                i += 1;
                continue;
            }
            _ => {}
        }
        i += 1;
        end = i;
    }
    end
}

/// The end of a key (or header contents): the first unquoted byte of `stop`.
fn skip_key(b: &[u8], mut i: usize, stop: u8) -> usize {
    while i < b.len() && b[i] != stop {
        if b[i] == b'"' || b[i] == b'\'' {
            let q = b[i];
            i += 1;
            while i < b.len() && b[i] != q {
                i += if q == b'"' && b[i] == b'\\' { 2 } else { 1 };
            }
        }
        i += 1;
    }
    i.min(b.len())
}

fn key_path(text: &str) -> Vec<String> {
    toml_edit::Key::parse(text.trim())
        .map(|keys| keys.iter().map(|k| k.get().to_string()).collect())
        .unwrap_or_default()
}

fn line_end(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i] != b'\n' {
        i += 1;
    }
    (i + 1).min(b.len())
}

fn slice(text: &str, range: Range<usize>) -> &str {
    text.get(range).unwrap_or("")
}

fn scan(text: &str) -> Scan {
    let b = text.as_bytes();
    let mut out = Scan { kvs: Vec::new(), headers: Vec::new() };
    let mut i = 0;
    while i < b.len() {
        let start = i;
        while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
            i += 1;
        }
        match b.get(i) {
            None => break,
            Some(b'\n' | b'\r' | b'#') => i = line_end(b, i),
            Some(b'[') => {
                let from = if b.get(i + 1) == Some(&b'[') { i + 2 } else { i + 1 };
                let close = skip_key(b, from, b']');
                i = line_end(b, close);
                if let Some(last) = out.headers.last_mut() {
                    last.section.end = start;
                }
                out.headers.push(Header { path: key_path(slice(text, from..close)), section: start..b.len(), body: i });
            }
            Some(_) => {
                let eq = skip_key(b, i, b'=');
                let key = key_path(slice(text, i..eq));
                let mut v = eq + 1;
                while v < b.len() && (b[v] == b' ' || b[v] == b'\t') {
                    v += 1;
                }
                let end = skip_value(b, v.min(b.len()), false);
                i = line_end(b, end);
                let header = out.headers.len().checked_sub(1);
                let mut path = header.map(|h| out.headers[h].path.clone()).unwrap_or_default();
                let dotted = key.len();
                path.extend(key);
                out.kvs.push(Kv { path, header, dotted, lines: start..i, value: v.min(end)..end });
            }
        }
    }
    out
}

/// `key = value` pairs of an inline table's text: `(key, value range)`.
fn inline_pairs(text: &str) -> Vec<(Vec<String>, Range<usize>, Range<usize>)> {
    let b = text.as_bytes();
    let mut pairs = Vec::new();
    let mut i = 1;
    while i < b.len() {
        while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r' | b'\n' | b',') {
            i += 1;
        }
        if i >= b.len() || b[i] == b'}' {
            break;
        }
        let start = i;
        let eq = skip_key(b, i, b'=');
        let mut v = eq + 1;
        while v < b.len() && (b[v] == b' ' || b[v] == b'\t') {
            v += 1;
        }
        let end = skip_value(b, v.min(b.len()), true);
        pairs.push((key_path(slice(text, start..eq)), start..end, v.min(end)..end));
        i = end.max(i + 1);
    }
    pairs
}

pub fn render_key(key: &str) -> String {
    if !key.is_empty() && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
        key.to_string()
    } else {
        render_string(key)
    }
}

fn render_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if c < ' ' || c == '\x7f' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn render_value(value: &Value) -> Result<String, ()> {
    Ok(match value {
        Value::Null => return Err(()),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            let text = n.to_string();
            if text.contains(['.', 'e', 'E']) {
                nx_base::json::py_float_repr(n.as_f64().ok_or(())?)
            } else {
                n.as_i64().ok_or(())?.to_string()
            }
        }
        Value::String(s) => render_string(s),
        Value::Array(items) => {
            format!("[{}]", items.iter().map(render_value).collect::<Result<Vec<_>, _>>()?.join(", "))
        }
        Value::Object(map) => {
            let pairs: Result<Vec<_>, ()> =
                map.iter().map(|(k, v)| Ok(format!("{} = {}", render_key(k), render_value(v)?))).collect();
            format!("{{{}}}", pairs?.join(", "))
        }
    })
}

fn is_table_array(value: &Value) -> bool {
    value.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(Value::is_object))
}

fn is_table_like(value: &Value) -> bool {
    value.is_object() || is_table_array(value)
}

fn header_text(path: &[String]) -> String {
    path.iter().map(|k| render_key(k)).collect::<Vec<_>>().join(".")
}

/// The `[path]` sections of a new table, blank line separated, without a trailing blank line.
fn render_table(path: &[String], map: &Map<String, Value>, array: bool) -> Result<String, ()> {
    let mut body = String::new();
    let mut children = Vec::new();
    for (key, value) in map {
        if is_table_like(value) {
            let mut child = path.to_vec();
            child.push(key.clone());
            match value {
                Value::Object(map) => children.push(render_table(&child, map, false)?),
                Value::Array(items) => {
                    for item in items.iter().filter_map(Value::as_object) {
                        children.push(render_table(&child, item, true)?);
                    }
                }
                _ => {}
            }
        } else {
            body.push_str(&format!("{} = {}\n", render_key(key), render_value(value)?));
        }
    }
    let mut parts = Vec::new();
    if array {
        parts.push(format!("[[{}]]\n{body}", header_text(path)));
    } else if !body.is_empty() || children.is_empty() {
        parts.push(format!("[{}]\n{body}", header_text(path)));
    }
    parts.extend(children);
    Ok(parts.join("\n"))
}

fn ends_blank(text: &str) -> bool {
    text == "\n" || text.ends_with("\n\n") || text.ends_with("\n\r\n")
}

/// Where the body of a section ends once trailing blank lines are left out.
fn content_end(text: &str, range: Range<usize>) -> usize {
    let mut end = range.start;
    let mut at = range.start;
    for line in slice(text, range).split_inclusive('\n') {
        at += line.len();
        if !line.trim().is_empty() {
            end = at;
        }
    }
    end
}

fn insert_line(text: &str, at: usize, line: &str) -> String {
    let (head, tail) = text.split_at(at);
    let newline = if head.is_empty() || head.ends_with('\n') { "" } else { "\n" };
    format!("{head}{newline}{line}\n{tail}")
}

/// Add the sections of a new table after the last section of its nearest existing ancestor.
fn insert_table(text: &str, path: &[String], block: &str, may_touch: bool) -> String {
    let doc = scan(text);
    let mut at = text.len();
    let mut tight = false;
    for depth in (1..path.len()).rev() {
        let prefix = &path[..depth];
        if let Some(last) = doc.headers.iter().rfind(|h| h.path.starts_with(prefix)) {
            at = last.section.end;
            // A header with nothing under it takes the new table directly below.
            tight = may_touch && depth + 1 == path.len() && last.path == prefix && last.body >= last.section.end;
            break;
        }
    }
    let (head, tail) = text.split_at(at);
    let gap = if head.is_empty() {
        ""
    } else if !head.ends_with('\n') {
        "\n"
    } else if tight || ends_blank(head) {
        ""
    } else {
        "\n"
    };
    format!("{head}{gap}{block}{tail}")
}

/// Remove every statement at or below `path`; returns the text and where the first section was.
fn remove(text: &str, path: &[String]) -> (String, Option<usize>) {
    let doc = scan(text);
    let mut ranges: Vec<Range<usize>> =
        doc.headers.iter().filter(|h| h.path.starts_with(path)).map(|h| h.section.clone()).collect();
    let first = ranges.first().map(|r| r.start);
    for kv in &doc.kvs {
        if kv.path.starts_with(path) && !ranges.iter().any(|r| r.contains(&kv.lines.start)) {
            ranges.push(kv.lines.clone());
        }
    }
    ranges.sort_by_key(|r| r.start);
    let mut out = String::new();
    let mut at = 0;
    for range in ranges {
        out.push_str(slice(text, at..range.start));
        at = range.end;
    }
    out.push_str(slice(text, at..text.len()));
    (out, first)
}

fn edit_inline(table: &str, path: &[String], value: Option<&Value>) -> Result<String, ()> {
    let pairs = inline_pairs(table);
    let splice = |range: Range<usize>, new: &str| {
        format!("{}{new}{}", slice(table, 0..range.start), slice(table, range.end..table.len()))
    };
    if let Some(index) = pairs.iter().position(|(k, _, _)| !k.is_empty() && path.starts_with(k)) {
        let (key, whole, at) = pairs[index].clone();
        if key.len() < path.len() {
            let inner = edit_inline(slice(table, at.clone()), &path[key.len()..], value)?;
            return Ok(splice(at, &inner));
        }
        return Ok(match value {
            Some(value) => splice(at, &render_value(value)?),
            None => {
                let range = match (pairs.get(index + 1), index.checked_sub(1).and_then(|i| pairs.get(i))) {
                    (Some(next), _) => whole.start..next.1.start,
                    (None, Some(previous)) => previous.1.end..whole.end,
                    (None, None) => whole,
                };
                splice(range, "")
            }
        });
    }
    let Some(value) = value else { return Ok(table.to_string()) };
    let close = table.rfind('}').ok_or(())?;
    // Missing intermediate tables become nested inline tables.
    let mut value = value.clone();
    for key in path.iter().skip(1).rev() {
        value = Value::Object(Map::from_iter([(key.clone(), value)]));
    }
    let comma = if pairs.is_empty() { "" } else { "," };
    let key = path.first().ok_or(())?;
    Ok(splice(close..close, &format!("{comma}{} = {}", render_key(key), render_value(&value)?)))
}

/// Set (`Some`) or delete (`None`) the item at `path`. `Err` means the value has no TOML form.
pub fn set(text: &str, path: &[String], value: Option<&Value>) -> Result<String, ()> {
    let doc = scan(text);
    let Some((last, parent)) = path.split_last() else { return Err(()) };
    // Inside (or exactly) a `key = value` statement.
    if let Some(kv) = doc.kvs.iter().find(|kv| path.starts_with(&kv.path)) {
        if kv.path.len() < path.len() {
            let table = slice(text, kv.value.clone());
            if !table.starts_with('{') {
                return Err(());
            }
            let new = edit_inline(table, &path[kv.path.len()..], value)?;
            return Ok(format!("{}{new}{}", slice(text, 0..kv.value.start), slice(text, kv.value.end..text.len())));
        }
        return match value {
            Some(value) if !is_table_like(value) || (kv.dotted > 1 && value.is_object()) => Ok(format!(
                "{}{}{}",
                slice(text, 0..kv.value.start),
                render_value(value)?,
                slice(text, kv.value.end..text.len())
            )),
            // A value that becomes a table gets its own header, a blank line below what is left.
            Some(Value::Object(map)) => {
                let rest = remove(text, path).0;
                Ok(insert_table(&rest, path, &render_table(path, map, false)?, false))
            }
            Some(value) => set(&remove(text, path).0, path, Some(value)),
            None => Ok(remove(text, path).0),
        };
    }
    let exists =
        doc.headers.iter().any(|h| h.path.starts_with(path)) || doc.kvs.iter().any(|kv| kv.path.starts_with(path));
    let Some(value) = value else { return Ok(remove(text, path).0) };
    if exists {
        let old: Vec<&Header> = doc.headers.iter().filter(|h| h.path.starts_with(path)).collect();
        let (Some(first), Value::Object(map)) = (old.first(), value) else {
            return set(&remove(text, path).0, path, Some(value));
        };
        // tomlkit keeps a blank line after the replaced table when it had one of its own, or when
        // sibling tables follow it.
        let end = old.last().map_or(first.section.end, |h| h.section.end);
        let sibling =
            doc.headers.iter().any(|h| h.section.start >= end && h.path.starts_with(parent) && !parent.is_empty());
        let own_blank = old.len() == 1 && ends_blank(slice(text, first.section.clone()));
        let mut block = render_table(path, map, false)?;
        if (sibling || own_blank) && !ends_blank(&block) {
            block.push('\n');
        }
        let (rest, at) = remove(text, path);
        let at = at.unwrap_or(rest.len());
        return Ok(format!("{}{block}{}", slice(&rest, 0..at), slice(&rest, at..rest.len())));
    }
    if is_table_like(value) {
        let block = match value {
            Value::Object(map) => render_table(path, map, false)?,
            Value::Array(items) => {
                let parts: Result<Vec<_>, ()> =
                    items.iter().filter_map(Value::as_object).map(|m| render_table(path, m, true)).collect();
                parts?.join("\n")
            }
            _ => return Err(()),
        };
        return Ok(insert_table(text, path, &block, true));
    }
    let line = format!("{} = {}", render_key(last), render_value(value)?);
    if parent.is_empty() {
        let end = doc.headers.first().map_or(text.len(), |h| h.section.start);
        return Ok(insert_line(text, content_end(text, 0..end), &line));
    }
    if let Some(header) = doc.headers.iter().find(|h| h.path == parent) {
        return Ok(insert_line(text, content_end(text, header.section.clone()), &line));
    }
    // A table made of dotted keys gets one more dotted key.
    if let Some(kv) = doc
        .kvs
        .iter()
        .rfind(|kv| kv.path.starts_with(parent) && kv.header.map_or(0, |h| doc.headers[h].path.len()) < parent.len())
    {
        let base = kv.header.map_or(0, |h| doc.headers[h].path.len());
        let line = format!("{} = {}", header_text(&path[base..]), render_value(value)?);
        return Ok(insert_line(text, kv.lines.end, &line));
    }
    // Only sub-tables exist so far: give the parent its own header above them.
    if let Some(child) = doc.headers.iter().find(|h| h.path.starts_with(parent)) {
        let at = child.section.start;
        return Ok(format!(
            "{}[{}]\n{line}\n\n{}",
            slice(text, 0..at),
            header_text(parent),
            slice(text, at..text.len())
        ));
    }
    let block = render_table(parent, &Map::from_iter([(last.clone(), value.clone())]), false)?;
    Ok(insert_table(text, parent, &block, true))
}
