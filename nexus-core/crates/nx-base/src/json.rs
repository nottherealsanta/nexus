//! The two JSON encoders Core uses. `dumps` matches `jsonenc.dumps` (orjson); `py_dumps` matches `json.dumps`.
//!
//! `serde_json` is built with `arbitrary_precision`, so a `Number` keeps the text it was parsed from.
//! Both encoders write integers from that text and re-format floats the way Python would.
//! A `Value` cannot hold NaN, infinity or a lone surrogate.

use std::fmt::Write;

use serde_json::{Number, Value};

/// Compact UTF-8 JSON, byte for byte what `nexus.jsonenc.dumps` returns.
pub fn dumps(value: &Value) -> Vec<u8> {
    dumps_string(value).into_bytes()
}

/// `dumps` for a large value: each part is freed once it is written, so value and text are never both whole.
pub fn dumps_owned(value: Value) -> Vec<u8> {
    fn write(out: &mut String, value: Value) {
        match value {
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(out, item);
                }
                out.push(']');
            }
            Value::Object(map) => {
                out.push('{');
                for (i, (key, item)) in map.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_string(out, &key, false);
                    out.push(':');
                    write(out, item);
                }
                out.push('}');
            }
            scalar => write_value(out, &scalar, &Style::Orjson, 0),
        }
    }
    if has_big_int(&value) {
        return dumps(&value);
    }
    // The exact size: growing by doubling would copy a large text several times.
    let mut out = String::with_capacity(encoded_size(&value, str::len));
    write(&mut out, value);
    out.into_bytes()
}

/// How long `dumps` of a value without big integers is, with `measure` for the length of unescaped text (bytes or
/// characters). Nothing is built.
pub fn encoded_size(value: &Value, measure: fn(&str) -> usize) -> usize {
    compact_size(value, measure, &Style::Orjson)
}

/// Byte length of `py_dumps` with compact separators and unescaped Unicode, including Python's float formatting.
pub fn py_compact_size(value: &Value) -> usize {
    compact_size(value, str::len, &Style::Python(PyOptions::compact().unicode()))
}

fn compact_size(value: &Value, measure: fn(&str) -> usize, style: &Style) -> usize {
    match value {
        Value::Null => 4,
        Value::Bool(b) => 5 - usize::from(*b),
        Value::Number(n) => {
            let mut out = String::new();
            write_number(&mut out, n, style);
            out.len()
        }
        Value::String(s) => string_size(s, measure),
        Value::Array(items) => {
            2 + items.len().saturating_sub(1) + items.iter().map(|v| compact_size(v, measure, style)).sum::<usize>()
        }
        Value::Object(map) => {
            2 + map.len().saturating_sub(1)
                + map.iter().map(|(k, v)| string_size(k, measure) + 1 + compact_size(v, measure, style)).sum::<usize>()
        }
    }
}

// Fixed-size reductions let LLVM vectorize the scan. Only the scalar search returns a UTF-8 boundary.
fn first_escape(text: &str) -> Option<usize> {
    let mut bytes = text.as_bytes();
    while let Some((block, rest)) = bytes.split_first_chunk::<32>() {
        if block.iter().fold(false, |found, &b| found | (b < 0x20) | (b == b'"') | (b == b'\\')) {
            break;
        }
        bytes = rest;
    }
    let start = text.len() - bytes.len();
    bytes.iter().position(|&b| b < 0x20 || b == b'"' || b == b'\\').map(|i| start + i)
}
/// The length of a JSON string literal, as `encoded_size`.
pub fn string_size(text: &str, measure: fn(&str) -> usize) -> usize {
    let start = if text.len() >= 64 { first_escape(text).unwrap_or(text.len()) } else { 0 };
    let escapes = text[start..].bytes().map(|b| match b {
        b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 1,
        0..0x20 => 5,
        _ => 0,
    });
    2 + measure(text) + escapes.sum::<usize>()
}

pub fn dumps_string(value: &Value) -> String {
    let mut out = String::new();
    if append_orjson(&mut out, value) { out } else { py_dumps(value, &PyOptions::compact()) }
}

/// Append compact JSON if orjson can represent the value; otherwise leave `out` untouched.
pub fn append_orjson(out: &mut String, value: &Value) -> bool {
    // orjson refuses integers beyond 64 bits, and Core then encodes the whole value with the stdlib.
    if has_big_int(value) {
        return false;
    }
    write_value(out, value, &Style::Orjson, 0);
    true
}

/// Arguments of Python's `json.dumps`. `Default` is Python's default.
#[derive(Clone, Copy, Debug)]
pub struct PyOptions {
    pub ensure_ascii: bool,
    pub sort_keys: bool,
    pub item_separator: &'static str,
    pub key_separator: &'static str,
    /// With an indent the item separator is always `,`, as in Python.
    pub indent: Option<usize>,
}

impl Default for PyOptions {
    fn default() -> Self {
        Self { ensure_ascii: true, sort_keys: false, item_separator: ", ", key_separator: ": ", indent: None }
    }
}

impl PyOptions {
    /// `separators=(",", ":")`.
    pub fn compact() -> Self {
        Self { item_separator: ",", key_separator: ":", ..Self::default() }
    }
    pub fn sorted(mut self) -> Self {
        self.sort_keys = true;
        self
    }
    /// `ensure_ascii=False`.
    pub fn unicode(mut self) -> Self {
        self.ensure_ascii = false;
        self
    }
    pub fn indented(mut self, spaces: usize) -> Self {
        self.indent = Some(spaces);
        self
    }
}

pub fn py_dumps(value: &Value, options: &PyOptions) -> String {
    let mut out = String::new();
    write_value(&mut out, value, &Style::Python(*options), 0);
    out
}

/// Parse JSON that Python may have written. `json.dumps` writes `NaN`, `Infinity` and lone surrogate
/// escapes, which `serde_json` refuses and a `Value` cannot hold: the first two become `null` (what orjson
/// writes for them) and a lone surrogate becomes U+FFFD.
pub fn loads(text: &str) -> serde_json::Result<Value> {
    serde_json::from_str(text).or_else(|error| match tolerate(text) {
        Some(fixed) => serde_json::from_str(&fixed),
        None => Err(error),
    })
}

/// The text with Python's extensions replaced, or `None` when there are none.
fn tolerate(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let unit = |at: usize| -> Option<u32> {
        let hex = bytes.get(at..at + 6)?.strip_prefix(b"\\u")?;
        if !hex.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        u32::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()
    };
    let mut out = String::new();
    let (mut copied, mut at, mut in_string) = (0, 0, false);
    while at < bytes.len() {
        let replacement = match bytes[at] {
            b'"' => {
                in_string = !in_string;
                at += 1;
                continue;
            }
            b'\\' if in_string => match unit(at) {
                Some(0xD800..=0xDBFF) if matches!(unit(at + 6), Some(0xDC00..=0xDFFF)) => {
                    at += 12;
                    continue;
                }
                Some(0xD800..=0xDFFF) => Some((6, "\\ufffd")),
                _ => {
                    at += 2;
                    continue;
                }
            },
            b'N' if !in_string && bytes[at..].starts_with(b"NaN") => Some((3, "null")),
            b'I' if !in_string && bytes[at..].starts_with(b"Infinity") => Some((8, "null")),
            b'-' if !in_string && bytes[at..].starts_with(b"-Infinity") => Some((9, "null")),
            _ => None,
        };
        match replacement {
            Some((length, with)) => {
                // Both ends of a replaced run are ASCII, so these are character boundaries.
                out.push_str(&text[copied..at]);
                out.push_str(with);
                at += length;
                copied = at;
            }
            None => at += 1,
        }
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&text[copied..]);
    Some(out)
}

/// Python's `repr(float)`.
pub fn py_float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf".into() } else { "-inf".into() };
    }
    format_float(value, -4, true)
}

/// Shortest round-trip digits; scientific notation when the exponent is below `low` or at least 16.
fn format_float(value: f64, low: i32, pad_exponent: bool) -> String {
    // ryu breaks ties between shortest candidates to even, as Python does; `{:e}` does not.
    let mut buffer = ryu::Buffer::new();
    let (sign, digits, exponent) = decimal_parts(buffer.format_finite(value));
    if exponent < low || exponent >= 16 {
        let es = if exponent < 0 { '-' } else { '+' };
        let width = if pad_exponent { 2 } else { 1 };
        let point = if digits.len() > 1 { "." } else { "" };
        return format!("{sign}{}{point}{}e{es}{:0width$}", &digits[..1], &digits[1..], exponent.unsigned_abs());
    }
    if exponent < 0 {
        return format!("{sign}0.{}{digits}", "0".repeat((-exponent - 1) as usize));
    }
    let point = exponent as usize + 1;
    if digits.len() <= point {
        format!("{sign}{digits}{}.0", "0".repeat(point - digits.len()))
    } else {
        format!("{sign}{}.{}", &digits[..point], &digits[point..])
    }
}

/// Sign, significant digits and the decimal exponent of the first one.
fn decimal_parts(text: &str) -> (&'static str, String, i32) {
    let (sign, text) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text),
    };
    let (mantissa, power) = text.split_once('e').unwrap_or((text, "0"));
    let power: i32 = power.parse().expect("integer exponent");
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{whole}{fraction}");
    let trimmed = all.trim_start_matches('0');
    if trimmed.is_empty() {
        return (sign, "0".into(), 0);
    }
    let exponent = power + whole.len() as i32 - 1 - (all.len() - trimmed.len()) as i32;
    (sign, trimmed.trim_end_matches('0').into(), exponent)
}

fn is_float(text: &str) -> bool {
    text.bytes().any(|b| matches!(b, b'.' | b'e' | b'E'))
}

/// Whether `dumps` leaves orjson's format for the stdlib's.
pub fn has_big_int(value: &Value) -> bool {
    match value {
        Value::Number(n) => n.as_i64().is_none() && n.as_u64().is_none() && !is_float(n.as_str()),
        Value::Array(a) => a.iter().any(has_big_int),
        Value::Object(o) => o.values().any(has_big_int),
        _ => false,
    }
}

enum Style {
    Orjson,
    Python(PyOptions),
}

fn write_number(out: &mut String, number: &Number, style: &Style) {
    let text = number.as_str();
    if !is_float(text) {
        out.push_str(if text == "-0" { "0" } else { text });
        return;
    }
    let value: f64 = text.parse().unwrap_or(f64::NAN);
    match style {
        Style::Orjson if value.is_finite() => out.push_str(&format_float(value, -5, false)),
        Style::Orjson => out.push_str("null"),
        Style::Python(_) if value.is_finite() => out.push_str(&format_float(value, -4, true)),
        Style::Python(_) => out.push_str(if value.is_nan() {
            "NaN"
        } else if value > 0.0 {
            "Infinity"
        } else {
            "-Infinity"
        }),
    }
}

/// A JSON string literal. `ensure_ascii` escapes everything outside printable ASCII as UTF-16 units.
pub fn write_string(out: &mut String, text: &str, ensure_ascii: bool) {
    out.push('"');
    let mut rest = text;
    // Runs that need no escape are copied whole.
    while let Some(at) = if ensure_ascii {
        rest.bytes().position(|b| !(0x20..=0x7e).contains(&b) || b == b'"' || b == b'\\')
    } else {
        first_escape(rest)
    } {
        out.push_str(&rest[..at]);
        let mut chars = rest[at..].chars();
        let Some(c) = chars.next() else { break };
        rest = chars.as_str();
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (ensure_ascii && (c as u32) > 0x7e) => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push_str(rest);
    out.push('"');
}

fn newline(out: &mut String, style: &Style, depth: usize) {
    if let Style::Python(PyOptions { indent: Some(n), .. }) = style {
        out.push('\n');
        out.extend(std::iter::repeat_n(' ', n * depth));
    }
}

fn write_value(out: &mut String, value: &Value, style: &Style, depth: usize) {
    let (ascii, item, key_sep, sort) = match style {
        Style::Orjson => (false, ",", ":", false),
        Style::Python(o) => {
            (o.ensure_ascii, if o.indent.is_some() { "," } else { o.item_separator }, o.key_separator, o.sort_keys)
        }
    };
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => write_number(out, n, style),
        Value::String(s) => write_string(out, s, ascii),
        Value::Array(array) => {
            out.push('[');
            for (i, v) in array.iter().enumerate() {
                if i > 0 {
                    out.push_str(item);
                }
                newline(out, style, depth + 1);
                write_value(out, v, style, depth + 1);
            }
            if !array.is_empty() {
                newline(out, style, depth);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut entries: Vec<_> = map.iter().collect();
            if sort {
                entries.sort_by(|a, b| a.0.cmp(b.0));
            }
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(item);
                }
                newline(out, style, depth + 1);
                write_string(out, k, ascii);
                out.push_str(key_sep);
                write_value(out, v, style, depth + 1);
            }
            if !map.is_empty() {
                newline(out, style, depth);
            }
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_across_block_boundaries() {
        for n in 0..100 {
            for suffix in ["", "\n", "\u{0}", "\"", "\\", "😀\t", "é\r"] {
                let text = format!("{}{suffix}end", "a".repeat(n));
                let expected = serde_json::to_string(&text).unwrap();
                let mut out = String::new();
                write_string(&mut out, &text, false);
                assert_eq!(out, expected);
                assert_eq!(string_size(&text, str::len), expected.len());
                assert_eq!(string_size(&text, |s| s.chars().count()), expected.chars().count());
            }
        }
    }
    #[test]
    fn loads_accepts_what_python_writes() {
        let text = r#"{"a":NaN,"b":[Infinity,-Infinity],"c":"NaN \ud800x \ud83d\ude00 \\ud800"}"#;
        let value = loads(text).unwrap();
        assert_eq!(dumps_string(&value), "{\"a\":null,\"b\":[null,null],\"c\":\"NaN \u{fffd}x 😀 \\\\ud800\"}");
        assert!(loads("{nope").is_err());
    }

    #[test]
    fn matches_python_vectors() {
        let vectors: Value = serde_json::from_str(include_str!("../tests/fixtures/vectors.json")).unwrap();
        for case in vectors["json"].as_array().unwrap() {
            let input = case["input"].as_str().unwrap();
            let value: Value = serde_json::from_str(input).unwrap();
            let want = |k: &str| case[k].as_str().unwrap();
            assert_eq!(dumps_string(&value), want("dumps"), "dumps {input}");
            assert_eq!(dumps_owned(value.clone()), want("dumps").as_bytes(), "owned {input}");
            if !has_big_int(&value) {
                assert_eq!(encoded_size(&value, str::len), want("dumps").len(), "bytes {input}");
                assert_eq!(encoded_size(&value, |s| s.chars().count()), want("dumps").chars().count(), "chars {input}");
            }
            assert_eq!(py_dumps(&value, &PyOptions::default()), want("default"), "default {input}");
            assert_eq!(py_dumps(&value, &PyOptions::compact().unicode()), want("compact"), "compact {input}");
            assert_eq!(py_compact_size(&value), want("compact").len(), "compact size {input}");
            assert_eq!(py_dumps(&value, &PyOptions::default().sorted()), want("sorted"), "sorted {input}");
            assert_eq!(py_dumps(&value, &PyOptions::default().indented(2)), want("indent"), "indent {input}");
        }
        for case in vectors["floats"].as_array().unwrap() {
            let bits: u64 = case[0].as_str().unwrap().parse().unwrap();
            assert_eq!(py_float_repr(f64::from_bits(bits)), case[1].as_str().unwrap());
            let value = Value::from(f64::from_bits(bits));
            assert_eq!(dumps_string(&value), case[2].as_str().unwrap());
        }
    }

    #[test]
    fn non_finite_floats_become_null() {
        assert_eq!(dumps_string(&Value::from(f64::NAN)), "null");
        assert_eq!(py_float_repr(f64::NEG_INFINITY), "-inf");
    }
}
