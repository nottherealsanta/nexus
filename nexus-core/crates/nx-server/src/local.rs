//! Trusted-local and loopback checks shared by the file and terminal routes (`terminal_api.py`,
//! `fs_api._local`).

use std::net::IpAddr;

use crate::http::HttpRequest;

pub const LOCAL_ONLY: &str = "local_only";
pub const LOCAL_ERROR: &str = "this file route only works from the machine Core runs on";
pub const TERMINAL_LOCAL_ERROR: &str = "terminal access requires authentication or a local loopback client";

/// `terminal_api._loopback`: an IP literal that is a loopback address (IPv4-mapped IPv6 unwrapped).
pub fn is_loopback(value: &str) -> bool {
    address(Some(value)).is_some_and(|address| address.is_loopback())
}

fn address(value: Option<&str>) -> Option<IpAddr> {
    let text = value?.trim();
    let text = text.split('%').next().unwrap_or(text);
    let parsed: IpAddr = text.parse().ok()?;
    Some(match parsed {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        other => other,
    })
}

/// `_loopback_name`: `localhost` or a loopback IP literal, case-insensitive, trailing dots ignored.
pub fn is_loopback_name(value: &str) -> bool {
    let trimmed = value.trim().to_ascii_lowercase();
    let name = trimmed.trim_end_matches('.');
    name == "localhost" || is_loopback(name)
}

fn hostname_key(value: &str) -> String {
    match address(Some(value)) {
        Some(address) => address.to_string(),
        None => value.trim().to_ascii_lowercase().trim_end_matches('.').to_owned(),
    }
}

pub fn default_port(scheme: &str) -> u16 {
    if scheme == "https" { 443 } else { 80 }
}

/// `_proxied`: whether a proxy header could have substituted or forwarded the peer identity.
pub fn proxied(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(name, _)| {
        let name = name.to_ascii_lowercase();
        name == "forwarded" || name.starts_with("x-forwarded-") || matches!(name.as_str(), "x-real-ip" | "x-client-ip")
    })
}

/// Split a URL or authority into `(scheme, authority, path, query, fragment, has_userinfo)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub authority: String,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

pub fn parse_url(value: &str) -> Option<ParsedUrl> {
    let rest = if let Some((scheme, rest)) = value.split_once("://") {
        if scheme.is_empty()
            || !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            || !scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return None;
        }
        (scheme.to_ascii_lowercase(), rest)
    } else {
        (String::new(), value)
    };
    let (scheme, mut rest) = rest;
    let mut fragment = None;
    if let Some((before, after)) = rest.split_once('#') {
        rest = before;
        fragment = Some(after.to_owned());
    }
    let mut query = None;
    if let Some((before, after)) = rest.split_once('?') {
        rest = before;
        query = Some(after.to_owned());
    }
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    Some(ParsedUrl { scheme, authority: authority.to_owned(), path: path.to_owned(), query, fragment })
}

/// The host and port of a URL's authority (`userinfo@host:port`), or None when malformed.
pub fn split_authority(authority: &str) -> Option<(Option<String>, String, Option<u16>, bool)> {
    // Returns (userinfo, host, port, has_userinfo). `urlsplit().port` raises ValueError for bad ports.
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((user, hostport)) => (Some(user.to_owned()), hostport),
        None => (None, authority),
    };
    let (host, port_text) = if let Some(stripped) = hostport.strip_prefix('[') {
        let close = stripped.find(']')?;
        let host = &stripped[..close];
        let after = &stripped[close + 1..];
        if after.is_empty() { (host.to_owned(), None) } else { (host.to_owned(), Some(after.strip_prefix(':')?)) }
    } else {
        match hostport.rsplit_once(':') {
            Some((host, port)) if !host.contains(':') => (host.to_owned(), Some(port)),
            Some(_) => return None,
            None => (hostport.to_owned(), None),
        }
    };
    let port = match port_text {
        None => None,
        Some(text) => {
            if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let port: u32 = text.parse().ok()?;
            if port > 65535 {
                return None;
            }
            Some(port as u16)
        }
    };
    Some((userinfo.clone(), host, port, userinfo.is_some()))
}

/// `_loopback_authority`: the normalized loopback host a Host header names, or None for a rebound one.
pub fn loopback_authority(value: Option<&str>, scheme: &str, port: u16) -> Option<String> {
    let value = value?;
    if value.is_empty() || value.chars().any(|c| matches!(c, ',' | '@' | '/' | '?' | '#') || c.is_whitespace()) {
        return None;
    }
    let (userinfo, host, actual, has_userinfo) = split_authority(value)?;
    if has_userinfo && userinfo.is_some() {
        return None;
    }
    let actual = actual.unwrap_or_else(|| default_port(scheme));
    if !is_loopback_name(&host) || actual != port {
        return None;
    }
    Some(hostname_key(&host))
}

/// `_loopback_origin`: a same-origin loopback `Origin` header value.
pub fn loopback_origin(value: &str, scheme: &str, port: u16, hostname: &str) -> bool {
    let Some(parsed) = parse_url(value) else { return false };
    if parsed.scheme.is_empty() && !value.starts_with("//") {
        // urlsplit of a bare authority has no scheme; Python compares `parsed.scheme == scheme`.
        return false;
    }
    let Some((userinfo, host, actual, has_userinfo)) = split_authority(&parsed.authority) else {
        return false;
    };
    let actual = actual.unwrap_or_else(|| default_port(&parsed.scheme));
    parsed.scheme == scheme
        && !has_userinfo
        && userinfo.is_none()
        && (parsed.path.is_empty() || parsed.path == "/")
        && parsed.query.is_none()
        && parsed.fragment.is_none()
        && is_loopback_name(&host)
        && actual == port
        && hostname_key(&host) == hostname
}

/// `fs_api._local`: loopback peer, no proxy headers, and a loopback same-origin Origin when sent.
pub fn local(request: &HttpRequest, url: &str) -> bool {
    let Some(peer) = request.peer else { return false };
    if !peer.is_loopback() || proxied(&request.headers) {
        return false;
    }
    let Some(origin) = request.get_header("origin") else { return true };
    let Some(parsed) = parse_url(url) else { return false };
    let scheme = if parsed.scheme.is_empty() { "http" } else { parsed.scheme.as_str() };
    let port =
        split_authority(&parsed.authority).and_then(|(_, _, port, _)| port).unwrap_or_else(|| default_port(scheme));
    let Some(hostname) = loopback_authority(request.get_header("host"), scheme, port) else {
        return false;
    };
    loopback_origin(origin, scheme, port, &hostname)
}

/// `fs_api._local(...)` for a constructed request; used by the crate's tests.
#[doc(hidden)]
pub fn is_local_for_test(url: &str, peer: &str, host: &str, origin: Option<&str>, headers: &[(&str, &str)]) -> bool {
    let mut all: Vec<(String, String)> = headers.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    all.push(("host".into(), host.to_owned()));
    if let Some(origin) = origin {
        all.push(("origin".into(), origin.to_owned()));
    }
    let request = HttpRequest {
        method: "GET".into(),
        path: "/".into(),
        query_string: String::new(),
        headers: all,
        body: crate::http::BodySource::Bytes(Vec::new()),
        peer: peer.parse().ok(),
    };
    local(&request, url)
}

/// The `forbidden` body for a file route called from outside the machine.
pub fn forbidden() -> crate::http::HttpResponse {
    crate::http::HttpResponse::json_with(
        403,
        &serde_json::json!({"error": LOCAL_ERROR, "code": LOCAL_ONLY}),
        Vec::new(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_and_origin_checks() {
        assert!(is_loopback("127.0.0.1"));
        assert!(is_loopback("::1"));
        assert!(is_loopback("::ffff:127.0.0.88"));
        assert!(!is_loopback("192.0.2.10"));
        assert_eq!(loopback_authority(Some("127.0.0.1:4747"), "http", 4747).as_deref(), Some("127.0.0.1"));
        assert_eq!(loopback_authority(Some("evil.example"), "http", 4747), None);
        assert!(loopback_origin("http://127.0.0.1:4747", "http", 4747, "127.0.0.1"));
        assert!(loopback_origin("http://localhost:4747/", "http", 4747, "localhost"));
        assert!(!loopback_origin("http://evil.example", "http", 4747, "127.0.0.1"));
        assert!(!loopback_origin("http://127.0.0.1:4747/x", "http", 4747, "127.0.0.1"));
        assert!(proxied(&[("x-forwarded-for".into(), "1.2.3.4".into())]));
        assert!(!proxied(&[("host".into(), "127.0.0.1".into())]));
    }
}
