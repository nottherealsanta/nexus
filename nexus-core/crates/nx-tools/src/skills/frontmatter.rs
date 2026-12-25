//! Lenient `SKILL.md` frontmatter.
//!
//! A skill file starts with a small YAML-like block between `---` lines. Public skills are written for several
//! tools, so this parser accepts what they use and never turns a skill away for an extra key: plain and quoted
//! scalars, folded and literal block scalars, flow and block lists, one level of nested mapping and full-line
//! comments. Only `name`, `description` and `allowed-tools` mean something to Nexus.

use serde_json::{Map, Value};

use crate::py;

pub const MAX_FILE_BYTES: usize = 256 * 1024;
pub const MAX_DESCRIPTION_CHARS: usize = 1024;
pub const MAX_NAME_CHARS: usize = 64;
const KNOWN: [&str; 3] = ["name", "description", "allowed-tools"];

#[derive(Clone, Debug, Default)]
pub struct Parsed {
    pub name: Option<String>,
    pub description: String,
    pub allowed_tools: Vec<String>,
    pub extra: Map<String, Value>,
    pub warnings: Vec<String>,
    pub body: String,
}

fn strip(text: &str) -> &str {
    nx_base::compat::py_strip(text)
}

pub fn valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME_CHARS
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// One line, no control characters, at most `limit` characters.
pub fn sanitize(text: &str, limit: usize) -> String {
    let line = text
        .split(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{feff}'))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if py::len(&line) <= limit {
        return line;
    }
    py::head(&line, limit - 1).trim_end().to_owned() + "…"
}

/// The frontmatter lines and the body.
fn split(text: &str) -> Result<(Vec<&str>, String), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines = py::splitlines_keep(text);
    let fence = |line: &str| line.trim_end_matches(['\r', '\n']).trim_end_matches(nx_base::compat::is_py_space) == "---";
    if !lines.first().is_some_and(|l| fence(l)) {
        return Err("SKILL.md must start with a `---` frontmatter block".into());
    }
    for (i, line) in lines.iter().enumerate().skip(1) {
        if fence(line) {
            let head = lines[1..i].iter().map(|l| l.trim_end_matches(['\r', '\n'])).collect();
            let body = lines[i + 1..].concat();
            return Ok((head, body.trim_start_matches(['\r', '\n']).to_owned()));
        }
    }
    Err("the frontmatter block is not closed by a `---` line".into())
}

fn scalar(value: &str) -> String {
    let value = strip(value);
    let quoted = |q: char| value.len() >= 2 && value.starts_with(q) && value.ends_with(q);
    if quoted('"') {
        let mut out = String::new();
        let mut chars = value[1..value.len() - 1].chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('\n') => out.push_str("\\\n"),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        }
        return out;
    }
    if quoted('\'') {
        return value[1..value.len() - 1].replace("''", "'");
    }
    // An unquoted ` #` starts a comment.
    let comment = value.char_indices().find(|&(i, c)| c.is_whitespace() && value[i + c.len_utf8()..].starts_with('#'));
    strip(&value[..comment.map_or(value.len(), |c| c.0)]).to_owned()
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// `>` folds lines into spaces and `|` keeps them; `-` strips and `+` keeps trailing newlines.
fn block_scalar(style: &str, lines: &[&str]) -> String {
    let pad = lines.iter().filter(|l| !strip(l).is_empty()).map(|l| indent(l)).min().unwrap_or(0);
    let rows: Vec<&str> =
        lines.iter().map(|l| if strip(l).is_empty() { "" } else { l.get(pad..).unwrap_or("") }).collect();
    let text = if style.starts_with('|') {
        rows.join("\n")
    } else {
        let paragraphs: Vec<String> =
            rows.split(|r| r.is_empty()).filter(|p| !p.is_empty()).map(|p| p.join(" ")).collect();
        paragraphs.join("\n")
    };
    let mut text = text.trim_end_matches('\n').to_owned();
    if style.ends_with('+') {
        text.push('\n');
    }
    text
}

/// `key: value` or `key:`.
fn key_value(line: &str) -> Option<(&str, &str)> {
    let end = line.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))).unwrap_or(line.len());
    let (key, rest) = line.split_at(end);
    if !key.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let rest = rest.trim_start_matches(nx_base::compat::is_py_space).strip_prefix(':')?;
    (rest.is_empty() || rest.starts_with(nx_base::compat::is_py_space)).then(|| (key, strip(rest)))
}

fn comment(line: &str) -> bool {
    line.trim_start_matches(nx_base::compat::is_py_space).starts_with('#')
}

/// Top-level keys to a string, a list of strings or a mapping of strings.
fn parse_block(lines: &[&str]) -> Result<Map<String, Value>, String> {
    let mut result = Map::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        // Indented lines here are stray continuations of something we do not read.
        if strip(line).is_empty() || comment(line) || indent(line) > 0 {
            continue;
        }
        let Some((key, raw)) = key_value(strip(line)) else {
            return Err(format!("cannot read frontmatter line {}", py::repr_str(py::head(strip(line), 60))));
        };
        let start = i;
        while i < lines.len() && (strip(lines[i]).is_empty() || indent(lines[i]) > 0) {
            i += 1;
        }
        let mut nested = &lines[start..i];
        while nested.last().is_some_and(|l| strip(l).is_empty()) {
            nested = &nested[..nested.len() - 1];
        }
        let block = raw.starts_with(['>', '|']) && {
            let rest = &raw[1..];
            let rest = rest.strip_prefix(['+', '-']).unwrap_or(rest);
            rest.is_empty() || (rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit())
        };
        let body = || nested.iter().filter(|x| !strip(x).is_empty() && !comment(x));
        let value = if block {
            Value::String(block_scalar(raw.trim_end_matches(|c: char| c.is_ascii_digit()), nested))
        } else if raw.starts_with('[') {
            if raw.ends_with(']') && raw.len() >= 2 {
                raw[1..raw.len() - 1].split(',').filter(|x| !strip(x).is_empty()).map(scalar).collect()
            } else {
                raw.into()
            }
        } else if !raw.is_empty() {
            // A plain scalar may continue on indented lines, as YAML allows.
            let mut text = scalar(raw);
            if !raw.starts_with(['"', '\'']) {
                for more in body() {
                    text.push(' ');
                    text.push_str(strip(more));
                }
            }
            text.into()
        } else if !nested.is_empty() {
            let items: Vec<&str> = body().copied().collect();
            let list = !items.is_empty()
                && items.iter().all(|x| {
                    x.trim_start_matches(nx_base::compat::is_py_space).starts_with("- ") || strip(x) == "-"
                });
            if list {
                items.iter().map(|x| scalar(&x.trim_start_matches(nx_base::compat::is_py_space)[1..])).collect()
            } else {
                let mapping: Map<String, Value> = items
                    .iter()
                    .filter_map(|x| key_value(strip(x)))
                    .map(|(k, v)| (k.to_owned(), scalar(v).into()))
                    .collect();
                Value::Object(mapping)
            }
        } else {
            "".into()
        };
        result.insert(key.to_owned(), value);
    }
    Ok(result)
}

fn tools(value: Option<&Value>) -> Vec<String> {
    let items: Vec<String> = match value {
        Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        Some(Value::String(text)) => {
            text.split(|c: char| c.is_whitespace() || c == ',').map(str::to_owned).collect()
        }
        _ => Vec::new(),
    };
    let mut seen: Vec<String> = Vec::new();
    for item in items {
        let item = strip(&item);
        if !item.is_empty() && !seen.iter().any(|s| s == item) {
            seen.push(item.to_owned());
        }
    }
    seen
}

/// The error says why the file cannot be used as a skill.
pub fn parse(data: &[u8]) -> Result<Parsed, String> {
    if data.len() > MAX_FILE_BYTES {
        return Err(format!("SKILL.md is {} bytes; the limit is {MAX_FILE_BYTES}", data.len()));
    }
    if data.contains(&0) {
        return Err("SKILL.md contains a NUL byte".into());
    }
    let text = std::str::from_utf8(data).map_err(|_| "SKILL.md is not valid UTF-8")?;
    let (head, body) = split(text)?;
    let meta = parse_block(&head)?;
    let name = match meta.get("name") {
        None => None,
        Some(value) => match value.as_str().filter(|n| valid_name(n)) {
            Some(name) => Some(name.to_owned()),
            None => {
                return Err(format!(
                    "name {} is invalid: use letters, digits, '.', '_' and '-', up to {MAX_NAME_CHARS} characters",
                    py::repr(value)
                ));
            }
        },
    };
    let description = meta
        .get("description")
        .and_then(Value::as_str)
        .filter(|d| !sanitize(d, MAX_DESCRIPTION_CHARS).is_empty())
        .ok_or("description is required (what the skill does and when to use it)")?;
    let extra: Map<String, Value> =
        meta.iter().filter(|(k, _)| !KNOWN.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
    let mut warnings: Vec<String> = extra
        .keys()
        .map(|k| format!("unknown key {} is kept but Nexus does not use it", py::repr_str(k)))
        .collect();
    if py::len(&sanitize(description, 1_000_000)) > MAX_DESCRIPTION_CHARS {
        warnings.push(format!(
            "description is longer than {MAX_DESCRIPTION_CHARS} characters; the index shows the start"
        ));
    }
    Ok(Parsed {
        name,
        description: sanitize(description, MAX_DESCRIPTION_CHARS),
        allowed_tools: tools(meta.get("allowed-tools")),
        extra,
        warnings,
        body,
    })
}
