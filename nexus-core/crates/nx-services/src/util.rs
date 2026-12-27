//! Small Python-compatible helpers.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use nx_base::compat::{py_repr, py_strip};
use serde_json::{Number, Value};

/// `time.time()`, injectable so tests drive time.
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(nx_base::time::now)
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The value of a Unicode decimal digit (`\d`). Digit blocks are runs of ten starting at zero.
pub(crate) fn decimal_digit(c: char) -> Option<u32> {
    static DIGIT: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\A\d\z").ok());
    if c.is_ascii() {
        return c.to_digit(10);
    }
    let is_digit = |c: u32| {
        char::from_u32(c).is_some_and(|c| DIGIT.as_ref().is_some_and(|d| d.is_match(c.encode_utf8(&mut [0; 4]))))
    };
    if !is_digit(c as u32) {
        return None;
    }
    let mut first = c as u32;
    while first > 0 && is_digit(first - 1) {
        first -= 1;
    }
    Some((c as u32 - first) % 10)
}

/// `int(text)`: surrounding space, a sign and single underscores between digits. None also when it exceeds i64.
pub(crate) fn py_int(text: &str) -> Option<i64> {
    let text = py_strip(text);
    let (negative, body) = match text.strip_prefix('-') {
        Some(body) => (true, body),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let mut value = 0i64;
    let mut digit_before = false;
    for c in body.chars() {
        if c == '_' && digit_before {
            digit_before = false;
            continue;
        }
        let digit = i64::from(decimal_digit(c)?);
        value = value.checked_mul(10)?;
        value = if negative { value.checked_sub(digit)? } else { value.checked_add(digit)? };
        digit_before = true;
    }
    digit_before.then_some(value)
}

fn integer_text(number: &Number) -> Option<String> {
    let text = number.to_string();
    (!text.contains(['.', 'e', 'E'])).then(|| if text == "-0" { "0".into() } else { text })
}

fn compare_integers(a: &str, b: &str) -> Ordering {
    let split = |s: &str| (s.starts_with('-'), s.trim_start_matches('-').trim_start_matches('0').to_owned());
    let ((an, a), (bn, b)) = (split(a), split(b));
    let size = a.len().cmp(&b.len()).then_with(|| a.cmp(&b));
    match (an, bn) {
        (false, false) => size,
        (true, true) => size.reverse(),
        (false, true) => Ordering::Greater,
        (true, false) => Ordering::Less,
    }
}

/// Python's exact ordering of ints and floats of any size.
pub(crate) fn compare_numbers(a: &Number, b: &Number) -> Option<Ordering> {
    let float = |n: &Number| n.to_string().parse::<f64>().ok();
    let mixed = |int: &str, float: f64| -> Option<Ordering> {
        if float.is_nan() {
            return None;
        }
        if float.is_infinite() {
            return Some(if float > 0.0 { Ordering::Less } else { Ordering::Greater });
        }
        let floor = float.floor();
        let order = compare_integers(int, &format!("{floor:.0}"));
        Some(if order == Ordering::Equal && float > floor { Ordering::Less } else { order })
    };
    match (integer_text(a), integer_text(b)) {
        (Some(a), Some(b)) => Some(compare_integers(&a, &b)),
        (Some(a), None) => mixed(&a, float(b)?),
        (None, Some(b)) => mixed(&b, float(a)?).map(Ordering::reverse),
        (None, None) => float(a)?.partial_cmp(&float(b)?),
    }
}

/// `repr(value)` of a JSON value.
pub(crate) fn py_value_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => match integer_text(n) {
            Some(text) => text,
            None => n.as_f64().map_or_else(|| n.to_string(), nx_base::json::py_float_repr),
        },
        Value::String(s) => py_repr(s),
        Value::Array(items) => {
            format!("[{}]", items.iter().map(py_value_repr).collect::<Vec<_>>().join(", "))
        }
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter().map(|(k, v)| format!("{}: {}", py_repr(k), py_value_repr(v))).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// `Path.resolve()`: links are followed as far as the path exists.
pub(crate) fn resolve(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for part in absolute.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => {
                out.push(other);
                if let Ok(real) = std::fs::canonicalize(&out) {
                    out = real;
                }
            }
        }
    }
    out
}

/// `text[:limit]` by characters.
pub(crate) fn head(text: &str, limit: usize) -> &str {
    text.char_indices().nth(limit).map_or(text, |(at, _)| &text[..at])
}

/// A panic's message, for failures that must be recorded.
pub(crate) fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "internal error".into())
}
