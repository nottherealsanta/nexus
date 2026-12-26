//! `nexus pair`: print how a phone reaches this Core (address, token, link, terminal QR code).
//!
//! No relay service is involved: the phone connects straight to an address on the same network or a Tailscale network.
//! The link is `nexus://pair?url=<core url>[&token=<token>][&name=<host>]`; the QR code encodes the link and the app's
//! Connect screen also accepts it pasted.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};

use serde_json::{Value, json};

/// This machine's Tailscale address (100.64.0.0/10), when the `tailscale` CLI is installed and up.
pub fn tailscale_ip() -> Option<String> {
    let output = std::process::Command::new("tailscale")
        .args(["ip", "-4"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace().find_map(|line| {
        let ip: Ipv4Addr = line.parse().ok()?;
        let octets = ip.octets();
        (octets[0] == 100 && (64..128).contains(&octets[1])).then(|| line.to_owned())
    })
}

/// The address this machine uses to reach the local network (no packet is sent).
pub fn lan_ip() -> Option<String> {
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    probe.connect(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 9))).ok()?;
    let ip = probe.local_addr().ok()?.ip().to_string();
    if ip.starts_with("127.") { None } else { Some(ip) }
}

/// Addresses a phone could use, best first: Tailscale (works from anywhere), then the LAN.
pub fn candidates(port: u16) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(ts) = tailscale_ip() {
        out.push(json!({"transport": "Tailscale", "url": format!("http://{ts}:{port}")}));
    }
    if let Some(lan) = lan_ip() {
        out.push(json!({"transport": "LAN", "url": format!("http://{lan}:{port}")}));
    }
    out
}

/// `urllib.parse.quote(text, safe='')`.
pub fn quote(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn link(url: &str, token: &str, name: &str) -> String {
    let mut parts = vec![format!("url={}", quote(url))];
    if !token.is_empty() {
        parts.push(format!("token={}", quote(token)));
    }
    if !name.is_empty() {
        parts.push(format!("name={}", quote(name)));
    }
    format!("nexus://pair?{}", parts.join("&"))
}

pub fn qr_lines(text: &str) -> Result<Vec<String>, String> {
    use qrcode::{Color, EcLevel, QrCode};
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M).map_err(|e| e.to_string())?;
    let width = code.width();
    let border = 2usize;
    let size = width + 2 * border;
    let grid: Vec<Vec<bool>> = (0..size)
        .map(|y| {
            (0..size)
                .map(|x| {
                    let (y, x) = (y.wrapping_sub(border), x.wrapping_sub(border));
                    (border..border + width).contains(&y)
                        && (border..border + width).contains(&x)
                        && code[(x - border, y - border)] == Color::Dark
                })
                .collect()
        })
        .collect();
    let mut lines = Vec::new();
    let mut y = 0;
    while y < size {
        let top = &grid[y];
        let bottom = grid.get(y + 1);
        let mut line = String::new();
        for x in 0..size {
            let dark_top = top[x];
            let dark_bottom = bottom.is_some_and(|row| row[x]);
            line.push(match (dark_top, dark_bottom) {
                (false, false) => ' ',
                (true, false) => '▀',
                (false, true) => '▄',
                (true, true) => '█',
            });
        }
        lines.push(line);
        y += 2;
    }
    Ok(lines)
}

/// Whether `host` is the loopback interface (the token stays required there).
pub fn is_loopback(host: &str) -> bool {
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return ip.is_loopback();
    }
    host.eq_ignore_ascii_case("localhost")
}

/// The interface Core binds: `$NEXUS_HOST`, then all IPv4 interfaces.
pub fn host_from_env() -> String {
    std::env::var("NEXUS_HOST").ok().map(|h| h.trim().to_owned()).filter(|h| !h.is_empty()).unwrap_or_else(|| "0.0.0.0".into())
}

/// What to show: the running Core's port and token, the addresses and the link of the best one.
///
/// `discover` answers the running daemon's `daemon.json` (after checking that it answers), or None;
/// `candidates` is [`candidates`] (tests replace it).
pub fn pairing(
    discover: &dyn Fn() -> Option<Value>,
    host: &str,
    candidates: &dyn Fn(u16) -> Vec<Value>,
) -> Result<Value, String> {
    let found = discover().ok_or("Nexus Core is not running: start it with `nexus daemon start`")?;
    let url = found["url"].as_str().unwrap_or_default();
    let port = url.rsplit(':').next().unwrap_or_default().parse::<u16>().map_err(|_| "daemon.json has no port")?;
    let token = found["token"].as_str().unwrap_or_default().to_owned();
    if is_loopback(host) {
        return Err(format!(
            "Core is bound to {host}: a phone cannot reach it. Restart it with NEXUS_HOST=0.0.0.0 (trusted \
             networks only)"
        ));
    }
    let mut addresses = candidates(port);
    if addresses.is_empty() {
        return Err("no network address found for this machine: connect to Wi-Fi or Tailscale".into());
    }
    let hostname = hostname();
    let name = hostname.split('.').next().unwrap_or_default().to_owned();
    for address in &mut addresses {
        let url = address["url"].as_str().unwrap_or_default().to_owned();
        address["link"] = Value::String(link(&url, &token, &name));
    }
    Ok(json!({"name": name, "token": token, "addresses": addresses}))
}

/// `socket.gethostname()` (`uname -n`, as `gethostname(2)`).
fn hostname() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer and its length are passed together.
    let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if result != 0 {
        return String::new();
    }
    let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

pub fn render(info: &Value, qr: bool) -> Result<String, String> {
    let addresses = info["addresses"].as_array().ok_or("pairing info has no addresses")?;
    let best = addresses.first().ok_or("pairing info has no addresses")?;
    let token = info["token"].as_str().unwrap_or_default();
    let mut lines = vec![format!("Pair a phone with {}", info["name"].as_str().unwrap_or_default()), String::new()];
    for address in addresses {
        let transport = address["transport"].as_str().unwrap_or_default();
        lines.push(format!("  {transport:<10} {}", address["url"].as_str().unwrap_or_default()));
    }
    lines.push(format!(
        "  Token      {}",
        if token.is_empty() { "none: this Core serves the network without a token" } else { token }
    ));
    lines.push(String::new());
    lines.push(format!("Link ({}):", best["transport"].as_str().unwrap_or_default()));
    let link = best["link"].as_str().unwrap_or_default();
    lines.push(format!("  {link}"));
    lines.push(String::new());
    if qr {
        lines.extend(qr_lines(link)?);
        lines.push(String::new());
    }
    lines.push("In Nexus on the phone: Connect, scan this code or paste the link. Use only on a trusted network.".into());
    Ok(lines.join("\n"))
}

