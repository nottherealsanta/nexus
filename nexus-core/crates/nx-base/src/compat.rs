//! Python behaviour that Core relies on.

/// `fnmatch.fnmatchcase`: `*`, `?`, `[seq]`, `[!seq]`; `*` also matches `/`.
pub fn fnmatchcase(name: &str, pattern: &str) -> bool {
    let name: Vec<char> = name.chars().collect();
    let pattern: Vec<char> = pattern.chars().collect();
    let (mut n, mut p) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if pattern.get(p) == Some(&'*') {
            star = Some((p, n));
            p += 1;
            continue;
        }
        if let Some(next) = match_one(&pattern, p, name[n]) {
            p = next;
            n += 1;
        } else if let Some((sp, sn)) = star {
            p = sp + 1;
            n = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// Match one non-`*` element at `p`; the index after it on success.
fn match_one(pattern: &[char], p: usize, c: char) -> Option<usize> {
    match *pattern.get(p)? {
        '?' => Some(p + 1),
        '[' => {
            let negated = pattern.get(p + 1) == Some(&'!');
            let start = p + 1 + usize::from(negated);
            // A `]` first in the set is literal; with no closing `]`, `[` is literal.
            let Some(end) = (start + 1..pattern.len()).find(|&i| pattern[i] == ']') else {
                return (c == '[').then_some(p + 1);
            };
            let set = &pattern[start..end];
            let mut i = 0;
            let mut hit = false;
            while i < set.len() {
                if i + 2 < set.len() && set[i + 1] == '-' {
                    hit |= set[i] <= c && c <= set[i + 2];
                    i += 3;
                } else {
                    hit |= set[i] == c;
                    i += 1;
                }
            }
            (hit != negated).then_some(end + 1)
        }
        literal => (literal == c).then_some(p + 1),
    }
}

/// Python's `str.isspace` for one character (also the four information separators).
pub fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// `str.strip()`.
pub fn py_strip(text: &str) -> &str {
    text.trim_matches(is_py_space)
}

/// `repr(str)`. Printability beyond ASCII covers controls, spaces and the common format characters.
pub fn py_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut out = String::from(quote);
    for c in text.chars() {
        let hidden = c.is_control()
            || (c != ' ' && c.is_whitespace())
            || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{feff}');
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => out.extend(['\\', c]),
            c if hidden && (c as u32) <= 0xff => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if hidden => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn fnmatch_matches_python_vectors() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!("../tests/fixtures/vectors.json")).unwrap();
        for case in vectors["fnmatch"].as_array().unwrap() {
            let (name, pattern) = (case[0].as_str().unwrap(), case[1].as_str().unwrap());
            assert_eq!(super::fnmatchcase(name, pattern), case[2].as_bool().unwrap(), "{name:?} {pattern:?}");
        }
    }
}
