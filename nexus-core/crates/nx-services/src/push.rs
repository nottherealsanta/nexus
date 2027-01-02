//! Web Push for an installed PWA: VAPID keys, subscriptions and notifications.
//!
//! The phone's service worker can be woken while the app is closed, so Core sends a small JSON notification over the
//! browser's push service. This module only sends; the server's event bus watcher observes root session finishes,
//! approvals, questions and automation notifications.
//!
//! State lives under `$NEXUS10_HOME/push/`: `vapid.json` (private key and the public key browsers use as
//! `applicationServerKey`) and `subscriptions.json`. Both are mode 0600. Sending runs off the event loop and never in a
//! turn's way; a push service's 404/410 removes that subscription.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use nx_base::files::{private_dir, write_private};
use nx_base::json::PyOptions;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use ring::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;

use crate::util::{Clock, head, lock};

/// Apple's push service rejects some VAPID subjects. A real-looking mailto is accepted; deployments can override it
/// with an explicit contact URL.
pub const DEFAULT_SUBJECT: &str = "mailto:nexus@example.com";
pub const MAX_TITLE: usize = 80;
pub const MAX_BODY: usize = 200;
pub const QUEUE_MAX: usize = 64;
pub const PRESENCE_WINDOW: f64 = 180.0;

type Result<T> = std::result::Result<T, crate::CoreError>;

/// The little a notification needs to know about a session.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub root_id: String,
    pub root_title: String,
    /// Whether the root is a General session (`kind` manager or chat): it sends no notifications.
    pub general: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Notification {
    /// permission | question | finished | automation | scheduled | test
    pub kind: String,
    pub title: String,
    pub body: String,
    pub session_id: Option<String>,
    pub tag: String,
}

impl Notification {
    pub fn payload(&self) -> Map<String, Value> {
        let value = json!({"title": self.title, "body": self.body, "sessionId": self.session_id,
                           "tag": self.tag, "kind": self.kind});
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }
}

pub type SessionLookup<'a> = &'a (dyn Fn(Option<&str>) -> Option<SessionInfo> + Send + Sync);
pub type BusyLookup<'a> = &'a (dyn Fn(&str) -> bool + Send + Sync);

/// Why a push could not be sent. A push service status code tells whether the subscription is gone.
#[derive(Clone, Debug, PartialEq)]
pub struct PushError {
    pub status: Option<u16>,
    pub message: String,
}

impl PushError {
    pub fn status(status: u16, message: impl Into<String>) -> Self {
        Self { status: Some(status), message: message.into() }
    }

    pub fn other(message: impl Into<String>) -> Self {
        Self { status: None, message: message.into() }
    }
}

impl std::fmt::Display for PushError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PushError {}

/// Where a notification is sent. Tests replace it; the default posts to the subscription's endpoint.
#[async_trait]
pub trait Sender: Send + Sync {
    async fn send(
        &self,
        subscription: &Value,
        data: &str,
        vapid: &Vapid,
        claims: &Map<String, Value>,
    ) -> std::result::Result<(), PushError>;
}

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn b64_decode(text: &str) -> Option<Vec<u8>> {
    let padded = match text.len() % 4 {
        2 => format!("{text}=="),
        3 => format!("{text}="),
        _ => text.to_owned(),
    };
    URL_SAFE_NO_PAD.decode(padded.trim_end_matches('=')).ok()
}

/// A VAPID key pair: P-256, kept as a PKCS#8 private key PEM like Python's `py_vapid`.
#[derive(Clone)]
pub struct Vapid {
    secret: p256::SecretKey,
    signing: SigningKey,
}

impl std::fmt::Debug for Vapid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Vapid([private])")
    }
}

impl Vapid {
    pub fn generate() -> std::result::Result<Self, String> {
        for _ in 0..16 {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
            if let Ok(secret) = p256::SecretKey::from_slice(&bytes) {
                let signing = SigningKey::from(&secret);
                return Ok(Self { secret, signing });
            }
        }
        Err("cannot generate a P-256 key".into())
    }

    /// `Vapid.from_pem`: an existing key file keeps working.
    pub fn from_pem(pem: &[u8]) -> std::result::Result<Self, String> {
        let text = std::str::from_utf8(pem).map_err(|e| e.to_string())?;
        let secret = p256::SecretKey::from_pkcs8_pem(text).map_err(|e| e.to_string())?;
        let signing = SigningKey::from(&secret);
        Ok(Self { secret, signing })
    }

    pub fn private_pem(&self) -> String {
        self.secret.to_pkcs8_pem(LineEnding::LF).map(|pem| pem.to_string()).unwrap_or_default()
    }

    /// The uncompressed P-256 point (65 bytes, first byte 4).
    pub fn public_bytes(&self) -> Vec<u8> {
        self.secret.public_key().to_sec1_point(false).as_bytes().to_vec()
    }

    /// The base64url uncompressed point browsers pass as `applicationServerKey`.
    pub fn public_key(&self) -> String {
        b64(&self.public_bytes())
    }

    /// The `Authorization` header of RFC 8292: `vapid t=<jwt>,k=<public key>`.
    pub fn authorization(&self, endpoint: &str, subject: &str, now: f64) -> Result<String> {
        let origin = origin_of(endpoint)
            .ok_or_else(|| crate::CoreError::Invalid(format!("push subscription endpoint is not a URL: {endpoint}")))?;
        if !valid_subject(subject) {
            return Err(crate::CoreError::Invalid(
                "Missing 'sub' from claims. 'sub' is your admin email as a mailto: link.".into(),
            ));
        }
        let claims = json!({"aud": origin, "exp": now as i64 + 12 * 60 * 60, "sub": subject});
        let claims = match claims {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        Ok(self.token(&claims))
    }

    fn token(&self, claims: &Map<String, Value>) -> String {
        let header = b64(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims =
            b64(nx_base::json::py_dumps(&Value::Object(claims.clone()), &PyOptions::compact().sorted()).as_bytes());
        let token = format!("{header}.{claims}");
        let signature: Signature = self.signing.sign(token.as_bytes());
        format!("vapid t={}.{},k={}", token, b64(&signature.to_bytes()), b64(&self.public_bytes()))
    }
}

/// `py_vapid`'s check of the contact subject.
fn valid_subject(subject: &str) -> bool {
    static PATTERN: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?i)^(?:(mailto:.+@((localhost|[%\w-]+(\.[%\w-]+)+|([0-9a-f]{1,4}):+([0-9a-f]{1,4})?)))",
            r"|https://(localhost|[\w-]+\.[\w\.-]+|([0-9a-f]{1,4}:+)+([0-9a-f]{1,4})?)$)",
        ))
        .ok()
    });
    PATTERN.as_ref().is_some_and(|p| p.is_match(subject))
}

/// `scheme://host[:port]` of an endpoint.
fn origin_of(endpoint: &str) -> Option<String> {
    let (scheme, rest) = endpoint.split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let authority: String = rest.split(['/', '?', '#']).next()?.to_owned();
    if authority.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{authority}"))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).unwrap_or_else(|_| unreachable!());
    mac.update(data);
    let out = mac.finalize().into_bytes();
    out.into()
}

/// HKDF-SHA256 (RFC 5869), as `cryptography`'s HKDF uses it.
fn hkdf(salt: &[u8], ikm: &[u8], info: &[&[u8]], length: usize) -> Vec<u8> {
    let prk = hmac_sha256(salt, ikm);
    let mut out = Vec::with_capacity(length);
    let mut previous: Vec<u8> = Vec::new();
    let mut counter = 1u8;
    while out.len() < length {
        let mut input = Vec::with_capacity(previous.len() + info.iter().map(|i| i.len()).sum::<usize>() + 1);
        input.extend(&previous);
        for part in info {
            input.extend_from_slice(part);
        }
        input.push(counter);
        previous = hmac_sha256(&prk, &input).to_vec();
        out.extend(&previous);
        counter = counter.wrapping_add(1);
    }
    out.truncate(length);
    out
}

/// RFC 8291 `aes128gcm` encryption with a fresh ephemeral key and salt.
pub fn encrypt(
    payload: &[u8],
    receiver_public: &[u8],
    auth_secret: &[u8],
    salt: Option<[u8; 16]>,
) -> std::result::Result<Vec<u8>, String> {
    encrypt_inner(payload, receiver_public, auth_secret, salt, None)
}

/// The same with a given ephemeral key, for RFC 8291 test vectors and fixtures.
#[doc(hidden)]
pub fn encrypt_with(
    payload: &[u8],
    receiver_public: &[u8],
    auth_secret: &[u8],
    salt: [u8; 16],
    ephemeral: &p256::SecretKey,
) -> std::result::Result<Vec<u8>, String> {
    encrypt_inner(payload, receiver_public, auth_secret, Some(salt), Some(ephemeral))
}

fn encrypt_inner(
    payload: &[u8],
    receiver_public: &[u8],
    auth_secret: &[u8],
    salt: Option<[u8; 16]>,
    ephemeral: Option<&p256::SecretKey>,
) -> std::result::Result<Vec<u8>, String> {
    let peer = p256::PublicKey::from_sec1_bytes(receiver_public).map_err(|e| e.to_string())?;
    if auth_secret.len() != 16 {
        return Err("push subscription auth secret must be 16 bytes".into());
    }
    let mut salt = salt.unwrap_or([0; 16]);
    if salt == [0; 16] {
        getrandom::fill(&mut salt).map_err(|e| e.to_string())?;
    }
    let generated;
    let ephemeral = match ephemeral {
        Some(ephemeral) => ephemeral,
        None => {
            generated = Vapid::generate()?.secret;
            &generated
        }
    };
    let as_public = ephemeral.public_key().to_sec1_point(false);
    let shared = p256::ecdh::diffie_hellman(ephemeral.to_nonzero_scalar(), peer.as_affine());
    let ecdh = shared.raw_secret_bytes();
    let mut key_info = Vec::with_capacity(19 + receiver_public.len() + as_public.as_bytes().len());
    key_info.extend(b"WebPush: info\0");
    key_info.extend(receiver_public);
    key_info.extend(as_public.as_bytes());
    let ikm = hkdf(auth_secret, ecdh, &[&key_info], 32);
    let cek = hkdf(&salt, &ikm, &[b"Content-Encoding: aes128gcm\0"], 16);
    let nonce: [u8; 12] = hkdf(&salt, &ikm, &[b"Content-Encoding: nonce\0"], 12).try_into().map_err(|_| "bad nonce")?;
    let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek).map_err(|e| e.to_string())?);
    const RS: usize = 4096;
    const OVERHEAD: usize = 17;
    let chunk = RS - OVERHEAD;
    let mut body = Vec::new();
    let mut counter: u64 = 0;
    let mut offset = 0;
    loop {
        let end = (offset + chunk).min(payload.len());
        let last = end >= payload.len();
        let mut record = payload[offset..end].to_vec();
        record.push(if last { 2 } else { 1 });
        let mut record_nonce = nonce;
        let masked = counter ^ u64::from_be_bytes(record_nonce[4..12].try_into().unwrap_or([0; 8]));
        record_nonce[4..12].copy_from_slice(&masked.to_be_bytes());
        key.seal_in_place_append_tag(Nonce::assume_unique_for_key(record_nonce), Aad::empty(), &mut record)
            .map_err(|e| e.to_string())?;
        body.extend(record);
        offset = end;
        counter += 1;
        if last {
            break;
        }
    }
    let keyid = as_public.as_bytes();
    let mut out = Vec::with_capacity(21 + keyid.len() + body.len());
    out.extend(salt);
    out.extend((RS as u32).to_be_bytes());
    out.push(keyid.len() as u8);
    out.extend(keyid);
    out.extend(body);
    Ok(out)
}

/// Decrypt an `aes128gcm` body with the receiver's private key (tests and debugging).
pub fn decrypt(
    body: &[u8],
    receiver_private: &p256::SecretKey,
    auth_secret: &[u8],
) -> std::result::Result<Vec<u8>, String> {
    if body.len() < 21 {
        return Err("body too short".into());
    }
    let salt = &body[..16];
    let rs = u32::from_be_bytes([body[16], body[17], body[18], body[19]]) as usize;
    let keyid_len = body[20] as usize;
    let keyid = body.get(21..21 + keyid_len).ok_or("keyid too short")?;
    let records = &body[21 + keyid_len..];
    let peer = p256::PublicKey::from_sec1_bytes(keyid).map_err(|e| e.to_string())?;
    let shared = p256::ecdh::diffie_hellman(receiver_private.to_nonzero_scalar(), peer.as_affine());
    let ecdh = shared.raw_secret_bytes();
    let receiver_public = receiver_private.public_key().to_sec1_point(false);
    let mut key_info = Vec::new();
    key_info.extend(b"WebPush: info\0");
    key_info.extend(receiver_public.as_bytes());
    key_info.extend(keyid);
    let ikm = hkdf(auth_secret, ecdh, &[&key_info], 32);
    let cek = hkdf(salt, &ikm, &[b"Content-Encoding: aes128gcm\0"], 16);
    let nonce: [u8; 12] = hkdf(salt, &ikm, &[b"Content-Encoding: nonce\0"], 12).try_into().map_err(|_| "bad nonce")?;
    let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek).map_err(|e| e.to_string())?);
    if rs < 18 {
        return Err("record size too small".into());
    }
    let mut out = Vec::new();
    let mut counter: u64 = 0;
    let mut offset = 0;
    while offset < records.len() {
        let end = (offset + rs).min(records.len());
        let mut record = records[offset..end].to_vec();
        let mut record_nonce = nonce;
        let masked = counter ^ u64::from_be_bytes(record_nonce[4..12].try_into().unwrap_or([0; 8]));
        record_nonce[4..12].copy_from_slice(&masked.to_be_bytes());
        let plain = key
            .open_in_place(Nonce::assume_unique_for_key(record_nonce), Aad::empty(), &mut record)
            .map_err(|e| e.to_string())?;
        let last = plain.last().copied();
        let content = plain.get(..plain.len().saturating_sub(1)).unwrap_or_default();
        out.extend(content);
        offset = end;
        counter += 1;
        if last == Some(2) {
            return Ok(out);
        }
    }
    Err("no last record".into())
}

fn one_line(value: &Value, limit: usize) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Null => return String::new(),
        other => nx_base::json::py_dumps(other, &PyOptions::default().unicode()),
    };
    // The line breaks of `str.splitlines`.
    let lines: Vec<&str> = text
        .split(['\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}'])
        .map(nx_base::compat::py_strip)
        .filter(|l| !l.is_empty())
        .collect();
    let Some(line) = lines.first() else { return String::new() };
    if line.chars().count() > limit { format!("{}…", head(line, limit - 1).trim_end()) } else { (*line).to_owned() }
}

/// One line for an approval notification: the reason (as the clients show it), else the command, file, URL or first
/// argument the tool asks about.
pub fn compact_approval(request: &Value) -> String {
    let truthy = |value: &Value| match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    };
    let empty = Map::new();
    let args = request["args"].as_object().unwrap_or(&empty);
    let arg = |key: &str| args.get(key).unwrap_or(&Value::Null);
    let mut line = one_line(&request["reason"], MAX_BODY);
    if line.is_empty() {
        line = one_line(arg("reason"), MAX_BODY);
    }
    if !line.is_empty() {
        return line;
    }
    let tool = request["tool"].as_str().unwrap_or_default();
    if tool == "bash" {
        let command = if truthy(arg("command")) { arg("command") } else { arg("cmd") };
        line = one_line(command, MAX_BODY);
    } else if tool == "patch" {
        let patch = if args.contains_key("patch") { arg("patch") } else { arg("input") };
        if let Some(patch) = patch.as_str() {
            for candidate in patch.lines() {
                if ["*** Update File:", "*** Add File:", "*** Delete File:"].iter().any(|p| candidate.starts_with(p)) {
                    line = one_line(&candidate.split_once(':').map(|(_, r)| r).unwrap_or("").into(), MAX_BODY);
                    break;
                }
            }
        }
        if line.is_empty() {
            line = one_line(arg("path"), MAX_BODY);
        }
    } else {
        for key in ["path", "file_path", "url", "query", "name"] {
            line = one_line(arg(key), MAX_BODY);
            if !line.is_empty() {
                break;
            }
        }
    }
    if line.is_empty()
        && let Some(first) = args.values().next()
    {
        line = one_line(first, MAX_BODY);
    }
    if line.is_empty() {
        line = one_line(&Value::String(tool.to_owned()), MAX_BODY);
    }
    if line.is_empty() { "Nexus needs your approval".into() } else { line }
}

/// The first question, with a count when the agent asked more.
pub fn question_text(request: &Value) -> String {
    let fallback = "Nexus has a question";
    let Some(questions) = request["questions"].as_array().filter(|q| !q.is_empty()) else {
        return fallback.into();
    };
    let first = &questions[0];
    let question = if first.is_object() { &first["question"] } else { &Value::Null };
    let text = one_line(question, MAX_BODY);
    let mut text = if text.is_empty() { fallback.to_owned() } else { text };
    if questions.len() > 1 {
        text = one_line(&Value::String(format!("{text} (+{} more)", questions.len() - 1)), MAX_BODY);
    }
    text
}

fn write_json(path: &Path, data: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        private_dir(parent).or_else(|e| if parent.is_dir() { Ok(()) } else { Err(e) })?;
    }
    let text = nx_base::json::py_dumps(data, &PyOptions::compact());
    write_private(path, text.as_bytes())
}

fn read_json(path: &Path) -> Option<Value> {
    match std::fs::read_to_string(path) {
        Ok(text) => match nx_base::json::loads(&text) {
            Ok(value) => Some(value),
            Err(_) => {
                tracing::warn!("push: ignoring unreadable {}", path.display());
                None
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => {
            tracing::warn!("push: ignoring unreadable {}", path.display());
            None
        }
    }
}

/// The browser's `PushSubscription.toJSON()`, keeping only what sending needs.
pub fn subscription(raw: &Value) -> std::result::Result<Value, String> {
    let Some(map) = raw.as_object() else { return Err("push subscription must be an object".into()) };
    let endpoint = map.get("endpoint").and_then(Value::as_str).filter(|e| !nx_base::compat::py_strip(e).is_empty());
    let Some(endpoint) = endpoint else { return Err("push subscription needs a non-empty endpoint".into()) };
    let Some(keys) = map.get("keys").and_then(Value::as_object) else {
        return Err("push subscription needs keys".into());
    };
    let key = |name: &str| keys.get(name).and_then(Value::as_str).filter(|v| !v.is_empty());
    let (Some(p256dh), Some(auth)) = (key("p256dh"), key("auth")) else {
        return Err("push subscription needs keys.p256dh and keys.auth".into());
    };
    Ok(json!({"endpoint": endpoint, "keys": {"p256dh": p256dh, "auth": auth}}))
}

/// The default sender: RFC 8291 encryption, RFC 8292 VAPID, POST to the endpoint.
pub struct WebPushSender {
    pub client: reqwest::Client,
}

impl Default for WebPushSender {
    fn default() -> Self {
        Self {
            client: reqwest::Client::builder()
                // pywebpush sends through `requests`.
                .user_agent("python-requests/2.34.2")
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }
}

#[async_trait]
impl Sender for WebPushSender {
    async fn send(
        &self,
        subscription: &Value,
        data: &str,
        vapid: &Vapid,
        claims: &Map<String, Value>,
    ) -> std::result::Result<(), PushError> {
        let endpoint = subscription["endpoint"].as_str().unwrap_or_default();
        let p256dh = subscription["keys"]["p256dh"].as_str().unwrap_or_default();
        let auth = subscription["keys"]["auth"].as_str().unwrap_or_default();
        let receiver = b64_decode(p256dh).ok_or_else(|| PushError::other("bad p256dh"))?;
        let secret = b64_decode(auth).ok_or_else(|| PushError::other("bad auth"))?;
        let body = encrypt(data.as_bytes(), &receiver, &secret, None).map_err(PushError::other)?;
        let subject = claims.get("sub").and_then(Value::as_str).unwrap_or(DEFAULT_SUBJECT);
        let now = claims.get("exp").and_then(Value::as_f64).map_or(nx_base::time::now(), |exp| exp - 12.0 * 3600.0);
        let authorization = vapid.authorization(endpoint, subject, now).map_err(|e| PushError::other(e.to_string()))?;
        let response = self
            .client
            .post(endpoint)
            .header("authorization", authorization)
            .header("content-encoding", "aes128gcm")
            .header("ttl", (12 * 60 * 60).to_string())
            .header("content-type", "application/octet-stream")
            .body(body)
            .send()
            .await
            .map_err(|e| PushError::other(e.to_string()))?;
        if response.status().as_u16() > 202 {
            let status = response.status().as_u16();
            let reason = response.status().canonical_reason().unwrap_or("");
            let text = response.text().await.unwrap_or_default();
            return Err(PushError::status(status, format!("Push failed: {status} {reason}\nResponse body:{text}")));
        }
        Ok(())
    }
}

struct Stored {
    keys: Option<Vapid>,
    subscriptions: Option<Map<String, Value>>,
    busy_roots: HashSet<String>,
    turn_errors: HashMap<String, String>,
    notified_sends: indexmap::IndexMap<String, ()>,
    last_active: HashMap<String, f64>,
}

struct Queue {
    sender: mpsc::Sender<Option<Map<String, Value>>>,
}

struct Inner {
    directory: Option<PathBuf>,
    sender: Arc<dyn Sender>,
    subject: Option<String>,
    clock: Clock,
    monotonic: Clock,
    stored: Mutex<Stored>,
    queue: Mutex<Option<Queue>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    pending: Arc<AtomicUsize>,
    drained: Arc<Notify>,
}

/// Web Push for an installed PWA. Share it in an `Arc`.
#[derive(Clone)]
pub struct PushService(Arc<Inner>);

impl PushService {
    pub fn new(directory: Option<PathBuf>, sender: Arc<dyn Sender>, subject: Option<String>, clock: Clock) -> Self {
        let start = Instant::now();
        let monotonic = Arc::new(move || start.elapsed().as_secs_f64());
        Self::with_clock(directory, sender, subject, clock, monotonic)
    }

    pub fn with_clock(
        directory: Option<PathBuf>,
        sender: Arc<dyn Sender>,
        subject: Option<String>,
        clock: Clock,
        monotonic: Clock,
    ) -> Self {
        Self(Arc::new(Inner {
            directory,
            sender,
            subject,
            clock,
            monotonic,
            stored: Mutex::new(Stored {
                keys: None,
                subscriptions: None,
                busy_roots: HashSet::new(),
                turn_errors: HashMap::new(),
                notified_sends: indexmap::IndexMap::new(),
                last_active: HashMap::new(),
            }),
            queue: Mutex::new(None),
            worker: Mutex::new(None),
            pending: Arc::new(AtomicUsize::new(0)),
            drained: Arc::new(Notify::new()),
        }))
    }

    /// `<home>/push` when no directory was given.
    pub fn dir(&self) -> Result<PathBuf> {
        if let Some(dir) = &self.0.directory {
            return Ok(dir.clone());
        }
        let home = nx_base::paths::home().map_err(|e| crate::CoreError::Internal(e.to_string()))?;
        Ok(home.join("push"))
    }

    pub fn vapid_path(&self) -> Result<PathBuf> {
        Ok(self.dir()?.join("vapid.json"))
    }

    pub fn subscriptions_path(&self) -> Result<PathBuf> {
        Ok(self.dir()?.join("subscriptions.json"))
    }

    pub fn subject(&self) -> String {
        self.0
            .subject
            .clone()
            .or_else(|| std::env::var("NEXUS_PUSH_SUBJECT").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| DEFAULT_SUBJECT.to_owned())
    }

    fn load_keys(&self) -> Result<Vapid> {
        let mut stored = lock(&self.0.stored);
        if let Some(keys) = &stored.keys {
            return Ok(keys.clone());
        }
        let path = self.vapid_path()?;
        let data = read_json(&path);
        let mut vapid = data.as_ref().and_then(|v| v["private_key"].as_str()).and_then(|pem| {
            // A damaged file is replaced rather than breaking every send.
            Vapid::from_pem(pem.as_bytes())
                .map_err(|_| tracing::warn!("push: {} is not a usable VAPID key; generating a new one", path.display()))
                .ok()
        });
        if vapid.is_none() {
            let generated = Vapid::generate().map_err(crate::CoreError::Internal)?;
            write_json(&path, &json!({"private_key": generated.private_pem(), "public_key": generated.public_key()}))
                .map_err(|e| crate::CoreError::Internal(e.to_string()))?;
            tracing::info!("push: generated VAPID keys at {}", path.display());
            vapid = Some(generated);
        }
        let vapid = vapid.ok_or_else(|| crate::CoreError::Internal("no VAPID key".into()))?;
        stored.keys = Some(vapid.clone());
        Ok(vapid)
    }

    /// The base64url uncompressed P-256 point browsers pass as `applicationServerKey`.
    pub fn public_key(&self) -> Result<String> {
        Ok(self.load_keys()?.public_key())
    }

    fn stored_subscriptions(&self, stored: &mut Stored) -> Result<Map<String, Value>> {
        if let Some(subscriptions) = &stored.subscriptions {
            return Ok(subscriptions.clone());
        }
        let path = self.subscriptions_path()?;
        let data = read_json(&path);
        let mut subscriptions = Map::new();
        match data {
            Some(Value::Array(items)) => {
                for raw in items {
                    if let Ok(sub) = subscription(&raw) {
                        let endpoint = sub["endpoint"].as_str().unwrap_or_default().to_owned();
                        subscriptions.insert(endpoint, sub);
                    }
                }
            }
            Some(_) => tracing::warn!("push: ignoring malformed {}", path.display()),
            None => {}
        }
        stored.subscriptions = Some(subscriptions.clone());
        Ok(subscriptions)
    }

    /// Add or replace a browser subscription for its endpoint (idempotent).
    pub fn subscribe(&self, raw: &Value) -> std::result::Result<(), String> {
        let sub = subscription(raw)?;
        let mut stored = lock(&self.0.stored);
        let mut subscriptions = self.stored_subscriptions(&mut stored).map_err(|e| e.to_string())?;
        let endpoint = sub["endpoint"].as_str().unwrap_or_default().to_owned();
        subscriptions.insert(endpoint, sub);
        let list: Vec<Value> = subscriptions.values().cloned().collect();
        write_json(&self.subscriptions_path().map_err(|e| e.to_string())?, &Value::Array(list))
            .map_err(|e| e.to_string())?;
        stored.subscriptions = Some(subscriptions);
        Ok(())
    }

    /// Forget an endpoint; an unknown endpoint is a no-op.
    pub fn unsubscribe(&self, raw: &Value) -> std::result::Result<(), String> {
        let endpoint = raw.get("endpoint").and_then(Value::as_str).filter(|e| !nx_base::compat::py_strip(e).is_empty());
        let Some(endpoint) = endpoint else {
            return Err("push subscription needs a non-empty endpoint".into());
        };
        let mut stored = lock(&self.0.stored);
        let mut subscriptions = self.stored_subscriptions(&mut stored).map_err(|e| e.to_string())?;
        if subscriptions.remove(endpoint).is_some() {
            let list: Vec<Value> = subscriptions.values().cloned().collect();
            write_json(&self.subscriptions_path().map_err(|e| e.to_string())?, &Value::Array(list))
                .map_err(|e| e.to_string())?;
            stored.subscriptions = Some(subscriptions);
        }
        Ok(())
    }

    pub fn subscriptions(&self) -> Vec<Value> {
        let mut stored = lock(&self.0.stored);
        self.stored_subscriptions(&mut stored).map(|m| m.values().cloned().collect()).unwrap_or_default()
    }

    fn remove_if_present(&self, endpoint: &str) {
        let mut stored = lock(&self.0.stored);
        let Ok(mut subscriptions) = self.stored_subscriptions(&mut stored) else { return };
        if subscriptions.remove(endpoint).is_some() {
            let list: Vec<Value> = subscriptions.values().cloned().collect();
            if let Ok(path) = self.subscriptions_path()
                && let Err(e) = write_json(&path, &Value::Array(list))
            {
                tracing::warn!("push: cannot write {}: {e}", path.display());
            }
            stored.subscriptions = Some(subscriptions);
        }
    }

    // -- event triggers ---------------------------------------------------------------------------------------------

    /// Turn one bus event into a notification, mirroring the native client.
    ///
    /// `session` answers a session's title and root; `busy` says whether that root (or a child) is still running. A
    /// busy root finishing notifies the root's session once, as the native client does.
    pub fn observe(&self, event: &Value, session: SessionLookup<'_>, busy: BusyLookup<'_>) {
        if let Err(error) = self.observe_inner(event, session, busy) {
            tracing::warn!("push: failed to handle {}: {error}", event["type"]);
        }
    }

    fn observe_inner(
        &self,
        event: &Value,
        session: SessionLookup<'_>,
        busy: BusyLookup<'_>,
    ) -> std::result::Result<(), String> {
        let kind = event["type"].as_str().unwrap_or_default();
        let data = if event["data"].is_object() { &event["data"] } else { &Value::Null };
        let sid = event["session_id"].as_str().filter(|s| !s.is_empty());
        if kind == "automation.notified" {
            let run_session = data["session"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            if run_session.as_deref().and_then(|id| session(Some(id))).is_some_and(|info| info.general) {
                return Ok(());
            }
            let title = [one_line(&data["title"], MAX_TITLE), one_line(&data["name"], MAX_TITLE)]
                .into_iter()
                .find(|t| !t.is_empty())
                .unwrap_or_else(|| "Automation".into());
            let tag = format!("automation:{}", nx_base::ids::token_hex(8));
            self.submit(Notification {
                kind: "automation".into(),
                title,
                body: data["message"].as_str().unwrap_or_default().to_owned(),
                session_id: run_session,
                tag,
            })?;
            return Ok(());
        }
        if kind == "permission.asked" && sid.is_some() {
            let sid = sid.unwrap_or_default();
            if let Some(info) = session(Some(sid)).filter(|info| !info.general) {
                let title = one_line(&Value::String(info.title), MAX_TITLE);
                self.submit(Notification {
                    kind: "permission".into(),
                    title: if title.is_empty() { "Nexus".into() } else { title },
                    body: compact_approval(data),
                    session_id: Some(sid.to_owned()),
                    tag: format!("permission:{sid}"),
                })?;
            }
            return Ok(());
        }
        if kind == "question.asked" && sid.is_some() {
            let sid = sid.unwrap_or_default();
            if let Some(info) = session(Some(sid)).filter(|info| !info.general) {
                let title = one_line(&Value::String(info.title), MAX_TITLE);
                self.submit(Notification {
                    kind: "question".into(),
                    title: if title.is_empty() { "Nexus".into() } else { title },
                    body: question_text(data),
                    session_id: Some(sid.to_owned()),
                    tag: format!("question:{sid}"),
                })?;
            }
            return Ok(());
        }
        if kind == "session.error" && sid.is_some() {
            if let Some(info) = session(sid).filter(|info| !info.general) {
                let message = one_line(&data["message"], MAX_BODY);
                lock(&self.0.stored)
                    .turn_errors
                    .insert(info.root_id.clone(), if message.is_empty() { "Unknown error".into() } else { message });
            }
            return Ok(());
        }
        if kind == "scheduled_send.updated" {
            self.observe_scheduled_send(&data["scheduled_send"])?;
            return Ok(());
        }
        // The native client also checks turn.recovered and session create/update/delete; every ordinary finish arrives
        // here as session.status.
        if kind != "session.status" || sid.is_none() {
            return Ok(());
        }
        if data["ticket_notice"].as_bool() == Some(true) {
            return Ok(());
        }
        let Some(info) = session(sid).filter(|info| !info.general) else { return Ok(()) };
        let root = info.root_id.clone();
        if data["status"] == "busy" {
            let mut stored = lock(&self.0.stored);
            stored.turn_errors.remove(&root);
            stored.busy_roots.insert(root);
            return Ok(());
        }
        if data["status"] != "idle" || !lock(&self.0.stored).busy_roots.contains(&root) || busy(&root) {
            return Ok(());
        }
        let error = {
            let mut stored = lock(&self.0.stored);
            stored.busy_roots.remove(&root);
            stored.turn_errors.remove(&root)
        };
        let title = one_line(&Value::String(info.root_title), MAX_TITLE);
        let body = match error {
            Some(error) => one_line(&Value::String(format!("Failed: {error}")), MAX_BODY),
            None => "Finished".into(),
        };
        self.submit(Notification {
            kind: "finished".into(),
            title: if title.is_empty() { "Nexus".into() } else { title },
            body,
            session_id: Some(root.clone()),
            tag: format!("finished:{root}"),
        })
    }

    /// A scheduled send that failed gets one notification; dismissing it later sends nothing.
    fn observe_scheduled_send(&self, record: &Value) -> std::result::Result<(), String> {
        if !record.is_object() || record["state"] != "failed" || record["dismissed"] == true {
            return Ok(());
        }
        let Some(ident) = record["id"].as_str().filter(|i| !i.is_empty()) else { return Ok(()) };
        {
            let mut stored = lock(&self.0.stored);
            if stored.notified_sends.contains_key(ident) {
                return Ok(());
            }
            stored.notified_sends.insert(ident.to_owned(), ());
            while stored.notified_sends.len() > 256 {
                stored.notified_sends.shift_remove_index(0);
            }
        }
        // `project_name` is the display name kept at create time; older rows only have the project id.
        let project = [one_line(&record["project_name"], MAX_TITLE), one_line(&record["project"], MAX_TITLE)]
            .into_iter()
            .find(|t| !t.is_empty())
            .unwrap_or_default();
        let error = one_line(&record["error"], MAX_BODY);
        let error = if error.is_empty() { "Unknown error".into() } else { error };
        let body =
            if project.is_empty() { error } else { one_line(&Value::String(format!("{project}: {error}")), MAX_BODY) };
        let session_id = record["session_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        self.submit(Notification {
            kind: "scheduled".into(),
            title: "Scheduled message not sent".into(),
            body,
            session_id,
            tag: format!("scheduled:{ident}"),
        })
    }

    // -- delivery ---------------------------------------------------------------------------------------------------

    pub fn record_presence(&self, client: &str) {
        lock(&self.0.stored).last_active.insert(client.to_owned(), (self.0.monotonic)());
    }

    fn ensure_worker(&self) -> Option<tokio::runtime::Handle> {
        let handle = tokio::runtime::Handle::try_current().ok()?;
        let mut worker = lock(&self.0.worker);
        if worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return Some(handle);
        }
        let (sender, mut receiver) = mpsc::channel::<Option<Map<String, Value>>>(QUEUE_MAX);
        *lock(&self.0.queue) = Some(Queue { sender });
        let this = self.clone();
        *worker = Some(handle.spawn(async move {
            while let Some(item) = receiver.recv().await {
                let Some(payload) = item else { break };
                if let Err(error) = this.deliver(&Value::Object(payload)).await {
                    tracing::warn!("push: delivery failed: {error}");
                }
                let pending = this.0.pending.fetch_sub(1, Ordering::SeqCst).saturating_sub(1);
                if pending == 0 {
                    this.0.drained.notify_waiters();
                }
            }
        }));
        Some(handle)
    }

    fn submit(&self, notification: Notification) -> std::result::Result<(), String> {
        if tokio::runtime::Handle::try_current().is_err() {
            return Err("no async runtime for the push sender".into());
        }
        self.ensure_worker();
        let queue = lock(&self.0.queue);
        let Some(queue) = queue.as_ref() else { return Err("no push queue".into()) };
        self.0.pending.fetch_add(1, Ordering::SeqCst);
        match queue.sender.try_send(Some(notification.payload())) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.0.pending.fetch_sub(1, Ordering::SeqCst);
                tracing::warn!("push: notification queue is full; dropping {}", notification.tag);
                Ok(())
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.0.pending.fetch_sub(1, Ordering::SeqCst);
                Err("the push sender stopped".into())
            }
        }
    }

    pub async fn close(&self) {
        let worker = lock(&self.0.worker).take();
        let Some(worker) = worker else { return };
        let queue = lock(&self.0.queue).take();
        if let Some(queue) = queue
            && queue.sender.try_send(None).is_err()
        {
            worker.abort();
        }
        let _ = worker.await;
    }

    /// Wait until queued notifications have been delivered (tests and shutdown).
    pub async fn drain(&self) {
        loop {
            let notified = self.0.drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.0.pending.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }

    pub async fn send_test(&self) -> Result<Value> {
        let payload = Notification {
            kind: "test".into(),
            title: "Nexus".into(),
            body: "Test notification".into(),
            session_id: None,
            tag: "test".into(),
        }
        .payload();
        self.deliver(&Value::Object(payload)).await
    }

    async fn deliver(&self, payload: &Value) -> Result<Value> {
        if payload["kind"] != "test" {
            let now = (self.0.monotonic)();
            let mut stored = lock(&self.0.stored);
            let active: Vec<String> = stored.last_active.keys().cloned().collect();
            for client in active {
                let last_active = stored.last_active.get(&client).copied().unwrap_or_default();
                let age = now - last_active;
                if age >= PRESENCE_WINDOW {
                    stored.last_active.remove(&client);
                } else if client != "rune-phone" {
                    tracing::debug!("push: suppressed for active {client} (age {age:.1}s)");
                    return Ok(json!({"sent": 0, "failed": 0}));
                }
            }
        }
        let subscriptions = self.subscriptions();
        if subscriptions.is_empty() {
            return Ok(json!({"sent": 0, "failed": 0}));
        }
        let results = futures::future::join_all(subscriptions.iter().map(|sub| self.send_one(payload, sub))).await;
        let sent = results.iter().filter(|ok| **ok).count();
        Ok(json!({"sent": sent, "failed": results.len() - sent}))
    }

    async fn send_one(&self, payload: &Value, subscription: &Value) -> bool {
        let endpoint = subscription["endpoint"].as_str().unwrap_or_default().to_owned();
        let data = nx_base::json::py_dumps(payload, &PyOptions::compact());
        let claims = {
            let mut claims = Map::new();
            claims.insert("sub".into(), Value::String(self.subject()));
            claims
        };
        let vapid = match self.load_keys() {
            Ok(vapid) => vapid,
            Err(error) => {
                tracing::warn!("push: send to {endpoint} failed: {error}");
                return false;
            }
        };
        let claims_for_vapid = {
            let mut c = claims.clone();
            if let Some(origin) = origin_of(&endpoint) {
                c.insert("aud".into(), Value::String(origin));
            }
            let exp = (self.0.clock)() as i64 + 12 * 60 * 60;
            c.insert("exp".into(), Value::from(exp));
            c
        };
        match self.0.sender.send(subscription, &data, &vapid, &claims_for_vapid).await {
            Ok(()) => true,
            Err(error) => {
                if matches!(error.status, Some(404) | Some(410)) {
                    let this = self.clone();
                    let gone = endpoint.clone();
                    let _ = tokio::task::spawn_blocking(move || this.remove_if_present(&gone)).await;
                    tracing::info!("push: dropped expired subscription {endpoint} ({:?})", error.status);
                } else {
                    tracing::warn!("push: send to {endpoint} failed ({:?}): {error}", error.status);
                }
                false
            }
        }
    }
}
