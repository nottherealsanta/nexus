//! OAuth for remote MCP servers (authorization code with PKCE).
//!
//! - **Connecting** is never interactive. It sends the stored token, refreshes it when it has expired,
//!   and when the server still answers 401 the server shows `auth: "required"` and waits for the user to
//!   sign in. A turn never opens a browser.
//! - **Signing in** ([`login`]) is the only interactive path, started by the user (`POST …/login`, or
//!   `nexus mcp login`). The daemon never launches a browser: the sign-in URL goes to the client, which
//!   opens it. A loopback listener on `127.0.0.1` takes the redirect, the code is exchanged, and the
//!   tokens and the registered client are stored in `auth.json` (`oauth_store`), never in `config.toml`.
//!
//! A server that does not publish OAuth metadata, or does not register clients dynamically, is signed
//! in with a pre-registered client: `oauth = { client_id = "…", client_secret = "…",
//! redirect_port = 18791 }` (register `http://127.0.0.1:<redirect_port>/callback` with the provider).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use futures::future::BoxFuture;
use reqwest::Url;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::bridge::{clip, sanitize};
use crate::config::ServerConfig;
use crate::oauth_store;
use crate::transport::{Client, GET_REDIRECTS, MAX_AUTH_REDIRECTS, SEND_REDIRECTS, http_client};

pub const LOGIN_TIMEOUT: f64 = 300.0;
/// Only for a pre-registered client, whose redirect URI must be known in advance.
pub const DEFAULT_REDIRECT_PORT: u16 = 18791;
pub const CLIENT_NAME: &str = "Nexus";
const MAX_RESPONSE: usize = 256 * 1024;

/// A sign-in did not finish; the message is safe to show.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct LoginError(pub String);

fn fail(message: impl Into<String>) -> LoginError {
    LoginError(message.into())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T, LoginError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| fail("Sign-in failed; try again."))?
        .map_err(|e| fail(e.to_string()))
}

/// 0 (any free port) for a registered-on-the-fly client; the configured port for a pre-registered one.
pub fn redirect_port(config: &ServerConfig) -> u16 {
    let Some(table) = &config.oauth else { return 0 };
    if let Some(port) = table.get("redirect_port").and_then(Value::as_u64) {
        return u16::try_from(port).unwrap_or(0);
    }
    if table.contains_key("client_id") { DEFAULT_REDIRECT_PORT } else { 0 }
}

/// The origin of a URL with `path` in place of its own.
fn at(url: &Url, path: &str) -> String {
    let mut url = url.clone();
    url.set_path(path);
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

async fn body(response: reqwest::Response) -> Option<Value> {
    let mut response = response;
    let mut raw = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        raw.extend_from_slice(&chunk);
        if raw.len() > MAX_RESPONSE {
            return None;
        }
    }
    serde_json::from_slice(&raw).ok()
}

/// `Ok(None)`: not a JSON object with a success status; `Err`: any other failure status.
async fn document(http: &reqwest::Client, url: &str) -> Result<Option<Value>, u16> {
    let request = http.get(url).header("mcp-protocol-version", crate::transport::LATEST_HANDSHAKE_VERSION);
    let Ok(response) = request.send().await else { return Ok(None) };
    if !response.status().is_success() {
        return Err(response.status().as_u16());
    }
    Ok(body(response).await.filter(Value::is_object))
}

/// The two clients of the sign-in requests: redirects are followed within the origin as the SDK does.
fn auth_clients(connect_timeout: f64) -> Result<(reqwest::Client, reqwest::Client), LoginError> {
    let client = |statuses| http_client(connect_timeout, None, statuses, MAX_AUTH_REDIRECTS);
    Ok((client(GET_REDIRECTS)?, client(SEND_REDIRECTS)?))
}

/// A quoted or bare parameter of a `WWW-Authenticate` header.
fn challenge(header: &str, name: &str) -> Option<String> {
    let rest = header.split_once(&format!("{name}="))?.1;
    Some(match rest.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next()?.to_string(),
        None => rest.split([',', ' ']).next()?.to_string(),
    })
}

/// What discovery found about a server's authorization server.
#[derive(Debug, Default)]
struct Metadata {
    authorize: String,
    token: String,
    register: String,
    scopes: Option<String>,
    resource: String,
    /// The `issuer` of the published metadata (RFC 9207), when any was published.
    issuer: Option<String>,
    iss_required: bool,
    /// The issuer that stored credentials must belong to.
    expected: String,
    /// A client registered now is bound to `expected`.
    binds: bool,
}

/// `scheme://authority` and `scheme://authority/` name the same server.
fn issuers_match(a: &str, b: &str) -> bool {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let root = Url::parse(short).is_ok_and(|url| url.origin().ascii_serialization() == short);
    a == b || (long.strip_suffix('/') == Some(short) && root)
}

/// The server's address may be the protected resource itself or lie below it (RFC 8707).
fn resource_allowed(server: &Url, resource: &str) -> bool {
    let Ok(resource) = Url::parse(resource) else { return false };
    let slashed = |path: &str| format!("{}/", path.trim_end_matches('/'));
    server.origin() == resource.origin() && slashed(server.path()).starts_with(&slashed(resource.path()))
}

fn words(value: &Value) -> Option<String> {
    value.as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
}

async fn discover(http: &reqwest::Client, server: &str, www_authenticate: &str) -> Result<Metadata, LoginError> {
    let url = Url::parse(server).map_err(|_| fail("the server address is not a URL"))?;
    let path = url.path().trim_end_matches('/').to_string();
    let mut candidates: Vec<String> = challenge(www_authenticate, "resource_metadata").into_iter().collect();
    candidates.push(at(&url, &format!("/.well-known/oauth-protected-resource{path}")));
    candidates.push(at(&url, "/.well-known/oauth-protected-resource"));
    let mut protected = None;
    let mut broken = None;
    for candidate in &candidates {
        protected = match document(http, candidate).await {
            Ok(found) => found.filter(|p| p["resource"].is_string() && p["authorization_servers"][0].is_string()),
            Err(status) => {
                if status >= 500 || status == 429 {
                    broken = Some(status);
                }
                None
            }
        };
        if protected.is_some() {
            break;
        }
    }
    // A server error says nothing about what the resource publishes, so no default endpoints.
    if protected.is_none()
        && let Some(status) = broken
    {
        return Err(fail(format!("Protected resource metadata request failed: HTTP {status}")));
    }
    let mut canonical = url.clone();
    canonical.set_fragment(None);
    let mut out = Metadata { resource: canonical.to_string(), ..Metadata::default() };
    let mut advertised = None;
    if let Some(protected) = &protected {
        let resource = protected["resource"].as_str().unwrap_or("");
        if !resource_allowed(&url, resource) {
            return Err(fail("the server's sign-in metadata names another resource"));
        }
        out.resource = resource.to_string();
        advertised = protected["authorization_servers"][0].as_str().map(str::to_string);
        out.scopes = words(&protected["scopes_supported"]);
    }
    let expected = advertised.clone().unwrap_or_else(|| url.origin().ascii_serialization());
    let issuer = Url::parse(&expected).map_err(|_| fail("the authorization server address is not a URL"))?;
    let path = issuer.path().trim_end_matches('/').to_string();
    let mut candidates = vec![at(&issuer, &format!("/.well-known/oauth-authorization-server{path}"))];
    if advertised.is_some() {
        candidates.push(at(&issuer, &format!("/.well-known/openid-configuration{path}")));
        if !path.is_empty() {
            candidates.push(at(&issuer, &format!("{path}/.well-known/openid-configuration")));
        }
    }
    let mut found = None;
    for candidate in &candidates {
        found = match document(http, candidate).await {
            Ok(found) => found.filter(|m| {
                ["issuer", "authorization_endpoint", "token_endpoint"].iter().all(|key| m[*key].is_string())
            }),
            // As the SDK: only a 4xx is a reason to try the next address.
            Err(400..500) => None,
            Err(_) => break,
        };
        if found.is_some() {
            break;
        }
    }
    let found = found.unwrap_or_default();
    if let Some(published) = found["issuer"].as_str() {
        let matches = published == expected || (advertised.is_none() && issuers_match(published, &expected));
        if !matches {
            return Err(fail("the authorization server's metadata names another issuer"));
        }
        out.issuer = Some(published.to_string());
    }
    out.expected = out.issuer.clone().unwrap_or(expected);
    // Credentials are bound to this issuer only when the registration reached it.
    out.binds = out.issuer.is_some()
        && (found["registration_endpoint"].is_string()
            || Url::parse(&out.expected).is_ok_and(|issuer| issuer.origin() == url.origin()));
    out.iss_required = found["authorization_response_iss_parameter_supported"] == true;
    let endpoint = |key: &str, default: &str| found[key].as_str().map_or_else(|| at(&url, default), str::to_string);
    out.authorize = endpoint("authorization_endpoint", "/authorize");
    out.token = endpoint("token_endpoint", "/token");
    out.register = endpoint("registration_endpoint", "/register");
    let offered = words(&found["scopes_supported"]);
    out.scopes = challenge(www_authenticate, "scope").or(out.scopes).or_else(|| offered.clone());
    let offline = offered.is_some_and(|s| s.split(' ').any(|s| s == "offline_access"));
    if offline
        && let Some(scopes) = &mut out.scopes
        && !scopes.split(' ').any(|s| s == "offline_access")
    {
        scopes.push_str(" offline_access");
    }
    Ok(out)
}

fn preset(config: &ServerConfig) -> Option<Map<String, Value>> {
    let table = config.oauth.as_ref()?;
    let id = table.get("client_id")?;
    let mut client = Map::new();
    client.insert("client_id".into(), id.clone());
    let method = match table.get("client_secret") {
        Some(secret) => {
            client.insert("client_secret".into(), secret.clone());
            "client_secret_post"
        }
        None => "none",
    };
    client.insert("token_endpoint_auth_method".into(), method.into());
    Some(client)
}

/// A token request with the client's credentials; stores the tokens.
async fn token_request(
    http: &reqwest::Client,
    endpoint: &str,
    client: &Map<String, Value>,
    mut form: Vec<(&'static str, String)>,
    entry_key: &str,
) -> Result<(), LoginError> {
    let text = |key: &str| client.get(key).and_then(Value::as_str).map(str::to_string);
    let id = text("client_id").ok_or_else(|| fail("the registered client has no id"))?;
    form.push(("client_id", id.clone()));
    let secret = text("client_secret");
    let basic = client.get("token_endpoint_auth_method").and_then(Value::as_str) == Some("client_secret_basic");
    let mut request = http.post(endpoint).header("accept", "application/json");
    if let Some(secret) = secret {
        if basic {
            request = request.basic_auth(id, Some(secret));
        } else {
            form.push(("client_secret", secret));
        }
    }
    let encoded = Url::parse_with_params("http://form/", &form)
        .map_err(|_| fail("could not encode the token request"))?
        .query()
        .unwrap_or("")
        .to_string();
    let response = request
        .header("content-type", "application/x-www-form-urlencoded")
        .body(encoded)
        .send()
        .await
        .map_err(|_| fail("the token endpoint could not be reached"))?;
    if !response.status().is_success() {
        return Err(fail(format!("the server refused the token request ({})", response.status().as_u16())));
    }
    let data = body(response).await.unwrap_or_default();
    if !data["access_token"].is_string() {
        return Err(fail("the server did not return a token"));
    }
    let mut tokens = Map::new();
    for key in ["access_token", "token_type", "expires_in", "scope", "refresh_token"] {
        if let Some(value) = data.get(key).filter(|v| !v.is_null()) {
            tokens.insert(key.into(), value.clone());
        }
    }
    tokens.entry("token_type").or_insert_with(|| "Bearer".into());
    // A refresh response may leave the refresh token out: the old one stays valid.
    if !tokens.contains_key("refresh_token")
        && let Some((_, old)) = form.iter().find(|(k, _)| *k == "refresh_token")
    {
        tokens.insert("refresh_token".into(), old.clone().into());
    }
    let expires = data["expires_in"].as_f64().map(|s| nx_base::time::now() + s);
    let key = entry_key.to_string();
    let fields = Map::from_iter([("tokens".to_string(), tokens.into()), ("expires_at".to_string(), json!(expires))]);
    blocking(move || oauth_store::update(&key, fields)).await
}

/// The stored sign-in of one connection.
#[derive(Debug)]
pub(crate) struct Auth {
    entry_key: String,
    config: ServerConfig,
    refreshing: tokio::sync::Mutex<()>,
}

impl Auth {
    pub(crate) fn new(scope: &str, config: &ServerConfig) -> Self {
        Self { entry_key: oauth_store::key(scope, config), config: config.clone(), refreshing: Default::default() }
    }

    async fn entry(&self) -> Map<String, Value> {
        let key = self.entry_key.clone();
        blocking(move || oauth_store::read(&key)).await.unwrap_or_default()
    }

    /// The access token to send, refreshed first when it has expired. A failed refresh leaves the old
    /// one, so the server answers 401 and the user is asked to sign in.
    pub(crate) async fn token(&self) -> Option<String> {
        let _guard = self.refreshing.lock().await;
        let mut entry = self.entry().await;
        let expired = entry.get("expires_at").and_then(Value::as_f64).is_some_and(|at| at <= nx_base::time::now());
        if expired && self.refresh(&entry).await.is_ok() {
            entry = self.entry().await;
        }
        entry.get("tokens")?["access_token"].as_str().map(str::to_string)
    }

    async fn refresh(&self, entry: &Map<String, Value>) -> Result<(), LoginError> {
        let refresh = entry
            .get("tokens")
            .and_then(|t| t["refresh_token"].as_str())
            .ok_or_else(|| fail("no refresh token"))?
            .to_string();
        let client = preset(&self.config)
            .or_else(|| entry.get("client").and_then(Value::as_object).cloned())
            .ok_or_else(|| fail("no registered client"))?;
        let (http, post) = auth_clients(self.config.connect_timeout)?;
        let metadata = discover(&http, &self.config.url, "").await?;
        // SEP-2352: neither the client secret nor the refresh token goes to another authorization
        // server. An entry that records no issuer (pre-registered, or an older one) carries no binding.
        let bound = [client.get("issuer"), entry.get("issuer")];
        if bound.iter().flatten().filter_map(|v| v.as_str()).any(|b| !issuers_match(b, &metadata.expected)) {
            return Err(fail("the authorization server changed; sign in again"));
        }
        let form = vec![
            ("grant_type", "refresh_token".to_string()),
            ("refresh_token", refresh),
            ("resource", metadata.resource),
        ];
        token_request(&post, &metadata.token, &client, form, &self.entry_key).await
    }
}

/// `%XX` and `+` decoding of one query value.
fn query_values(target: &str) -> (String, HashMap<String, String>) {
    match Url::parse("http://127.0.0.1").and_then(|base| base.join(target)) {
        Ok(url) => (url.path().to_string(), url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect()),
        Err(_) => (String::new(), HashMap::new()),
    }
}

/// The provider's redirect.
struct Answer {
    code: String,
    state: Option<String>,
    iss: Option<String>,
}

/// Answer requests on the loopback listener until the provider's redirect arrives.
async fn callback(listener: &TcpListener) -> Result<Answer, LoginError> {
    loop {
        let (stream, _) = listener.accept().await.map_err(|_| fail("could not listen for the sign-in redirect"))?;
        let (read, mut write) = stream.into_split();
        let mut line = String::new();
        let mut reader = BufReader::new(read.take(16 * 1024));
        let read = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line)).await;
        if !matches!(read, Ok(Ok(_))) {
            continue;
        }
        let mut words = line.split_whitespace();
        let target = if words.next() == Some("GET") { words.next().unwrap_or("") } else { "" };
        let (path, query) = query_values(target);
        let mut result = None;
        if path == "/callback" {
            let error = query.get("error").cloned().unwrap_or_default();
            let code = query.get("code").cloned().unwrap_or_default();
            result = Some(if !error.is_empty() || code.is_empty() {
                let reason = if error.is_empty() { "no code".into() } else { clip(&sanitize(&error, false), 100) };
                Err(fail(format!("the server refused the sign-in ({reason})")))
            } else {
                Ok(Answer { code, state: query.get("state").cloned(), iss: query.get("iss").cloned() })
            });
        }
        let message = if matches!(result, Some(Ok(_))) { "Signed in." } else { "Sign-in failed." };
        let page = format!("<html><body><p>{message} Return to Nexus.</p></body></html>");
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{page}",
            page.len()
        );
        let _ = write.write_all(response.as_bytes()).await;
        let _ = write.shutdown().await;
        if let Some(result) = result {
            return result;
        }
    }
}

fn random_url_safe(bytes: usize) -> String {
    nx_base::ids::token_hex(bytes)
}

async fn sign_in(scope: &str, config: &ServerConfig, notify: &(dyn Fn(&str) + Send + Sync)) -> Result<(), LoginError> {
    let entry_key = oauth_store::key(scope, config);
    let key = entry_key.clone();
    blocking(move || oauth_store::clear(&key)).await?;
    let port = redirect_port(config);
    let listener = TcpListener::bind(("127.0.0.1", port)).await.map_err(|_| {
        fail(if port != 0 {
            format!("port {port} is in use; set oauth.redirect_port to a free port")
        } else {
            "could not listen for the sign-in redirect".into()
        })
    })?;
    let port = listener.local_addr().map_err(|e| fail(e.to_string()))?.port();
    let redirect = format!("http://127.0.0.1:{port}/callback");
    // The server says where to sign in when it refuses an anonymous request.
    let probe = Client::connect(config, None, None).await;
    let challenge_header = match probe {
        Ok(client) => {
            let initialized = client.initialize(config.connect_timeout).await;
            let header = client.challenge();
            client.close().await;
            match (initialized, header) {
                (Err(_), Some(header)) => header,
                (Ok(_), _) => return Err(fail("the server did not return a token")),
                (Err(error), None) => return Err(fail(clip(&sanitize(&error, false), 200))),
            }
        }
        Err(error) => return Err(fail(clip(&sanitize(&error, false), 200))),
    };
    let (http, post) = auth_clients(config.connect_timeout)?;
    let metadata = discover(&http, &config.url, &challenge_header).await?;
    let scope_name = config.oauth.as_ref().and_then(|t| t.get("scope")).and_then(Value::as_str).map(str::to_string);
    let scope_name = scope_name.or(metadata.scopes).filter(|s| !s.is_empty());
    let client = match preset(config) {
        Some(client) => client,
        None => {
            let mut request = json!({
                "redirect_uris": [redirect], "token_endpoint_auth_method": "none",
                "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"],
                "client_name": CLIENT_NAME,
            });
            if let Some(scope) = &scope_name {
                request["scope"] = scope.as_str().into();
            }
            let response = post
                .post(&metadata.register)
                .header("content-type", "application/json")
                .body(nx_base::json::dumps(&request))
                .send()
                .await
                .map_err(|_| fail("the registration endpoint could not be reached"))?;
            if !response.status().is_success() {
                return Err(fail(format!(
                    "the server did not register a client ({}); set oauth.client_id",
                    response.status().as_u16()
                )));
            }
            let mut client = body(response)
                .await
                .and_then(|v| v.as_object().cloned())
                .filter(|c| c.get("client_id").is_some_and(Value::is_string))
                .ok_or_else(|| fail("the server's client registration was not understood"))?;
            client.entry("redirect_uris").or_insert_with(|| json!([redirect]));
            client.remove("issuer");
            if metadata.binds {
                client.insert("issuer".into(), metadata.expected.clone().into());
            }
            let (key, stored) = (entry_key.clone(), client.clone());
            blocking(move || oauth_store::update(&key, Map::from_iter([("client".to_string(), stored.into())])))
                .await?;
            client
        }
    };
    let verifier = random_url_safe(48);
    let digest = Sha256::digest(verifier.as_bytes());
    let code_challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    let state = random_url_safe(24);
    let mut url = Url::parse(&metadata.authorize).map_err(|_| fail("the authorization endpoint is not a URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(fail("the authorization endpoint is not a web address"));
    }
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", client.get("client_id").and_then(Value::as_str).unwrap_or(""))
            .append_pair("redirect_uri", &redirect)
            .append_pair("state", &state)
            .append_pair("code_challenge", &code_challenge)
            .append_pair("code_challenge_method", "S256");
        query.append_pair("resource", &metadata.resource);
        if let Some(scope) = &scope_name {
            query.append_pair("scope", scope);
            if scope.split(' ').any(|s| s == "offline_access") {
                query.append_pair("prompt", "consent");
            }
        }
    }
    notify(url.as_str());
    let answer = callback(&listener).await?;
    if answer.state.as_deref() != Some(state.as_str()) {
        return Err(fail("the sign-in answer did not match the request"));
    }
    // RFC 9207: the answer must come from the authorization server the request went to.
    match &answer.iss {
        Some(iss) if metadata.issuer.as_ref() != Some(iss) => {
            return Err(fail("the sign-in answer came from another authorization server"));
        }
        None if metadata.iss_required => {
            return Err(fail("the sign-in answer did not name its authorization server"));
        }
        _ => {}
    }
    let form = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", answer.code),
        ("redirect_uri", redirect),
        ("code_verifier", verifier),
        ("resource", metadata.resource),
    ];
    token_request(&post, &metadata.token, &client, form, &entry_key).await?;
    // Also binds a pre-registered client's tokens; Python ignores the extra field.
    let (key, issuer) = (entry_key.clone(), Value::from(metadata.expected));
    blocking(move || oauth_store::update(&key, Map::from_iter([("issuer".to_string(), issuer)]))).await?;
    // The server may still refuse the token it issued: signing in again cannot fix that.
    let auth = Arc::new(Auth::new(scope, config));
    let check = Client::connect(config, None, Some(auth)).await.map_err(fail)?;
    let initialized = check.initialize(config.connect_timeout).await;
    let refused = check.challenge().is_some();
    check.close().await;
    if refused {
        return Err(fail("the server did not accept the token it issued; check the address and the scopes"));
    }
    initialized.map_err(|e| fail(clip(&sanitize(&e, false), 200)))?;
    Ok(())
}

/// Sign in to one server: hand the sign-in URL to `notify`, wait for the redirect, store the tokens.
///
/// Earlier tokens are dropped first, and a dynamically registered client is registered again, because
/// its redirect URI carries this run's port. The error names no secret.
pub async fn login(
    scope: &str,
    config: &ServerConfig,
    notify: &(dyn Fn(&str) + Send + Sync),
) -> Result<(), LoginError> {
    tokio::time::timeout(Duration::from_secs_f64(LOGIN_TIMEOUT), sign_in(scope, config, notify))
        .await
        .unwrap_or_else(|_| Err(fail("sign-in timed out")))
}

type Publish = Arc<dyn Fn(&str, Value) + Send + Sync>;
type Done = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

#[derive(Default)]
struct LoginState {
    tasks: HashMap<String, JoinHandle<()>>,
    states: HashMap<String, Value>,
}

/// The daemon's running and finished sign-ins, one per (scope, server).
pub struct Logins {
    publish: Publish,
    inner: Arc<Mutex<LoginState>>,
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Logins {
    pub fn new(publish: impl Fn(&str, Value) + Send + Sync + 'static) -> Self {
        Self { publish: Arc::new(publish), inner: Default::default() }
    }

    pub fn state(&self, scope: &str, name: &str) -> Value {
        locked(&self.inner).states.get(&format!("{scope}:{name}")).cloned().unwrap_or_else(|| json!({"status": "idle"}))
    }

    pub fn running(&self, scope: &str, name: &str) -> bool {
        locked(&self.inner).tasks.get(&format!("{scope}:{name}")).is_some_and(|t| !t.is_finished())
    }

    /// `extra` keys are added to the state; `done` reconnects before success is reported.
    pub fn start(&self, scope: &str, config: ServerConfig, extra: Map<String, Value>, done: Done) -> Value {
        let ident = format!("{scope}:{}", config.name);
        let mut state = json!({"server": config.name, "status": "pending", "message": null});
        for (key, value) in extra {
            state[key] = value;
        }
        let publish = self.publish.clone();
        let inner = self.inner.clone();
        let scope = scope.to_string();
        let initial = state.clone();
        let id = ident.clone();
        let mut guard = locked(&self.inner);
        guard.states.insert(ident.clone(), state);
        let task = tokio::spawn(async move {
            let set = |fields: Value| -> Value {
                let mut guard = locked(&inner);
                let Some(state) = guard.states.get_mut(&id) else { return Value::Null };
                for (key, value) in fields.as_object().into_iter().flatten() {
                    state[key.as_str()] = value.clone();
                }
                state.clone()
            };
            let notify = |url: &str| {
                let state = set(json!({"verification_uri": url, "message": "Open the link to sign in."}));
                publish("mcp.login", state);
            };
            let state = match login(&scope, &config, &notify).await {
                Err(error) => set(json!({"status": "failed", "message": error.0, "verification_uri": null})),
                Ok(()) => {
                    // Reconnect before reporting success, so a client that sees `signed_in` also sees the
                    // server's state after the sign-in, never the `connecting` in between.
                    done().await;
                    set(json!({"status": "signed_in", "message": null, "verification_uri": null}))
                }
            };
            publish("mcp.login", state);
        });
        guard.tasks.insert(ident, task);
        initial
    }

    pub async fn cancel(&self, scope: &str, name: &str) {
        let ident = format!("{scope}:{name}");
        let task = locked(&self.inner).tasks.remove(&ident);
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        locked(&self.inner).states.remove(&ident);
    }
}
