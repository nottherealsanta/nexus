//! Secret redaction for text that is spoken, shown as a caption, or sent to the Manager's model.
//!
//! The Manager reads any session: a session's answer can contain an API key it just printed. This is a conservative
//! pattern pass, not a guarantee: it catches the common token shapes and `key = value` assignments for
//! secret-looking names.
//!
//! Word boundaries are ASCII (`(?-u:\b)`), which masks a superset of what Python's Unicode boundaries do, and
//! whitespace includes the separators `\x1c`-`\x1f` that Python's `\s` matches.

use std::sync::LazyLock;

use regex::{Captures, Regex};

pub const MARK: &str = "[redacted]";

const PATTERNS: [&str; 8] = [
    r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
    r"(?-u:\b)sk-[A-Za-z0-9_\-]{16,}",
    r"(?-u:\b)(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}",
    r"(?-u:\b)github_pat_[A-Za-z0-9_]{20,}",
    r"(?-u:\b)AKIA[0-9A-Z]{16}(?-u:\b)",
    r"(?-u:\b)xox[abprs]-[A-Za-z0-9\-]{10,}",
    r"(?-u:\b)eyJ[A-Za-z0-9_\-]{8,}\.eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
    r"(?i)(?-u:\b)bearer[\s\x1c-\x1f]+[A-Za-z0-9._~+/\-]{16,}=*",
];

const ASSIGN: &str = concat!(
    r"(?i)(?-u:\b)((?:[a-z0-9_.\-]*)(?:api[_-]?key|secret|token|passwd|password|credential)s?[a-z0-9_.\-]*)",
    r#"(["']?[\s\x1c-\x1f]*[:=][\s\x1c-\x1f]*)(?:"(?:\\[^\n]|[^"\\\n]){4,}"|'(?:\\[^\n]|[^'\\\n]){4,}'|[^\s\x1c-\x1f"',;]{6,})"#
);

static COMPILED: LazyLock<Option<(Vec<Regex>, Regex)>> = LazyLock::new(|| {
    let patterns: Result<Vec<Regex>, _> = PATTERNS.iter().map(|p| Regex::new(p)).collect();
    Some((patterns.ok()?, Regex::new(ASSIGN).ok()?))
});

/// `text` with secret-shaped substrings replaced by `[redacted]`.
pub fn redact(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    // Fail closed: without the patterns nothing is let through. The tests compile them.
    let Some((patterns, assign)) = COMPILED.as_ref() else { return MARK.into() };
    let mut text = text.to_owned();
    for pattern in patterns {
        text = pattern.replace_all(&text, MARK).into_owned();
    }
    assign.replace_all(&text, |m: &Captures<'_>| format!("{}{}{MARK}", &m[1], &m[2])).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_secret_shapes() {
        for secret in [
            "sk-abcdefghijklmnop1234",
            "ghp_abcdefghijklmnopqrstuvwxyz",
            "github_pat_abcdefghijklmnopqrstuv",
            "AKIAABCDEFGHIJKLMNOP",
            "xoxb-1234567890-abc",
            "eyJhbGciOiJI.eyJzdWIiOiIx.SflKxwRJSMeK",
            "Bearer abcdefghijklmnopqrstu",
            "-----BEGIN RSA PRIVATE KEY-----\nMIIE\n",
        ] {
            assert_eq!(redact(secret), MARK, "{secret}");
            assert!(!redact(&format!("é {secret}")).contains(secret));
        }
        assert_eq!(redact("API_KEY = \"hunter22\" ok"), "API_KEY = [redacted] ok");
        assert_eq!(redact("password:abc123def"), "password:[redacted]");
        assert_eq!(redact("the token is fine"), "the token is fine");
    }
}
