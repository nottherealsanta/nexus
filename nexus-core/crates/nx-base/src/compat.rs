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
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    if text.bytes().all(|b| (0x20..=0x7e).contains(&b) && b != b'\\' && b != quote as u8) {
        out.push_str(text);
        out.push(quote);
        return out;
    }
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

/// Python's `sum` of floats (3.12 and later): rounding errors are carried along (Neumaier), so prices that add up to
/// `0.018228` do not become `0.018227999999999998`.
pub fn py_sum(values: impl IntoIterator<Item = f64>) -> f64 {
    let (mut total, mut lost) = (0.0_f64, 0.0_f64);
    for value in values {
        let next = total + value;
        lost += if total.abs() >= value.abs() { (total - next) + value } else { (value - next) + total };
        total = next;
    }
    if lost != 0.0 && lost.is_finite() { total + lost } else { total }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sums_match_python() {
        let cases: &[(&[f64], f64)] = &[
            (&[0.01012, 0.008008, 0.0001], 0.018228),
            (&[0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1], 1.0),
            (&[1e+16, 1.0, -1e+16], 1.0),
            (&[], 0.0),
            (&[1.0, 1e+100, 1.0, -1e+100], 2.0),
            (&[0.134364, 0.847434, 0.763775, 0.255069, 0.495435], 2.496077),
            (&[0.449491, 0.651593, 0.788723, 0.09386, 0.028347], 2.0120139999999997),
            (&[0.835765, 0.432767, 0.76228, 0.002106, 0.445387], 2.4783049999999998),
            (&[0.72154, 0.228762, 0.945271, 0.901427, 0.03059], 2.82759),
        ];
        for (values, sum) in cases {
            assert_eq!(super::py_sum(values.iter().copied()), *sum, "{values:?}");
        }
    }

    #[test]
    fn fnmatch_matches_python_vectors() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!("../tests/fixtures/vectors.json")).unwrap();
        for case in vectors["fnmatch"].as_array().unwrap() {
            let (name, pattern) = (case[0].as_str().unwrap(), case[1].as_str().unwrap());
            assert_eq!(super::fnmatchcase(name, pattern), case[2].as_bool().unwrap(), "{name:?} {pattern:?}");
        }
    }
}
