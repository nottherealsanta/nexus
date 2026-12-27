//! Outbound HTTP for `web_fetch`: a public-internet-only GET (`net.py`).
//!
//! Every hop is checked: http(s) only, no credentials, every resolved address public and the connection
//! pinned to the checked address, redirects only within one origin, no proxy, and a byte limit on the body.
//! Dropping the future aborts the request.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::Url;
use reqwest::header::{HeaderMap, LOCATION};

pub const MAX_REDIRECTS: usize = 5;
pub const MAX_BODY_BYTES: usize = 2_000_000;
pub const USER_AGENT: &str = "Nexus/0.10 (+web_fetch)";
/// What httpx sends for Python when no header names another. GitHub and hosts behind bot filters refuse a request
/// without a `user-agent`, and a plain reqwest client sends none.
pub const DEFAULT_USER_AGENT: &str = "python-httpx/0.28.1";

/// A fetch that was refused or failed; the message is safe to show the model.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct FetchError(pub String);

fn refused(message: impl Into<String>) -> FetchError {
    FetchError(message.into())
}

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    /// The final URL.
    pub url: String,
    /// The body was cut at the byte limit.
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub timeout: Duration,
    pub max_bytes: usize,
    /// Tests only: lets a local server stand in for the internet.
    pub allow_non_public: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { timeout: Duration::from_secs(15), max_bytes: MAX_BODY_BYTES, allow_non_public: false }
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, d] = ip.octets();
    let private = matches!(a, 0 | 10 | 127 | 240..=255)
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && c == 0 && d != 9 && d != 10)
        || (a == 192 && b == 0 && c == 2)
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113);
    let shared = a == 100 && (64..128).contains(&b);
    !private && !shared && !ip.is_multicast()
}

fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return public_v4(mapped);
    }
    let s = ip.segments();
    let bits = u128::from(ip);
    let ietf = s[0] == 0x2001 && s[1] < 0x200;
    let ietf_exception = bits == 0x2001_0001_0000_0000_0000_0000_0000_0001
        || bits == 0x2001_0001_0000_0000_0000_0000_0000_0002
        || (s[0] == 0x2001 && (s[1] == 3 || (s[1] == 4 && s[2] == 0x112) || (0x20..0x40).contains(&s[1])));
    let private = bits <= 1
        || (s[0] == 0x64 && s[1] == 0xff9b && s[2] == 1)
        || (s[0] == 0x100 && s[1..4] == [0, 0, 0])
        || (ietf && !ietf_exception)
        || (s[0] == 0x2001 && s[1] == 0xdb8)
        || s[0] == 0x2002
        || (s[0] == 0x3fff && s[1] < 0x1000)
        || (s[0] & 0xfe00) == 0xfc00
        || (s[0] & 0xffc0) == 0xfe80;
    !private && !ip.is_multicast()
}

/// Globally routable and not multicast.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

/// `scheme://host[:port]`, the default port omitted.
pub fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

/// The parsed URL, when this tool may fetch it.
pub fn check_url(url: &str) -> Result<Url, FetchError> {
    let text = url.trim();
    // As Python's `urlsplit`: only a bad port or bracketed address is invalid; anything else unparsed is
    // missing its scheme or host, or has characters a URL cannot hold.
    let parsed = Url::parse(text).map_err(|e| {
        refused(match e.to_string().as_str() {
            "invalid port number" | "invalid IPv6 address" => "URL is not valid",
            _ if text.contains("://") && text.chars().any(|c| (c as u32) < 33 || c == '\x7f') => {
                "URL contains spaces or control characters"
            }
            _ => "URL must be an absolute http or https URL",
        })
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() || !text.contains("://") {
        return Err(refused("URL must be an absolute http or https URL"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(refused("URLs with credentials are not allowed"));
    }
    if text.chars().any(|c| (c as u32) < 33 || c == '\x7f') {
        return Err(refused("URL contains spaces or control characters"));
    }
    Ok(parsed)
}

async fn public_address<F: Future<Output = std::io::Result<Vec<SocketAddr>>>>(
    url: &Url,
    options: &Options,
    lookup: &impl Fn(String, u16) -> F,
) -> Result<SocketAddr, FetchError> {
    let host = url.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']');
    let port = url.port_or_known_default().unwrap_or(80);
    let unresolved = || refused("host name could not be resolved");
    let addresses = lookup(host.to_owned(), port).await.map_err(|_| unresolved())?;
    if !options.allow_non_public && !addresses.iter().all(|a| is_public(a.ip())) {
        return Err(refused("destination is not a public internet address"));
    }
    addresses.first().copied().ok_or_else(unresolved)
}

fn failed(error: reqwest::Error) -> FetchError {
    refused(if error.is_timeout() { "request timed out" } else { "network request failed" })
}

pub async fn get(url: &str, options: Options) -> Result<Response, FetchError> {
    let system = async |host: String, port: u16| Ok(tokio::net::lookup_host((host, port)).await?.collect());
    get_with(url, options, system).await
}

/// [`get`] with the name lookup supplied. Each hop looks the name up once, checks every answer and connects to the
/// checked address, so a name that answers differently later (DNS rebinding) reaches nothing.
pub async fn get_with<F: Future<Output = std::io::Result<Vec<SocketAddr>>>>(
    url: &str,
    options: Options,
    lookup: impl Fn(String, u16) -> F,
) -> Result<Response, FetchError> {
    let mut url = check_url(url)?;
    let start = origin(&url);
    for _ in 0..=MAX_REDIRECTS {
        let address = public_address(&url, &options, &lookup).await?;
        // One client per hop: it is pinned to the address just checked.
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(options.timeout)
            .read_timeout(options.timeout)
            .user_agent(USER_AGENT)
            .resolve(url.host_str().unwrap_or_default(), address)
            .build()
            .map_err(failed)?;
        url.set_fragment(None);
        let mut response = client.get(url.clone()).send().await.map_err(failed)?;
        let status = response.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308)
            && let Some(location) = response.headers().get(LOCATION)
        {
            let location = String::from_utf8_lossy(location.as_bytes()).into_owned();
            let next = url.join(&location).map_err(|_| refused("URL is not valid"))?;
            if origin(&next) != start {
                return Err(refused(format!(
                    "redirected to a different origin ({}); fetch that URL directly if you want it",
                    origin(&next)
                )));
            }
            url = check_url(next.as_str())?;
            continue;
        }
        let headers = response.headers().clone();
        let mut body = Vec::new();
        let mut truncated = false;
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            let room = options.max_bytes - body.len();
            body.extend_from_slice(&chunk[..chunk.len().min(room)]);
            if chunk.len() > room {
                truncated = true;
                break;
            }
        }
        return Ok(Response { status, headers, body, url: url.into(), truncated });
    }
    Err(refused(format!("more than {MAX_REDIRECTS} redirects")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_match_python() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!("../tests/fixtures/vectors.json")).unwrap();
        for case in vectors["public"].as_array().unwrap() {
            let text = case[0].as_str().unwrap();
            assert_eq!(is_public(text.parse().unwrap()), case[1].as_bool().unwrap(), "{text}");
        }
    }

    #[tokio::test]
    async fn refuses_local_and_odd_urls() {
        for url in ["ftp://example.com/", "http://user@example.com/", "http://exa mple.com/"] {
            assert!(check_url(url).is_err(), "{url}");
        }
        let error = get("http://127.0.0.1:1/", Options::default()).await.unwrap_err();
        assert_eq!(error.0, "destination is not a public internet address");
    }
}
