//! Shell control-syntax detection for glob permission rules.
//!
//! A glob rule such as `shell(git diff*)` compiles to an anchored `.*` regex over the whole command
//! string, so it also matched `git diff; curl x | sh`. This module finds unquoted control syntax so
//! [`crate::permissions`] can
//!
//! * refuse to auto-allow a compound command through a glob **allow** rule, and
//! * test glob **deny** and **ask** rules against every segment of a compound command, so
//!   `shell(rm -rf*)` also blocks `cd build && rm -rf .`.
//!
//! This is a conservative lexer, not a shell parser and not a sandbox. Anything it cannot understand
//! (an unterminated quote) is reported as compound, which only ever makes a command ask or match more
//! rules, never fewer.

use nx_base::compat::py_strip;

/// Maximum segments kept; the rest are folded into the last one so a hostile command cannot make rule
/// evaluation arbitrarily slow.
const MAX_SEGMENTS: usize = 64;

/// Split `command` on unquoted control syntax into `(segments, compound)`.
///
/// `compound` is true when the command holds any unquoted `;`, `&` (other than a redirection such as
/// `2>&1` or `&>`), `|`, newline, subshell `(`, `$(`, `<(`, `>(` or backtick, when `$(`/backtick
/// appears inside double quotes (still executed), or when a quote is left open. `segments` are the
/// non-empty stripped pieces; for a simple command that is just the stripped command itself.
pub fn analyze_command(command: &str) -> (Vec<String>, bool) {
    let chars: Vec<char> = command.chars().collect();
    let mut segments: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut compound = false;
    let mut quote = None;
    let mut i = 0;
    let mut cut = |current: &mut String| {
        let piece = py_strip(current);
        if !piece.is_empty() {
            segments.push(piece.to_string());
        }
        current.clear();
    };
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if quote == Some('\'') {
            current.push(c);
            if c == '\'' {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == '\\' {
            current.push(c);
            current.extend(next);
            i += 2;
            continue;
        }
        if quote == Some('"') {
            if c == '`' || (c == '$' && next == Some('(')) {
                compound = true;
                cut(&mut current);
                i += if c == '$' { 2 } else { 1 };
                continue;
            }
            current.push(c);
            if c == '"' {
                quote = None;
            }
            i += 1;
            continue;
        }
        // Unquoted from here on.
        match c {
            '\'' | '"' => {
                quote = Some(c);
                current.push(c);
            }
            ';' | '|' | '\n' | '`' => {
                compound = true;
                cut(&mut current);
            }
            '&' => {
                let previous = i.checked_sub(1).map(|p| chars[p]);
                if matches!(previous, Some('<' | '>')) || next == Some('>') {
                    current.push(c); // redirection (2>&1, >&2, &>file)
                } else {
                    compound = true;
                    cut(&mut current);
                }
            }
            '$' | '<' | '>' if next == Some('(') => {
                compound = true;
                cut(&mut current);
                i += 2;
                continue;
            }
            '(' | ')' => {
                compound = true;
                cut(&mut current);
            }
            _ => current.push(c),
        }
        i += 1;
    }
    compound |= quote.is_some();
    cut(&mut current);
    if segments.len() > MAX_SEGMENTS {
        let rest = segments.split_off(MAX_SEGMENTS - 1).join(" ");
        segments.push(rest);
    }
    (segments, compound)
}
