//! Python behaviour the tools depend on: `splitlines`, `repr` and `difflib`.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use serde_json::Value;

fn is_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// `str.splitlines(keepends=True)`.
pub fn splitlines_keep(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut chars) = (0, text.char_indices().peekable());
    while let Some((i, c)) = chars.next() {
        if is_break(c) {
            let mut end = i + c.len_utf8();
            if c == '\r' && chars.peek().is_some_and(|&(_, n)| n == '\n') {
                chars.next();
                end += 1;
            }
            out.push(&text[start..end]);
            start = end;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// A line without the ending `splitlines` would drop.
pub fn strip_end(line: &str) -> &str {
    if let Some(rest) = line.strip_suffix("\r\n") {
        return rest;
    }
    match line.chars().next_back() {
        Some(c) if is_break(c) => &line[..line.len() - c.len_utf8()],
        _ => line,
    }
}

pub fn splitlines(text: &str) -> Vec<&str> {
    splitlines_keep(text).into_iter().map(strip_end).collect()
}

/// `len(str)`.
pub fn len(text: &str) -> usize {
    text.chars().count()
}

/// `text[:n]`.
pub fn head(text: &str, n: usize) -> &str {
    text.char_indices().nth(n).map_or(text, |(i, _)| &text[..i])
}

/// `text[-n:]`.
pub fn tail(text: &str, n: usize) -> &str {
    let total = len(text);
    if total <= n {
        return text;
    }
    text.char_indices().nth(total - n).map_or("", |(i, _)| &text[i..])
}

/// `f"{n:,}"`.
pub fn commas(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `f"{x:g}"` for the second and limit values that appear in messages.
pub fn g(value: f64) -> String {
    let exponent = if value == 0.0 { 0 } else { value.abs().log10().floor() as i32 };
    if !(-4..6).contains(&exponent) {
        let text = format!("{value:.5e}");
        let (mantissa, exp) = text.split_once('e').unwrap_or((&text, "0"));
        let mantissa =
            if mantissa.contains('.') { mantissa.trim_end_matches('0').trim_end_matches('.') } else { mantissa };
        let exp: i32 = exp.parse().unwrap_or(0);
        return format!("{mantissa}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs());
    }
    let text = format!("{value:.*}", (5 - exponent).max(0) as usize);
    if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_owned() } else { text }
}

pub fn repr_str(text: &str) -> String {
    nx_base::compat::py_repr(text)
}

/// `repr` of a parsed JSON value, as Python shows the dict or list it loaded.
pub fn repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => {
            let text = n.to_string();
            if text.contains(['.', 'e', 'E']) {
                nx_base::json::py_float_repr(n.as_f64().unwrap_or(f64::INFINITY))
            } else {
                text
            }
        }
        Value::String(s) => repr_str(s),
        Value::Array(items) => format!("[{}]", items.iter().map(repr).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter().map(|(k, v)| format!("{}: {}", repr_str(k), repr(v))).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// `difflib.SequenceMatcher` without junk, with its "popular element" heuristic.
pub struct Matcher<'a, T> {
    a: &'a [T],
    b: &'a [T],
    b2j: HashMap<&'a T, Vec<usize>>,
}

type Opcode = (&'static str, usize, usize, usize, usize);

impl<'a, T: Eq + Hash> Matcher<'a, T> {
    pub fn new(a: &'a [T], b: &'a [T]) -> Self {
        let mut b2j: HashMap<&T, Vec<usize>> = HashMap::new();
        for (j, item) in b.iter().enumerate() {
            b2j.entry(item).or_default().push(j);
        }
        if b.len() >= 200 {
            let limit = b.len() / 100 + 1;
            b2j.retain(|_, places| places.len() <= limit);
        }
        Self { a, b, b2j }
    }

    fn longest(&self, alo: usize, ahi: usize, blo: usize, bhi: usize) -> (usize, usize, usize) {
        let (mut besti, mut bestj, mut size) = (alo, blo, 0);
        let mut lengths: HashMap<usize, usize> = HashMap::new();
        for i in alo..ahi {
            let mut next = HashMap::new();
            for &j in self.b2j.get(&self.a[i]).map_or(&[][..], Vec::as_slice) {
                if j < blo {
                    continue;
                }
                if j >= bhi {
                    break;
                }
                let k = j.checked_sub(1).and_then(|p| lengths.get(&p)).copied().unwrap_or(0) + 1;
                next.insert(j, k);
                if k > size {
                    (besti, bestj, size) = (i + 1 - k, j + 1 - k, k);
                }
            }
            lengths = next;
        }
        while besti > alo && bestj > blo && self.a[besti - 1] == self.b[bestj - 1] {
            (besti, bestj, size) = (besti - 1, bestj - 1, size + 1);
        }
        while besti + size < ahi && bestj + size < bhi && self.a[besti + size] == self.b[bestj + size] {
            size += 1;
        }
        (besti, bestj, size)
    }

    fn blocks(&self) -> Vec<(usize, usize, usize)> {
        let mut queue = vec![(0, self.a.len(), 0, self.b.len())];
        let mut found = Vec::new();
        while let Some((alo, ahi, blo, bhi)) = queue.pop() {
            let (i, j, k) = self.longest(alo, ahi, blo, bhi);
            if k > 0 {
                found.push((i, j, k));
                if alo < i && blo < j {
                    queue.push((alo, i, blo, j));
                }
                if i + k < ahi && j + k < bhi {
                    queue.push((i + k, ahi, j + k, bhi));
                }
            }
        }
        found.sort_unstable();
        let mut merged: Vec<(usize, usize, usize)> = Vec::new();
        for (i, j, k) in found {
            match merged.last_mut() {
                Some(last) if last.0 + last.2 == i && last.1 + last.2 == j => last.2 += k,
                _ => merged.push((i, j, k)),
            }
        }
        merged.push((self.a.len(), self.b.len(), 0));
        merged
    }

    pub fn ratio(&self) -> f64 {
        let total = self.a.len() + self.b.len();
        if total == 0 {
            return 1.0;
        }
        2.0 * self.blocks().iter().map(|b| b.2).sum::<usize>() as f64 / total as f64
    }

    fn opcodes(&self) -> Vec<Opcode> {
        let (mut i, mut j, mut out) = (0, 0, Vec::new());
        for (ai, bj, size) in self.blocks() {
            let tag = match (i < ai, j < bj) {
                (true, true) => "replace",
                (true, false) => "delete",
                (false, true) => "insert",
                _ => "",
            };
            if !tag.is_empty() {
                out.push((tag, i, ai, j, bj));
            }
            (i, j) = (ai + size, bj + size);
            if size > 0 {
                out.push(("equal", ai, i, bj, j));
            }
        }
        out
    }

    fn grouped(&self) -> Vec<Vec<Opcode>> {
        const N: usize = 3;
        let mut codes = self.opcodes();
        if codes.is_empty() {
            codes.push(("equal", 0, 1, 0, 1));
        }
        if let Some(c) = codes.first_mut().filter(|c| c.0 == "equal") {
            (c.1, c.3) = (c.1.max(c.2.saturating_sub(N)), c.3.max(c.4.saturating_sub(N)));
        }
        if let Some(c) = codes.last_mut().filter(|c| c.0 == "equal") {
            (c.2, c.4) = (c.2.min(c.1 + N), c.4.min(c.3 + N));
        }
        let (mut groups, mut group) = (Vec::new(), Vec::new());
        for (tag, mut i1, i2, mut j1, j2) in codes {
            if tag == "equal" && i2 - i1 > 2 * N {
                group.push((tag, i1, i2.min(i1 + N), j1, j2.min(j1 + N)));
                groups.push(std::mem::take(&mut group));
                (i1, j1) = (i1.max(i2.saturating_sub(N)), j1.max(j2.saturating_sub(N)));
            }
            group.push((tag, i1, i2, j1, j2));
        }
        if !group.is_empty() && !(group.len() == 1 && group[0].0 == "equal") {
            groups.push(group);
        }
        groups
    }
}

/// `difflib.unified_diff(a, b, from, to, lineterm="")`.
pub fn unified_diff(a: &[&str], b: &[&str], from: &str, to: &str) -> Vec<String> {
    let range = |start: usize, stop: usize| {
        let length = stop - start;
        match length {
            1 => format!("{}", start + 1),
            0 => format!("{start},0"),
            _ => format!("{},{length}", start + 1),
        }
    };
    let mut out = Vec::new();
    for group in Matcher::new(a, b).grouped() {
        if out.is_empty() {
            out.push(format!("--- {from}"));
            out.push(format!("+++ {to}"));
        }
        let (Some(first), Some(last)) = (group.first(), group.last()) else { continue };
        out.push(format!("@@ -{} +{} @@", range(first.1, last.2), range(first.3, last.4)));
        for &(tag, i1, i2, j1, j2) in &group {
            if tag == "equal" {
                out.extend(a[i1..i2].iter().map(|line| format!(" {line}")));
                continue;
            }
            if tag != "insert" {
                out.extend(a[i1..i2].iter().map(|line| format!("-{line}")));
            }
            if tag != "delete" {
                out.extend(b[j1..j2].iter().map(|line| format!("+{line}")));
            }
        }
    }
    out
}

/// `difflib.get_close_matches`.
pub fn close_matches<'a>(
    word: &str,
    possibilities: impl IntoIterator<Item = &'a str>,
    n: usize,
    cutoff: f64,
) -> Vec<&'a str> {
    let b: Vec<char> = word.chars().collect();
    let letters: HashSet<char> = b.iter().copied().collect();
    let mut scored: Vec<(f64, &str)> = Vec::new();
    for candidate in possibilities {
        let a: Vec<char> = candidate.chars().collect();
        // The cheap upper bounds first, as difflib does.
        let total = (a.len() + b.len()).max(1) as f64;
        if 2.0 * (a.len().min(b.len()) as f64) / total < cutoff
            || 2.0 * (a.iter().filter(|c| letters.contains(c)).count() as f64) / total < cutoff
        {
            continue;
        }
        let ratio = Matcher::new(&a, &b).ratio();
        if ratio >= cutoff {
            scored.push((ratio, candidate));
        }
    }
    scored.sort_by(|x, y| y.0.total_cmp(&x.0).then_with(|| y.1.cmp(x.1)));
    scored.into_iter().take(n).map(|(_, s)| s).collect()
}
