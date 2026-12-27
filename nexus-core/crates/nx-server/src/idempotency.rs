//! Idempotency-Key validation, request fingerprints and per-key mutation locks (`server.py`).

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::Value;
use sha2::{Digest, Sha256};

pub const IDEMPOTENCY_MAX: usize = 128;

/// `_IDEMPOTENCY_KEY = re.compile(r"\A[A-Za-z0-9._:-]{1,128}\Z")`. Note `\Z` in Python allows a trailing
/// newline only at the very end of the pattern; here the whole value must match.
pub fn valid_key(key: &str) -> bool {
    let length = key.chars().count();
    (1..=IDEMPOTENCY_MAX).contains(&length)
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

pub fn key_error() -> String {
    "Idempotency-Key must be 1-128 characters from A-Z, a-z, 0-9, '.', '_', ':' or '-'".into()
}

pub fn check_key(key: &str) -> Result<(), String> {
    if valid_key(key) { Ok(()) } else { Err(key_error()) }
}

/// `_expected_revision`: the `If-Match` header (or `expected_revision` body field) as a non-negative integer.
pub fn expected_revision(from_header: Option<&str>, from_body: Option<&Value>) -> Result<Option<i64>, String> {
    let raw: Option<String> = match (from_header, from_body) {
        (None, None) => None,
        (Some(header), _) => Some(header.to_owned()),
        (None, Some(Value::Null)) => None,
        (None, Some(value)) => Some(match value {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            Value::Bool(value) => {
                if *value {
                    "True".into()
                } else {
                    "False".into()
                }
            }
            _ => value.to_string(),
        }),
    };
    let Some(raw) = raw else { return Ok(None) };
    let fail = || "If-Match/expected_revision must be a positive integer revision".to_owned();
    let mut text = raw.trim().to_owned();
    if let Some(rest) = text.strip_prefix("W/") {
        text = rest.trim().to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() >= 2 && chars[0] == '"' && chars[chars.len() - 1] == '"' {
        text = chars[1..chars.len() - 1].iter().collect();
    }
    // Python's `int()`: optional sign, digits with single underscores between them.
    let value = py_int(&text).ok_or_else(fail)?;
    if value < 0 {
        return Err(fail());
    }
    Ok(Some(value))
}

/// `int(text)` for decimal text with Python's underscore rules.
fn py_int(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let (sign, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (-1i64, rest),
        None => (1, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    if digits.is_empty() || digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") {
        return None;
    }
    let mut value: i64 = 0;
    for ch in digits.chars() {
        if ch == '_' {
            continue;
        }
        let digit = ch.to_digit(10)?;
        value = value.checked_mul(10)?.checked_add(i64::from(digit))?;
    }
    Some(sign * value)
}

/// `_fingerprint`: stable hash of method, target, query and semantic body; credentials are not included.
pub fn fingerprint(
    method: &str,
    path: &str,
    query: &[(String, String)],
    if_match: Option<&str>,
    raw: &[u8],
) -> Result<String, String> {
    let body: Value = if raw.is_empty() {
        Value::Null
    } else {
        match std::str::from_utf8(raw) {
            Ok(text) => match nx_base::json::loads(text) {
                Ok(value) => value,
                Err(_) => Value::String(String::from_utf8_lossy(raw).into_owned()),
            },
            Err(_) => Value::String(String::from_utf8_lossy(raw).into_owned()),
        }
    };
    let canonical = nx_base::json::py_dumps(
        &body,
        &nx_base::json::PyOptions { ensure_ascii: false, ..nx_base::json::PyOptions::compact().sorted() },
    );
    let revision = expected_revision(if_match, None)?;
    let mut sorted: Vec<(String, String)> = query.to_vec();
    sorted.sort();
    let query_json: Value = Value::Array(
        sorted.into_iter().map(|(name, value)| Value::Array(vec![Value::String(name), Value::String(value)])).collect(),
    );
    // `json.dumps([...], separators=(",", ":"))` keeps Python's default `ensure_ascii=True`.
    let target = nx_base::json::py_dumps(
        &Value::Array(vec![
            Value::String(method.to_owned()),
            Value::String(path.to_owned()),
            query_json,
            revision.map_or(Value::Null, |r| Value::Number(r.into())),
        ]),
        &nx_base::json::PyOptions::compact(),
    );
    let mut hasher = Sha256::new();
    hasher.update(target.as_bytes());
    hasher.update(b"\n");
    hasher.update(canonical.as_bytes());
    Ok(format!("sha256:{}", hex(&hasher.finalize())))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0xf)] as char);
    }
    out
}

type LockEntry = (std::sync::Arc<tokio::sync::Mutex<()>>, usize);

/// Per-key locks: the same key shares one acceptance.
#[derive(Default)]
pub struct MutationLocks {
    inner: Mutex<HashMap<String, LockEntry>>,
}

pub struct MutationLock<'a> {
    locks: &'a MutationLocks,
    key: String,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}

impl MutationLocks {
    pub async fn lock(&self, key: &str) -> MutationLock<'_> {
        let mutex = {
            let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let entry =
                map.entry(key.to_owned()).or_insert_with(|| (std::sync::Arc::new(tokio::sync::Mutex::new(())), 0));
            entry.1 += 1;
            entry.0.clone()
        };
        let guard = mutex.lock_owned().await;
        MutationLock { locks: self, key: key.to_owned(), _guard: guard }
    }
}

impl Drop for MutationLock<'_> {
    fn drop(&mut self) {
        let mut map = self.locks.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((lock, users)) = map.get_mut(&self.key) {
            if *users == 1 {
                map.remove(&self.key);
            } else {
                *users -= 1;
                let _ = lock;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_revisions() {
        assert!(valid_key("a.b_c:d-1"));
        assert!(!valid_key(""));
        assert!(!valid_key("a b"));
        assert!(!valid_key(&"a".repeat(129)));
        assert!(!valid_key("abc\n"));
        assert_eq!(expected_revision(Some("W/\"3\""), None), Ok(Some(3)));
        assert_eq!(expected_revision(Some("\"0\""), None), Ok(Some(0)));
        assert_eq!(expected_revision(None, Some(&Value::String("4".into()))), Ok(Some(4)));
        assert!(expected_revision(Some("-1"), None).is_err());
        assert!(expected_revision(Some("x"), None).is_err());
    }

    #[test]
    fn fingerprint_is_stable() {
        let query = vec![("b".into(), "2".into()), ("a".into(), "1".into())];
        let first = fingerprint("POST", "/api/x", &query, Some("\"1\""), "{\"z\":1,\"a\":\"é\"}".as_bytes()).unwrap();
        let second = fingerprint(
            "POST",
            "/api/x",
            &[("a".into(), "1".into()), ("b".into(), "2".into())],
            Some("W/1"),
            "{ \"a\": \"é\", \"z\": 1 }".as_bytes(),
        )
        .unwrap();
        assert_eq!(first, second);
        assert!(first.starts_with("sha256:"));
        assert!(first.len() == 7 + 64);
    }
}
