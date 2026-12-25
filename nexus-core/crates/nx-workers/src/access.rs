//! Who may reach the terminal routes, and how their request fields are read (`terminal_api.py`).

use std::net::IpAddr;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value};

use crate::terminals::TerminalError;

pub const MAX_BODY: usize = 32768;
const LOCAL_ERROR: &str = "terminal access requires authentication or a local loopback client";

fn address(value: &str) -> Option<IpAddr> {
    let address: IpAddr = value.trim().split('%').next()?.parse().ok()?;
    Some(address.to_canonical())
}

fn loopback(value: &str) -> bool {
    address(value).is_some_and(|a| a.is_loopback())
}

fn hostname_key(value: &str) -> String {
    address(value).map_or_else(|| value.trim().to_lowercase().trim_end_matches('.').to_owned(), |a| a.to_string())
}

/// `host[:port]` without user info, as (host, port).
fn authority(value: &str) -> Option<(&str, Option<u16>)> {
    if value.contains('@') {
        return None;
    }
    let (host, rest) = match value.strip_prefix('[') {
        Some(inner) => inner.split_once(']')?,
        None => value.find(':').map_or((value, ""), |at| value.split_at(at)),
    };
    let port = match rest.strip_prefix(':') {
        Some("") => None,
        Some(port) => Some(port.parse().ok()?),
        None if rest.is_empty() => None,
        None => return None,
    };
    Some((host, port))
}

fn default_port(scheme: &str) -> u16 {
    if scheme == "https" { 443 } else { 80 }
}

fn loopback_name(value: &str) -> bool {
    let name = value.trim().to_lowercase();
    let name = name.trim_end_matches('.');
    name == "localhost" || loopback(name)
}

/// The normalized loopback host a Host header names, or None for a rebound one.
fn loopback_authority(value: &str, scheme: &str, port: u16) -> Option<String> {
    if value.chars().any(|c| ",@/?#".contains(c) || c.is_whitespace()) {
        return None;
    }
    let (host, actual) = authority(value)?;
    (loopback_name(host) && actual.unwrap_or_else(|| default_port(scheme)) == port).then(|| hostname_key(host))
}

fn loopback_origin(value: &str, scheme: &str, port: u16, hostname: &str) -> bool {
    let Some((actual_scheme, rest)) = value.split_once("://") else { return false };
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if !actual_scheme.eq_ignore_ascii_case(scheme) || rest.contains(['/', '?', '#']) {
        return false;
    }
    let Some((host, actual)) = authority(rest) else { return false };
    loopback_name(host) && actual.unwrap_or_else(|| default_port(scheme)) == port && hostname_key(host) == hostname
}

/// Why a terminal request is refused (HTTP 403), if it is. `url` is the Core's own URL and `headers` have
/// lower-case names. This must run before the idempotency journal: it replays a known mutation before the
/// handler runs, so a remote request with a guessed key must be refused first.
pub fn access_denial(headers: &[(&str, &str)], peer: Option<&str>, token: bool, url: &str) -> Option<&'static str> {
    let header = |name: &str| headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| *v);
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
    if token {
        let origin = header("origin").filter(|o| !o.is_empty());
        return origin.filter(|o| *o != format!("{scheme}://{netloc}")).map(|_| "terminal origin is not allowed");
    }
    let proxied = headers.iter().any(|(name, _)| {
        let name = name.to_lowercase();
        name == "forwarded" || name.starts_with("x-forwarded-") || name == "x-real-ip" || name == "x-client-ip"
    });
    if proxied {
        return Some("terminal access through a proxy requires authentication");
    }
    if !peer.is_some_and(loopback) {
        return Some(LOCAL_ERROR);
    }
    let port = authority(netloc).and_then(|a| a.1).unwrap_or_else(|| default_port(scheme));
    let Some(hostname) = header("host").and_then(|h| loopback_authority(h, scheme, port)) else {
        return Some("terminal host is not allowed");
    };
    header("origin")
        .filter(|origin| !loopback_origin(origin, scheme, port, &hostname))
        .map(|_| "terminal origin is not allowed")
}

/// A request body as an object.
pub fn parse_body(raw: &[u8]) -> Result<Map<String, Value>, TerminalError> {
    if raw.len() > MAX_BODY {
        return Err(TerminalError::Invalid("terminal request too large".into()));
    }
    if raw.is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_slice(raw) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(TerminalError::Invalid("expected an object".into())),
        Err(error) => Err(TerminalError::Invalid(error.to_string())),
    }
}

/// A required non-empty string field of at most `limit` characters.
pub fn request_text<'a>(data: &'a Map<String, Value>, name: &str, limit: usize) -> Result<&'a str, TerminalError> {
    data.get(name)
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty() && v.chars().count() <= limit)
        .ok_or_else(|| TerminalError::Invalid(format!("invalid {name}")))
}

/// `input_seq` and the base64 `data` of an input request.
pub fn input_request(data: &Map<String, Value>) -> Result<(i64, Vec<u8>), TerminalError> {
    let seq = data.get("input_seq").and_then(Value::as_i64).filter(|seq| *seq >= 1);
    let Some(seq) = seq else { return Err(TerminalError::Invalid("invalid input_seq".into())) };
    let bytes = BASE64
        .decode(request_text(data, "data", 22000)?)
        .map_err(|_| TerminalError::Invalid("invalid base64 input".into()))?;
    Ok((seq, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenless_access_is_loopback_only() {
        let url = "http://127.0.0.1:8000";
        let check = |headers: &[(&str, &str)], peer| access_denial(headers, peer, false, url);
        assert_eq!(check(&[("host", "localhost:8000")], Some("::ffff:127.0.0.1")), None);
        assert_eq!(check(&[("host", "[::1]:8000"), ("origin", "http://[::1]:8000")], Some("::1")), None);
        assert_eq!(check(&[("host", "localhost:8000")], Some("10.0.0.2")), Some(LOCAL_ERROR));
        assert_eq!(check(&[("host", "localhost:8000")], None), Some(LOCAL_ERROR));
        assert_eq!(check(&[("host", "evil.test:8000")], Some("127.0.0.1")), Some("terminal host is not allowed"));
        assert_eq!(
            check(&[("host", "localhost:8000"), ("origin", "http://127.0.0.1:8000")], Some("127.0.0.1")),
            Some("terminal origin is not allowed")
        );
        assert_eq!(
            check(&[("x-forwarded-for", "1.2.3.4")], Some("127.0.0.1")),
            Some("terminal access through a proxy requires authentication")
        );
        assert_eq!(access_denial(&[("origin", url)], Some("10.0.0.2"), true, url), None);
        assert!(access_denial(&[("origin", "http://x")], None, true, url).is_some());
    }
}
