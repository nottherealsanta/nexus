//! `nexus pair`: print how a phone reaches this Core (address, token, link, terminal QR code) (`pair.py`).
//!
//! No relay service is involved: the phone connects straight to an address on the same network or a Tailscale
//! network. The link is `nexus://pair?url=<core url>[&token=<token>][&name=<host>]`; the QR code encodes the
//! link and the app's Connect screen also accepts it pasted.

use std::net::{IpAddr, UdpSocket};

use serde_json::{Map, Value};

use crate::error::{Error, Result};

fn tailscale_ip() -> Option<String> {
    let output = std::process::Command::new("tailscale")
        .args(["ip", "-4"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    for token in text.split_whitespace() {
        if let Ok(ip) = token.parse::<IpAddr>() {
            if is_cgnat(ip) {
                return Some(token.to_string());
            }
        }
    }
    None
}

fn is_cgnat(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if (v4.octets()[0] & 0b1111_1100) == 100 && (v4.octets()[1] & 0b1100_0000) == 64)
}

/// This machine's Tailscale address (100.64.0.0/10), when the `tailscale` CLI is installed and up.
pub fn _tailscale_ip() -> Option<String> {
    tailscale_ip()
}

/// The address this machine uses to reach the local network (no packet is sent).
pub fn _lan_ip() -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let addr = socket.local_addr().ok()?;
    match addr.ip() {
        IpAddr::V4(v4) if !v4.octets().starts_with(&[127]) => Some(v4.to_string()),
        _ => None,
    }
}

/// Addresses a phone could use, best first: Tailscale (works from anywhere), then the LAN.
pub fn candidates(port: u16) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(ts) = tailscale_ip() {
        let mut row = Map::new();
        row.insert("transport".into(), Value::String("Tailscale".into()));
        row.insert("url".into(), Value::String(format!("http://{ts}:{port}")));
        out.push(Value::Object(row));
    }
    if let Some(lan) = _lan_ip() {
        let mut row = Map::new();
        row.insert("transport".into(), Value::String("LAN".into()));
        row.insert("url".into(), Value::String(format!("http://{lan}:{port}")));
        out.push(Value::Object(row));
    }
    out
}

fn quote(text: &str, safe: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        let c = byte as char;
        if c.is_ascii_alphanumeric() || "-_.~".contains(c) || safe.contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn link(url: &str, token: &str, name: &str) -> String {
    let mut parts = vec![format!("url={}", quote(url, ""))];
    if !token.is_empty() {
        parts.push(format!("token={}", quote(token, "")));
    }
    if !name.is_empty() {
        parts.push(format!("name={}", quote(name, "")));
    }
    format!("nexus://pair?{}", parts.join("&"))
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    if !ok {
        return String::new();
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let name = String::from_utf8_lossy(&buf[..end]).into_owned();
    name.split('.').next().unwrap_or("").to_string()
}

/// What to show: the running Core's port and token, the addresses and the link of the best one.
pub fn pairing() -> Result<Value> {
    let Some(found) = crate::daemon::discover() else {
        return Err(Error::expected("Nexus Core is not running: start it with `nexus daemon start`"));
    };
    let url = found.get("url").and_then(Value::as_str).unwrap_or("");
    let port: u16 = url
        .rsplit(':')
        .next()
        .and_then(|p| p.parse().ok())
        .ok_or_else(|| Error::expected(format!("invalid daemon url {url}")))?;
    let token = found.get("token").and_then(Value::as_str).unwrap_or("").to_string();
    let host = crate::daemon::host(None);
    if crate::daemon::is_loopback(&host) {
        return Err(Error::expected(format!(
            "Core is bound to {host}: a phone cannot reach it. Restart it with NEXUS_HOST=0.0.0.0 (trusted networks only)"
        )));
    }
    let mut addresses = candidates(port);
    if addresses.is_empty() {
        return Err(Error::expected(
            "no network address found for this machine: connect to Wi-Fi or Tailscale",
        ));
    }
    let name = hostname();
    for address in &mut addresses {
        if let Value::Object(row) = address {
            let url = row.get("url").and_then(Value::as_str).unwrap_or("").to_string();
            row.insert("link".into(), Value::String(link(&url, &token, &name)));
        }
    }
    let mut info = Map::new();
    info.insert("name".into(), Value::String(name));
    info.insert("token".into(), Value::String(token));
    info.insert("addresses".into(), Value::Array(addresses));
    Ok(Value::Object(info))
}

/// The QR code as terminal text. The Rust binary has no QR encoder yet (Python uses `segno`).
pub fn qr_lines(_text: &str) -> Result<Vec<String>> {
    Err(Error::expected(
        "rendering the QR code needs the segno encoder, which the Rust binary does not include yet; pass --no-qr \
         (or --json) or paste the link",
    ))
}

pub fn render(info: &Value, qr: bool) -> Result<String> {
    let addresses = info.get("addresses").and_then(Value::as_array).cloned().unwrap_or_default();
    let best = addresses.first().cloned().unwrap_or(Value::Null);
    let name = info.get("name").and_then(Value::as_str).unwrap_or("");
    let token = info.get("token").and_then(Value::as_str).unwrap_or("");
    let mut lines = vec![format!("Pair a phone with {name}"), String::new()];
    for a in &addresses {
        let transport = a.get("transport").and_then(Value::as_str).unwrap_or("");
        let url = a.get("url").and_then(Value::as_str).unwrap_or("");
        lines.push(format!("  {transport:<10} {url}"));
    }
    lines.push(format!(
        "  Token      {}",
        if token.is_empty() { "none: this Core serves the network without a token" } else { token }
    ));
    let best_transport = best.get("transport").and_then(Value::as_str).unwrap_or("");
    let best_link = best.get("link").and_then(Value::as_str).unwrap_or("");
    lines.push(String::new());
    lines.push(format!("Link ({best_transport}):"));
    lines.push(format!("  {best_link}"));
    lines.push(String::new());
    if qr {
        lines.extend(qr_lines(best_link)?);
        lines.push(String::new());
    }
    lines.push("In Nexus on the phone: Connect, scan this code or paste the link. Use only on a trusted network.".into());
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_quotes_its_parts() {
        let out = link("http://100.64.0.5:4747", "a b", "host");
        assert_eq!(out, "nexus://pair?url=http%3A%2F%2F100.64.0.5%3A4747&token=a%20b&name=host");
        assert_eq!(link("http://x:1", "", ""), "nexus://pair?url=http%3A%2F%2Fx%3A1");
    }
}
