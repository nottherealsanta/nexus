//! Small Python behaviours the adapters rely on: truthiness, `str()`, `repr()` and number formats.

use nx_base::compat::py_repr;
use serde_json::{Map, Value};

/// Parse as Python's `json.loads` would, so that writing the value again gives Python's bytes: it keeps
/// no number spelling (`1.50` is written `1.5`, `1E5` `100000.0`).
pub(crate) fn py_loads(text: &str) -> serde_json::Result<Value> {
    let mut value = nx_base::json::loads(text)?;
    python_numbers(&mut value);
    Ok(value)
}

fn python_numbers(value: &mut Value) {
    match value {
        Value::Number(number) => {
            let text = number.to_string();
            let written = if text.contains(['.', 'e', 'E']) {
                text.parse().ok().map(nx_base::json::py_float_repr)
            } else {
                (text == "-0").then(|| "0".to_string())
            };
            // `inf` does not parse: a number too large for a float keeps its text.
            if let Some(Ok(plain)) = written.map(|w| w.parse()) {
                *number = plain;
            }
        }
        Value::Array(list) => list.iter_mut().for_each(python_numbers),
        Value::Object(map) => map.values_mut().for_each(python_numbers),
        _ => {}
    }
}

pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `value.get(key) or None`.
pub(crate) fn some<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|v| truthy(v))
}

/// `value.get(key) or {}` for code that only reads keys.
pub(crate) fn obj<'a>(value: &'a Value, key: &str) -> &'a Value {
    some(value, key).unwrap_or(&Value::Null)
}

/// Python's `str()` of a JSON value.
pub(crate) fn py_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => repr(other),
    }
}

/// `str(value.get(key) or "")`.
pub(crate) fn str_or_empty(value: &Value, key: &str) -> String {
    some(value, key).map(py_str).unwrap_or_default()
}

/// Python's `repr()` of a JSON value.
pub(crate) fn repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Number(n) => {
            let text = n.to_string();
            if text.contains(['.', 'e', 'E']) {
                nx_base::json::py_float_repr(text.parse().unwrap_or(f64::NAN))
            } else {
                text
            }
        }
        Value::String(s) => py_repr(s),
        Value::Array(a) => format!("[{}]", a.iter().map(repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => repr_map(o),
    }
}

fn repr_map(map: &Map<String, Value>) -> String {
    let items: Vec<String> = map.iter().map(|(k, v)| format!("{}: {}", py_repr(k), repr(v))).collect();
    format!("{{{}}}", items.join(", "))
}

/// `int(value or 0)`; unreadable values count as 0.
pub(crate) fn int_or_zero(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(n)) => n.as_i64().unwrap_or_else(|| n.as_f64().map_or(0, |f| f as i64)),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        Some(Value::Bool(b)) => i64::from(*b),
        _ => 0,
    }
}

/// The first `limit` characters.
pub(crate) fn head(text: &str, limit: usize) -> &str {
    text.char_indices().nth(limit).map_or(text, |(i, _)| &text[..i])
}

/// Python's `str.title()`.
pub(crate) fn title(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cased = false;
    for c in text.chars() {
        if cased {
            out.extend(c.to_lowercase());
        } else {
            out.extend(c.to_uppercase());
        }
        cased = c.is_lowercase() || c.is_uppercase();
    }
    out
}

/// Python's `f"{value:,.{places}f}"`.
pub(crate) fn commas(value: f64, places: usize) -> String {
    let text = format!("{value:.places$}");
    let (sign, rest) = text.strip_prefix('-').map_or(("", text.as_str()), |r| ("-", r));
    let (whole, fraction) = rest.find('.').map_or((rest, ""), |i| rest.split_at(i));
    let mut grouped = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    format!("{sign}{grouped}{fraction}")
}

/// Run blocking work off the async workers. A panic in it is re-raised here.
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

pub(crate) fn now() -> f64 {
    nx_base::time::now() + test_skew()
}

#[cfg(not(test))]
fn test_skew() -> f64 {
    0.0
}

/// Wait between two polls of a sign-in service.
#[cfg(not(test))]
pub(crate) async fn pause(seconds: f64) {
    tokio::time::sleep(std::time::Duration::from_secs_f64(seconds)).await;
}

/// The address a sign-in or usage service is reached at. Release builds have no way to change it.
#[cfg(not(test))]
pub(crate) fn endpoint(url: &str) -> std::borrow::Cow<'_, str> {
    url.into()
}

#[cfg(test)]
fn test_skew() -> f64 {
    seam::SKEW.get()
}

#[cfg(test)]
pub(crate) async fn pause(seconds: f64) {
    seam::WAITS.with_borrow_mut(|w| w.push(seconds));
    seam::SKEW.set(seam::SKEW.get() + seconds);
    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
}

/// `https://host/path` becomes `<fake>/host/path`; with no fake set, nothing is reachable.
#[cfg(test)]
pub(crate) fn endpoint(url: &str) -> std::borrow::Cow<'_, str> {
    let base = seam::BASE.with_borrow(Clone::clone);
    let base = if base.is_empty() { "http://127.0.0.1:1".into() } else { base };
    match url.strip_prefix("https://") {
        Some(rest) => format!("{base}/{rest}").into(),
        None => url.into(),
    }
}

/// Unit tests only: a fake service in place of every such host, and a clock that waits are added to.
#[cfg(test)]
pub(crate) mod seam {
    use std::cell::{Cell, RefCell};

    thread_local! {
        pub static BASE: RefCell<String> = const { RefCell::new(String::new()) };
        pub static SKEW: Cell<f64> = const { Cell::new(0.0) };
        pub static WAITS: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
    }
}
