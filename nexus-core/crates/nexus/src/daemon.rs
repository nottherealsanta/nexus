//! Running Nexus Core as a daemon, and finding it (`daemon.py`).
//!
//! One daemon per Nexus home. `serve()` runs it in the foreground on 0.0.0.0 (or the address `$NEXUS_HOST`
//! names) and writes `<home>/daemon.json` (`url`, `pid`, `token`; mode 0600) while it runs. Clients read that
//! file (`discover()`), and `ensure()` starts the daemon in the background when none answers. The port is
//! `$NEXUS_PORT`, default 4747. Logs go to `<home>/logs/daemon.log`.
//!
//! A non-loopback bind serves the API to the network without a token, so a client such as the iOS app can
//! connect by address alone; only bind on a trusted network (a LAN or a Tailscale/private network).
//!
//! `serve()` binds the port before it writes `daemon.json`, so a second daemon that cannot get the port fails
//! without touching the running daemon's file. `stop()` kills the pid in that file even when the daemon no
//! longer answers, and escalates to SIGKILL when a live event stream holds shutdown past the grace period.
//! `start()` never spawns a daemon while one is registered and starting, and says so plainly when an
//! unregistered process already holds the port.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::error::{Error, Result};

pub const DEFAULT_PORT: u16 = 4747;
pub const DEFAULT_HOST: &str = "0.0.0.0";
pub const START_TIMEOUT_S: f64 = 15.0;
pub const STOP_TIMEOUT_S: f64 = 10.0;
pub const KILL_TIMEOUT_S: f64 = 2.0;
pub fn info_path() -> Result<PathBuf> {
    Ok(nx_base::paths::home()?.join("daemon.json"))
}

pub fn log_path() -> Result<PathBuf> {
    Ok(nx_base::paths::home()?.join("logs").join("daemon.log"))
}

pub fn write_info(data: &Value) -> Result<()> {
    let path = info_path()?;
    if let Some(parent) = path.parent() {
        std::fs::DirBuilder::new().mode(0o700).recursive(true).create(parent)?;
    }
    let temp = path.with_extension("tmp");
    let bytes = nx_base::json::dumps(data);
    let mut file = std::fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&temp)?;
    file.write_all(&bytes)?;
    drop(file);
    std::fs::rename(&temp, &path)?;
    Ok(())
}

/// `daemon.json` as written, whether or not its daemon still answers.
pub fn read_info() -> Option<Value> {
    let path = info_path().ok()?;
    let text = std::fs::read_to_string(path).ok()?;
    match nx_base::json::loads(&text) {
        Ok(value) if value.is_object() => Some(value),
        _ => None,
    }
}

pub fn port_value() -> Result<u16> {
    match std::env::var("NEXUS_PORT") {
        Ok(v) if !v.is_empty() => v.trim().parse::<i64>().ok().and_then(|n| u16::try_from(n).ok()).ok_or_else(|| {
            Error::expected(format!("invalid literal for int() with base 10: {}", crate::argparse::py_repr(&v)))
        }),
        _ => Ok(DEFAULT_PORT),
    }
}

/// The interface to bind: `--host`, then `$NEXUS_HOST`, then all IPv4 interfaces.
pub fn host(explicit: Option<&str>) -> String {
    let chosen = explicit
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| std::env::var("NEXUS_HOST").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| DEFAULT_HOST.to_string());
    let trimmed = chosen.trim();
    if trimmed.is_empty() { DEFAULT_HOST.to_string() } else { trimmed.to_string() }
}

/// Whether `host` is the loopback interface (the token stays required there).
pub fn is_loopback(host: &str) -> bool {
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => host.to_lowercase() == "localhost",
    }
}

fn alive(pid: i64) -> bool {
    // pid 0 or negative would address a process group in kill(2); never treat that as a daemon.
    if pid <= 0 {
        return false;
    }
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if result == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Whether `pid` still looks like a `nexus serve`, so a reused pid is never killed.
pub fn is_daemon(pid: i64) -> bool {
    let output = Command::new("ps").args(["-ww", "-p", &pid.to_string(), "-o", "command="]).output();
    match output {
        Ok(done) => {
            let text = String::from_utf8_lossy(&done.stdout);
            text.contains("nexus") && text.contains("serve")
        }
        Err(_) => true,
    }
}

fn info_pid(data: &Value) -> Option<i64> {
    let pid = data.get("pid")?;
    pid.as_i64().or_else(|| pid.as_f64().map(|f| f as i64)).or_else(|| pid.as_str().and_then(|s| s.trim().parse().ok()))
}

/// The pid `daemon.json` names, if that process is still a live `nexus serve`.
pub fn registered_pid() -> Option<i64> {
    let data = read_info()?;
    let pid = info_pid(&data)?;
    running(pid).then_some(pid)
}

/// A live `nexus serve`: a zombie still answers `kill(pid, 0)`, so look at the command too.
pub fn running(pid: i64) -> bool {
    alive(pid) && is_daemon(pid)
}

pub fn listening(port: u16, host: &str) -> bool {
    let probe = if host == "0.0.0.0" || host == "::" { "127.0.0.1" } else { host };
    let Ok(mut addrs) = (probe, port).to_socket_addrs() else { return false };
    let Some(addr) = addrs.next() else { return false };
    TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok()
}

fn strerror(errno: i32) -> String {
    unsafe {
        let ptr = libc::strerror(errno);
        if ptr.is_null() {
            return format!("errno {errno}");
        }
        std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

/// `_bind(host, port)`: take the port before anything else runs, so a failed bind writes no state.
pub fn bind(host: &str, port: u16) -> Result<TcpListener> {
    let family = if host.contains(':') { libc::AF_INET6 } else { libc::AF_INET };
    let addrs: Vec<SocketAddr> = (host, port).to_socket_addrs().map(|it| it.collect()).unwrap_or_default();
    let addr = addrs
        .iter()
        .find(|a| (a.is_ipv6() && family == libc::AF_INET6) || (a.is_ipv4() && family == libc::AF_INET))
        .copied();
    let Some(addr) = addr else {
        return Err(Error::Plain(format!(
            "nexus: cannot listen on {host}:{port} (Name or service not known); another daemon or program holds it \
             (see `nexus ps` and {}), or set $NEXUS_PORT",
            log_path().map(|p| p.display().to_string()).unwrap_or_default()
        )));
    };
    let fd: RawFd = unsafe { libc::socket(family, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        let reason = strerror(std::io::Error::last_os_error().raw_os_error().unwrap_or(0));
        return Err(bind_error(host, port, &reason));
    }
    // A child must never inherit the listening socket: a bash job keeps it open across a Core crash.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        unsafe { libc::close(fd) };
        return Err(bind_error(host, port, &strerror(errno)));
    }
    let one: libc::c_int = 1;
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&one as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
    let bound = match addr {
        SocketAddr::V4(v4) => {
            let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            sa.sin_family = libc::AF_INET as libc::sa_family_t;
            sa.sin_port = v4.port().to_be();
            sa.sin_addr = libc::in_addr { s_addr: u32::from_ne_bytes(v4.ip().octets()) };
            unsafe {
                libc::bind(
                    fd,
                    (&sa as *const libc::sockaddr_in).cast(),
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                )
            }
        }
        SocketAddr::V6(v6) => {
            let mut sa: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            sa.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sa.sin6_port = v6.port().to_be();
            sa.sin6_addr = libc::in6_addr { s6_addr: v6.ip().octets() };
            sa.sin6_flowinfo = v6.flowinfo();
            sa.sin6_scope_id = v6.scope_id();
            unsafe {
                libc::bind(
                    fd,
                    (&sa as *const libc::sockaddr_in6).cast(),
                    std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                )
            }
        }
    };
    if bound != 0 {
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        unsafe { libc::close(fd) };
        return Err(bind_error(host, port, &strerror(errno)));
    }
    if unsafe { libc::listen(fd, 128) } != 0 {
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        unsafe { libc::close(fd) };
        return Err(bind_error(host, port, &strerror(errno)));
    }
    Ok(unsafe { TcpListener::from_raw_fd(fd) })
}

fn bind_error(host: &str, port: u16, reason: &str) -> Error {
    let log = log_path().map(|p| p.display().to_string()).unwrap_or_default();
    Error::Plain(format!(
        "nexus: cannot listen on {host}:{port} ({reason}); another daemon or program holds it (see `nexus ps` and \
         {log}), or set $NEXUS_PORT"
    ))
}

/// A sentence for a listener on the daemon port that this home's `daemon.json` does not name.
pub fn port_conflict() -> Result<Option<String>> {
    let port = port_value()?;
    let host = host(None);
    if registered_pid().is_some() || !listening(port, &host) {
        return Ok(None);
    }
    Ok(Some(format!(
        "{host}:{port} is already in use by a process that is not this home's daemon: no daemon.json points at it. \
         Stop that process, or set $NEXUS_PORT to another port."
    )))
}

/// A `GET` over plain HTTP to a local daemon URL: status and decoded JSON body. 2-second timeout.
pub fn http_get(
    url: &str,
    headers: &[(String, String)],
    timeout: Duration,
) -> std::result::Result<(u16, String), String> {
    let rest = url.strip_prefix("http://").ok_or_else(|| "unsupported URL".to_string())?;
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let addr = authority.parse::<SocketAddr>().ok().or_else(|| authority.to_socket_addrs().ok()?.next());
    let Some(addr) = addr else { return Err("cannot resolve daemon address".into()) };
    let mut stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    stream.set_write_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    let mut request = format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| "bad HTTP response".to_string())?;
    let chunked = head.to_lowercase().contains("transfer-encoding: chunked");
    let body = if chunked { decode_chunked(body) } else { body.to_string() };
    Ok((status, body))
}

fn decode_chunked(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size_line, after)) = rest.split_once("\r\n") {
        let size = usize::from_str_radix(size_line.trim().split(';').next().unwrap_or("").trim(), 16).unwrap_or(0);
        if size == 0 {
            break;
        }
        let take = size.min(after.len());
        out.push_str(&after[..take]);
        rest = after.get(take + 2..).unwrap_or("");
    }
    out
}

/// `daemon.json` if its daemon answers, else None.
pub fn discover() -> Option<Value> {
    let data = read_info()?;
    let url = data.get("url")?.as_str()?;
    let token = data.get("token").and_then(Value::as_str).unwrap_or("");
    let mut headers: Vec<(String, String)> = Vec::new();
    if !token.is_empty() {
        headers.push(("authorization".into(), format!("Bearer {token}")));
    }
    let (status, _) = http_get(&format!("{url}/api/info"), &headers, Duration::from_secs(2)).ok()?;
    (status == 200).then_some(data)
}

/// Start the daemon in the background and wait until it answers.
pub fn start() -> Result<Value> {
    start_with(START_TIMEOUT_S)
}

pub fn start_with(timeout_s: f64) -> Result<Value> {
    if let Some(found) = discover() {
        return Ok(found);
    }
    if let Some(conflict) = port_conflict()? {
        return Err(Error::expected(conflict));
    }
    let registered = registered_pid();
    let mut child = None;
    if registered.is_none() {
        let log = log_path()?;
        if let Some(parent) = log.parent() {
            std::fs::DirBuilder::new().mode(0o700).recursive(true).create(parent)?;
        }
        let out = std::fs::OpenOptions::new().create(true).append(true).open(&log)?;
        let err = out.try_clone()?;
        let exe = std::env::current_exe().map_err(|e| Error::expected(e.to_string()))?;
        let home = nx_base::paths::home()?;
        let mut child_process = Command::new(exe);
        child_process.arg("serve").stdin(Stdio::null()).stdout(out).stderr(err).current_dir(&home);
        unsafe {
            child_process.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        child = Some(child_process.spawn().map_err(|e| Error::expected(e.to_string()))?);
    }
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_s);
    let mut delay = 0.02_f64;
    while Instant::now() < deadline {
        if let Some(found) = discover() {
            return Ok(found);
        }
        if let Some(process) = child.as_mut()
            && let Ok(Some(status)) = process.try_wait()
        {
            if let Some(found) = discover() {
                return Ok(found);
            }
            let code = status.code().map(|c| c.to_string()).unwrap_or_else(|| "None".into());
            return Err(Error::expected(format!(
                "the daemon exited while starting (status {code}); see {}",
                log_path()?.display()
            )));
        }
        std::thread::sleep(Duration::from_secs_f64(delay));
        delay = (delay * 1.5).min(0.1);
    }
    Err(Error::expected(format!("the daemon did not start within {timeout_s:.0}s; see {}", log_path()?.display())))
}

pub fn ensure() -> Result<Value> {
    match discover() {
        Some(found) => Ok(found),
        None => start(),
    }
}

fn wait_gone(pid: i64, timeout: f64) -> bool {
    let deadline = Instant::now() + Duration::from_secs_f64(timeout);
    while Instant::now() < deadline {
        if !running(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    !running(pid)
}

/// Stop the daemon `daemon.json` names, even when it no longer answers.
pub fn stop() -> bool {
    let Some(pid) = registered_pid() else {
        // A file that names no live daemon is litter; never let it block the next start.
        if info_path().is_ok_and(|p| p.exists())
            && let Ok(path) = info_path()
        {
            let _ = std::fs::remove_file(path);
        }
        return false;
    };
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    if !wait_gone(pid, STOP_TIMEOUT_S) {
        // An open event stream can outlive the graceful window and keep the port.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        wait_gone(pid, KILL_TIMEOUT_S);
    }
    if read_info().as_ref().and_then(info_pid) == Some(pid)
        && let Ok(path) = info_path()
    {
        let _ = std::fs::remove_file(path);
    }
    true
}

/// Stop the registered daemon (if any) and start the code on disk.
#[allow(dead_code)]
pub fn restart() -> Result<Value> {
    stop();
    // The old process may have unlinked `daemon.json` just before closing its
    // listener, so wait for the port rather than mistaking it for a stranger.
    let deadline = Instant::now() + Duration::from_secs_f64(STOP_TIMEOUT_S);
    let port = port_value()?;
    let host = host(None);
    while listening(port, &host) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    start()
}

#[allow(dead_code)]
static RESTART_SPAWNED: AtomicBool = AtomicBool::new(false);

/// Start a detached `nexus daemon restart` for this home, from the running binary.
#[allow(dead_code)]
pub fn spawn_restart() {
    if RESTART_SPAWNED.swap(true, Ordering::SeqCst) {
        return;
    }
    let Ok(log) = log_path() else { return };
    if let Some(parent) = log.parent() {
        let _ = std::fs::DirBuilder::new().mode(0o700).recursive(true).create(parent);
    }
    let Ok(out) = std::fs::OpenOptions::new().create(true).append(true).open(&log) else { return };
    let Ok(err) = out.try_clone() else { return };
    let Ok(exe) = std::env::current_exe() else { return };
    let Ok(home) = nx_base::paths::home() else { return };
    let mut child = Command::new(exe);
    child.args(["daemon", "restart"]).stdin(Stdio::null()).stdout(out).stderr(err).current_dir(home);
    unsafe {
        child.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let _ = child.spawn();
}

/// `secrets.token_urlsafe(32)`: 32 random bytes, base64 URL-safe without padding.
fn token_urlsafe(bytes: usize) -> String {
    use base64::Engine;
    let mut raw = vec![0u8; bytes];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom")
        && file.read_exact(&mut raw).is_ok()
    {
        return base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
    }
    nx_base::ids::token_hex(bytes)
}

/// Run the daemon in the foreground (`serve`).
pub fn serve(port: Option<u16>, host_arg: Option<&str>) -> Result<()> {
    crate::logging::configure_logging();
    if nx_base::executables::find("rg").is_none() {
        eprintln!("ripgrep (rg) missing; grep will use the slower built-in search");
    }
    let host = host(host_arg);
    let port = match port {
        Some(p) if p != 0 => p,
        _ => port_value()?,
    };
    // A local client reaches a wildcard bind over loopback; a specific address binds
    // only itself, so its own address is what `daemon.json` must name.
    let url_host = if host == "0.0.0.0" || host == "::" { "127.0.0.1" } else { &host };
    let url = format!("http://{url_host}:{port}");
    let anonymous = !is_loopback(&host);
    let token = if anonymous { String::new() } else { token_urlsafe(32) };
    let listener = bind(&host, port)?;
    let mut info = Map::new();
    info.insert("url".into(), Value::String(url.clone()));
    info.insert("pid".into(), Value::from(std::process::id() as i64));
    info.insert("token".into(), Value::String(token.clone()));
    info.insert("started".into(), Value::from(nx_base::time::now()));
    write_info(&Value::Object(info))?;
    if anonymous {
        println!(
            "nexus: serving on http://{host}:{port} without a token (NEXUS_HOST); use this only on a trusted network"
        );
        let _ = std::io::stdout().flush();
    }
    let result = run_server(listener, token, url);
    if read_info().as_ref().and_then(info_pid) == Some(std::process::id() as i64)
        && let Ok(path) = info_path()
    {
        let _ = std::fs::remove_file(path);
    }
    result
}

/// The HTTP server on the already-bound listener: `nx-server` owns the router and graceful shutdown.
fn run_server(listener: TcpListener, token: String, url: String) -> Result<()> {
    use nx_store::bus::Bus;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::Expected(error.to_string()))?;
    runtime.block_on(async move {
        listener.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let store = tokio::task::spawn_blocking(nx_store::Store::open_home)
            .await
            .map_err(|error| Error::Expected(error.to_string()))?
            .map_err(|error| Error::Expected(error.to_string()))?;
        let bus = Bus::new(Some(store.clone()), nx_store::bus::QUEUE_MAX);
        let runtime = nx_runtime::Runtime::new(store, bus).map_err(|error| Error::Expected(error.to_string()))?;
        {
            let runtime = runtime.clone();
            tokio::task::spawn_blocking(move || runtime.recover())
                .await
                .map_err(|error| Error::Expected(error.to_string()))?
                .map_err(|error| Error::Expected(error.to_string()))?;
        }
        let app = nx_server::build_app(runtime, &token, &url);
        let mut server = Box::pin(nx_server::serve(app.clone(), listener));
        let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map_err(|error| Error::Expected(error.to_string()))?;
        let result = tokio::select! {
            result = &mut server => result.map_err(Error::from),
            _ = async {
                tokio::select! {
                    _ = terminate.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
            } => {
                let mut shutdown = Box::pin(app.shutdown());
                tokio::select! {
                    () = &mut shutdown => {
                        tokio::time::timeout(Duration::from_secs(5), &mut server)
                            .await
                            .map_or(Ok(()), |result| result.map_err(Error::from))
                    }
                    result = &mut server => {
                        shutdown.await;
                        result.map_err(Error::from)
                    }
                }
            }
        };
        if result.is_err() {
            app.shutdown().await;
        }
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{Scratch, lock};
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    fn listener(port: u16) -> TcpListener {
        TcpListener::bind(("0.0.0.0", port)).unwrap()
    }

    fn free_port() -> u16 {
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        probe.local_addr().unwrap().port()
    }

    #[test]
    fn the_bind_address_comes_from_the_flag_then_the_environment() {
        let _guard = lock();
        let mut scratch = Scratch::new(&[]);
        assert_eq!(host(None), "0.0.0.0");
        assert_eq!(host(Some("127.0.0.1")), "127.0.0.1");
        assert_eq!(host(Some("0.0.0.0")), "0.0.0.0");
        scratch.set_str("NEXUS_HOST", "100.64.0.5");
        assert_eq!(host(None), "100.64.0.5");
        assert_eq!(host(Some("192.168.1.20")), "192.168.1.20");
        scratch.set_str("NEXUS_HOST", "127.0.0.1");
        assert_eq!(host(None), "127.0.0.1");
        assert_eq!(host(Some("0.0.0.0")), "0.0.0.0");
        assert!(is_loopback("127.0.0.1") && is_loopback("::1") && is_loopback("localhost"));
        assert!(!is_loopback("0.0.0.0") && !is_loopback("100.64.0.5"));
    }

    #[test]
    fn an_unreadable_file_is_not_a_daemon() {
        let _guard = lock();
        let mut scratch = Scratch::new(&[]);
        std::fs::create_dir_all(scratch.home()).unwrap();
        std::fs::set_permissions(scratch.home(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(info_path().unwrap(), "{not json").unwrap();
        assert!(discover().is_none());
        assert!(registered_pid().is_none());
        let _ = &mut scratch;
    }

    #[test]
    fn stop_does_not_block_the_next_start_on_a_stale_file() {
        let _guard = lock();
        let scratch = Scratch::new(&[]);
        std::fs::create_dir_all(scratch.home()).unwrap();
        std::fs::set_permissions(scratch.home(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let info = json!({"url": "http://127.0.0.1:1", "pid": 999_999_999_i64, "token": "t"});
        write_info(&info).unwrap();
        assert!(!stop());
        assert!(!info_path().unwrap().exists());
    }

    #[test]
    fn stop_kills_the_registered_pid_even_when_it_does_not_answer() {
        let _guard = lock();
        let scratch = Scratch::new(&[]);
        std::fs::create_dir_all(scratch.home()).unwrap();
        std::fs::set_permissions(scratch.home(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let child = Command::new("python3")
            .args(["-c", "import time; time.sleep(60)", "nexus", "serve"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id() as i64;
        let info = json!({"url": "http://127.0.0.1:1", "pid": pid, "token": "t"});
        write_info(&info).unwrap();
        assert!(registered_pid().is_some());
        assert!(stop());
        // The child must be gone within the grace window.
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut exited = false;
        let mut child = child;
        while Instant::now() < deadline {
            if child.try_wait().unwrap().is_some() {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if !exited {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(exited, "the registered daemon was not stopped");
        assert!(!info_path().unwrap().exists());
    }

    #[test]
    fn a_daemon_that_cannot_bind_leaves_the_running_daemons_file_alone() {
        let _guard = lock();
        let mut scratch = Scratch::new(&["NEXUS_PORT"]);
        std::fs::create_dir_all(scratch.home()).unwrap();
        std::fs::set_permissions(scratch.home(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let port = free_port();
        scratch.set_str("NEXUS_PORT", &port.to_string());
        let holder = listener(port);
        let running = json!({"url": format!("http://127.0.0.1:{port}"), "pid": std::process::id(), "token": "kept"});
        write_info(&running).unwrap();
        let error = serve(Some(port), Some("0.0.0.0")).unwrap_err().to_string();
        assert!(error.contains(&port.to_string()), "{error}");
        assert_eq!(read_info().unwrap(), running);
        drop(holder);
    }

    #[test]
    fn start_names_an_unregistered_process_holding_the_port() {
        let _guard = lock();
        let mut scratch = Scratch::new(&["NEXUS_PORT"]);
        std::fs::create_dir_all(scratch.home()).unwrap();
        std::fs::set_permissions(scratch.home(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let port = free_port();
        scratch.set_str("NEXUS_PORT", &port.to_string());
        let holder = listener(port);
        let error = start().unwrap_err().to_string();
        assert!(error.contains(&format!("{}:{port} is already in use", host(None))), "{error}");
        drop(holder);
    }

    #[test]
    fn start_waits_for_a_registered_daemon_that_is_still_starting() {
        let _guard = lock();
        let mut scratch = Scratch::new(&["NEXUS_PORT"]);
        std::fs::create_dir_all(scratch.home()).unwrap();
        std::fs::set_permissions(scratch.home(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let port = free_port();
        scratch.set_str("NEXUS_PORT", &port.to_string());
        let mut child = Command::new("python3")
            .args(["-c", "import time; time.sleep(60)", "nexus", "serve"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let info = json!({"url": "http://127.0.0.1:1", "pid": child.id() as i64, "token": "t"});
        write_info(&info).unwrap();
        let error = start_with(0.3).unwrap_err().to_string();
        let _ = child.kill();
        let _ = child.wait();
        assert!(error.contains("did not start"), "{error}");
    }

    fn fd_list(output: &[u8]) -> String {
        let text = String::from_utf8_lossy(output);
        let line = text.lines().find(|line| line.contains("FDS:")).unwrap_or_else(|| panic!("no FDS line in {text:?}"));
        line.split_once("FDS:").unwrap().1.trim().to_string()
    }

    /// macOS's network library opens `com.apple.netsrc` kernel-control sockets without close-on-exec in the
    /// test process; children inherit those descriptors. They are not Nexus files and cannot be closed here.
    fn inherited_system_socket(fd: RawFd) -> bool {
        #[cfg(target_os = "macos")]
        unsafe {
            let mut addr: libc::sockaddr_storage = std::mem::zeroed();
            let mut len = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
            if libc::getpeername(fd, std::ptr::addr_of_mut!(addr).cast(), &mut len) != 0 {
                return false;
            }
            addr.ss_family == libc::AF_SYSTEM as libc::sa_family_t
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = fd;
            false
        }
    }

    #[cfg(target_os = "macos")]
    fn descriptor_detail(fd: RawFd) -> String {
        unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            let stat = if libc::fstat(fd, &mut st) == 0 {
                let mode = u32::from(st.st_mode);
                format!(
                    "fstat type={:#o} mode={:#o} rdev={}",
                    mode & u32::from(libc::S_IFMT),
                    mode & 0o7777,
                    st.st_rdev
                )
            } else {
                format!("fstat errno={:?}", std::io::Error::last_os_error().raw_os_error())
            };
            let mut addr: libc::sockaddr_storage = std::mem::zeroed();
            let mut len = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
            let peer = if libc::getpeername(fd, std::ptr::addr_of_mut!(addr).cast(), &mut len) == 0 {
                format!("peer family={}", addr.ss_family)
            } else {
                format!("peer errno={:?}", std::io::Error::last_os_error().raw_os_error())
            };
            let mut name: libc::sockaddr_storage = std::mem::zeroed();
            let mut name_len = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
            let local = if libc::getsockname(fd, std::ptr::addr_of_mut!(name).cast(), &mut name_len) == 0 {
                format!("name family={}", name.ss_family)
            } else {
                format!("name errno={:?}", std::io::Error::last_os_error().raw_os_error())
            };
            format!("{stat} {peer} {local}")
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn descriptor_detail(fd: RawFd) -> String {
        let _ = fd;
        String::new()
    }

    fn assert_only_own_descriptors(seen: &str, what: &str) {
        let fds: Vec<RawFd> = seen.split_whitespace().map(|part| part.parse().expect("descriptor number")).collect();
        assert!(fds.starts_with(&[0, 1, 2]), "{what}: standard descriptors missing: {seen:?}");
        let unexpected: Vec<String> = fds
            .into_iter()
            .filter(|fd| *fd > 2 && !inherited_system_socket(*fd))
            .map(|fd| format!("{fd} ({})", descriptor_detail(fd)))
            .collect();
        assert!(unexpected.is_empty(), "{what}: unexpected inherited descriptors {unexpected:?} in {seen:?}");
    }

    #[test]
    fn children_started_by_bash_kernel_and_terminal_inherit_only_their_own_descriptors() {
        use std::os::fd::AsRawFd;
        use std::sync::Arc;

        use base64::Engine as _;

        let _guard = lock();
        let mut scratch = Scratch::new(&["SHELL"]);
        scratch.set_str("SHELL", "/bin/bash");
        let listener = bind("127.0.0.1", free_port()).unwrap();
        let flags = unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_GETFD) };
        assert_ne!(flags & libc::FD_CLOEXEC, 0, "the listening socket must be close-on-exec");
        let store = nx_store::Store::open(scratch.home().join("nexus.db")).unwrap();

        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let workspace = dir.path().canonicalize().unwrap();

            let probe = "printf 'FDS:'; for ((n=0;n<64;n++)); do [ -e /dev/fd/$n ] && \
                         printf '%s ' \"$n\"; done; printf '\\n'";
            let out = nx_tools::bash::run(
                json!({"command": probe}),
                nx_types::ToolContext::new(workspace.clone()),
                &nx_tools::DefaultSettings,
                None,
                None,
            )
            .await
            .unwrap();
            assert_only_own_descriptors(&fd_list(out.text.as_bytes()), "bash");

            let python = nx_base::sidecar::sidecar_python().unwrap();
            let report = dir.path().join("sidecar-fds");
            let wrapper = dir.path().join("sidecar-probe");
            let quote = |text: &str| serde_json::to_string(text).unwrap();
            let (python_q, report_q) = (quote(&python.to_string_lossy()), quote(&report.to_string_lossy()));
            std::fs::write(
                &wrapper,
                format!(
                    "#!{}\nimport os, sys\n\
                     fds = [str(n) for n in range(64) if os.path.exists('/dev/fd/' + str(n))]\n\
                     open({report_q}, 'w').write(' '.join(fds) + '\\n')\n\
                     os.execv({python_q}, [{python_q}, *sys.argv[1:]])\n",
                    python.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
            let host = nx_tools::sidecar::Host::new(Some(wrapper));
            host.generation().unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let listed = loop {
                if let Ok(text) = std::fs::read_to_string(&report)
                    && !text.trim().is_empty()
                {
                    break text.trim().to_string();
                }
                assert!(Instant::now() < deadline, "the sidecar wrote no descriptor report");
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            assert_only_own_descriptors(&listed, "sidecar");
            host.stop();

            let service = nx_workers::TerminalService::new(None, Arc::new(|_| Vec::new())).unwrap();
            let terminal =
                service.create("p", &workspace.to_string_lossy(), "me", None, &json!(24), &json!(80)).unwrap();
            let aid = terminal.attach("me").unwrap();
            let mut stream = terminal.open_stream(&aid, None).unwrap();
            terminal.control(&aid, "acquire").unwrap();
            terminal
                .input(
                    &aid,
                    1,
                    b"printf 'FD''S:'; n=0; while [ $n -lt 64 ]; do [ -e /dev/fd/$n ] && \
                      printf '%s ' $n; n=$((n+1)); done; printf '\\n__E''ND__\\n'\n",
                )
                .unwrap();
            let mut seen = Vec::new();
            tokio::time::timeout(Duration::from_secs(10), async {
                while !String::from_utf8_lossy(&seen).contains("__END__") {
                    let frame = stream.next().await.expect("the terminal stream ended");
                    if frame["type"] == "output" {
                        let data = frame["data"].as_str().expect("output data");
                        seen.extend(base64::engine::general_purpose::STANDARD.decode(data).unwrap());
                    }
                }
            })
            .await
            .unwrap();
            assert_only_own_descriptors(&fd_list(&seen), "terminal");
            service.shutdown().await;
        });
        drop(store);
        drop(listener);
    }
}
