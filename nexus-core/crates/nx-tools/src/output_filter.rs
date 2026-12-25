//! Pure test/build output filter.
//!
//! Recognizes common test and build commands and keeps only failure blocks, summary lines and the tail of long
//! output. The caller decides how to store and clip the result.

use std::sync::LazyLock;

use regex::RegexSet;

use crate::py;

const MIN_INPUT_CHARS: usize = 4000;
const CONTEXT_BEFORE: usize = 3;
const CONTEXT_AFTER: usize = 8;
const TAIL_LINES: usize = 20;

// Match an error token on word boundaries so a passing run that mentions a crate or test named `*error*` does
// not keep every line. Real failures use `error:`, `error[...]`, or standalone "Error:" in npm logs.
static MARKERS: LazyLock<Option<RegexSet>> = LazyLock::new(|| {
    RegexSet::new([
        r"(?i)\berror\b",
        r"\bFAILED\b",
        r"(?i)\bfailed\b",
        r"\bpanicked\b",
        r"Traceback",
        r"\bassert\b",
        r"^\s*E ",
        r"^---- ",
        r"test result:",
        r"\b\d+ passed\b",
        r"\b\d+ failed\b",
        r"\bTests:",
        r"warning: \d+ warnings?",
        r"\bexit status\b",
        r"\bexit code\b",
    ])
    .ok()
});

/// `shlex.split(posix=True)`; `None` where it raises.
pub(crate) fn shlex_split(text: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\r' | '\n' => out.extend(word.take()),
            '#' if word.is_none() => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        break;
                    }
                }
            }
            '\\' => word.get_or_insert_default().push(chars.next()?),
            '\'' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => w.push(c),
                    }
                }
            }
            '"' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => {
                            let next = chars.next()?;
                            if !matches!(next, '"' | '\\') {
                                w.push('\\');
                            }
                            w.push(next);
                        }
                        c => w.push(c),
                    }
                }
            }
            c => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    Some(out)
}

fn assignment(token: &str) -> bool {
    token.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn recognize(tokens: &[String]) -> bool {
    let tokens: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let n = tokens.len();
    let mut i = 0;
    while i < n {
        let tok = tokens[i];
        if tok.is_empty()
            || matches!(tok, "|" | "||" | "&&" | ";" | "2>&1" | "1>&2" | "&>")
            || ["1>", "2>", "<", ">"].iter().any(|p| tok.starts_with(p))
        {
            break;
        }
        if assignment(tok) || matches!(tok, "env" | "time" | "command") {
            i += 1;
        } else if tok == "cd" {
            i += 1;
            while i < n && !matches!(tokens[i], "&&" | ";" | "|" | "||") {
                i += 1;
            }
            if i < n && tokens[i] == "&&" {
                i += 1;
                continue;
            }
            break;
        } else if tok == "uv" && i + 1 < n && tokens[i + 1] == "run" {
            i += 2;
        } else if tok == "npx" {
            i += 1;
            while i < n && tokens[i].starts_with('-') {
                i += 1;
            }
        } else {
            break;
        }
    }
    let Some(&cmd) = tokens.get(i) else { return false };
    let base = cmd.rsplit('/').next().unwrap_or(cmd);
    let args = &tokens[i + 1..];
    let first = args.first().copied().unwrap_or("");
    let second = args.get(1).copied();
    if base == "cargo" {
        return matches!(first, "test" | "build" | "check" | "clippy" | "nextest");
    }
    if matches!(base, "pytest" | "vitest" | "jest" | "tsc") {
        return true;
    }
    if matches!(base, "python" | "python3") {
        return first == "-m" && second == Some("pytest");
    }
    match cmd {
        "npm" | "pnpm" | "yarn" => first == "test" || (first == "run" && second == Some("build")),
        "go" => first == "test",
        "make" => true,
        "nexus" | "scripts/nexus" | "./scripts/nexus" => first == "check",
        _ => false,
    }
}

/// The filtered output, or `None` when not a recognized command, the output is short, or nothing matched.
pub fn filter_build_output(command: &str, text: &str) -> Option<String> {
    if py::len(text) <= MIN_INPUT_CHARS {
        return None;
    }
    let tokens = shlex_split(command)
        .unwrap_or_else(|| command.split_whitespace().map(str::to_owned).collect());
    if !recognize(&tokens) {
        return None;
    }
    let markers = MARKERS.as_ref()?;
    let lines = py::splitlines(text);
    let total = lines.len();
    let mut windows: Vec<(usize, usize)> = (0..total)
        .filter(|&i| markers.is_match(lines[i]))
        .map(|i| (i.saturating_sub(CONTEXT_BEFORE), (total - 1).min(i + CONTEXT_AFTER)))
        .collect();
    if windows.is_empty() {
        return None;
    }
    windows.push((total.saturating_sub(TAIL_LINES), total - 1));
    windows.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in windows {
        match merged.last_mut() {
            Some(last) if start <= last.1 + 1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    let mut out: Vec<String> = Vec::new();
    let mut cursor = 0;
    for (start, end) in merged {
        if start > cursor {
            out.push(format!("… [{} lines omitted]", start - cursor));
        }
        out.extend(lines[start..=end].iter().map(|l| (*l).to_owned()));
        cursor = end + 1;
    }
    if cursor < total {
        out.push(format!("… [{} lines omitted]", total - cursor));
    }
    Some(out.join("\n"))
}
