//! Pasted API keys kept in the private credential file (`auth/api_key.py`, `auth/opencode.py`).
//!
//! `$<ENV>` is used when set and nothing is stored. The key is read with no echo and saved only in
//! `auth.json`.

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;

use async_trait::async_trait;
use serde_json::json;

use super::*;

#[derive(Clone)]
pub struct ApiKeyAuth {
    pub store: CredentialStore,
    pub base: &'static str,
    pub provider: String,
    env: &'static str,
    hint: &'static str,
}

impl ApiKeyAuth {
    pub fn new(base: &'static str, env: &'static str, hint: &'static str, instance: Option<&str>) -> Self {
        Self { store: CredentialStore::new(), base, provider: instance.unwrap_or(base).into(), env, hint }
    }

    fn extra(&self) -> bool {
        self.provider != self.base
    }

    /// Environment credentials belong to the first account.
    fn env_key(&self) -> Option<String> {
        if self.extra() {
            return None;
        }
        std::env::var(self.env).ok().filter(|v| !v.is_empty())
    }

    fn stored(&self) -> Result<Option<String>, AuthError> {
        Ok(self.store.read(&self.provider)?.and_then(|e| field(&e, "api_key")))
    }

    fn key(&self) -> Result<Option<String>, AuthError> {
        Ok(self.stored()?.or_else(|| self.env_key()))
    }

    pub(crate) fn check_key(&self, key: &str) -> Result<(), AuthError> {
        if key.is_empty() || key.chars().count() > 4096 || key.chars().any(nx_base::compat::is_py_space) {
            return Err(AuthError::new(format!("{}: that does not look like an API key", self.provider)));
        }
        Ok(())
    }
}

/// `getpass`: a line from the terminal with echo off.
fn read_secret(prompt: &str) -> std::io::Result<String> {
    let tty = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    let fd = tty.as_raw_fd();
    // SAFETY: `termios` is plain data, filled by `tcgetattr` before it is used; `fd` stays open.
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    let saved = unsafe { libc::tcgetattr(fd, &mut old) } == 0;
    if saved {
        let mut quiet = old;
        quiet.c_lflag &= !libc::ECHO;
        // SAFETY: as above.
        unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &quiet) };
    }
    let mut line = String::new();
    let result = (&tty)
        .write_all(prompt.as_bytes())
        .and_then(|()| BufReader::new(&tty).read_line(&mut line));
    if saved {
        // SAFETY: restores the attributes read above.
        unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &old) };
    }
    let _ = (&tty).write_all(b"\n");
    result.map(|_| line)
}

#[async_trait]
impl HeaderSource for ApiKeyAuth {
    async fn headers(&self) -> Result<Headers, AuthError> {
        let auth = self.clone();
        let Some(key) = crate::util::blocking(move || auth.key()).await? else {
            let hint = if self.extra() { String::new() } else { format!(" or set {}", self.env) };
            let p = &self.provider;
            return Err(AuthError::new(format!("{p}: no API key; run `nexus login {p}`{hint}")));
        };
        Ok(vec![("authorization".into(), format!("Bearer {key}")), ("user-agent".into(), "nexus/0.10".into())])
    }
}

#[async_trait]
impl SignIn for ApiKeyAuth {
    fn methods(&self) -> &'static [&'static str] {
        &["api_key"]
    }

    fn logged_in(&self) -> Result<bool, AuthError> {
        Ok(self.key()?.is_some())
    }

    fn key_source(&self) -> Result<Option<&'static str>, AuthError> {
        Ok(if self.stored()?.is_some() { Some("stored") } else { self.env_key().map(|_| "env") })
    }

    fn logout(&self) -> Result<(), AuthError> {
        let _lock = self.store.locked()?;
        self.store.write(&self.provider, None)
    }

    async fn login(&self, _method: &str, notify: Notify, _open: Option<BrowserOpen>) -> Result<(), AuthError> {
        notify(format!("Paste your {} API key ({}). Input is hidden.", self.provider, self.hint));
        let auth = self.clone();
        crate::util::blocking(move || {
            let key = read_secret("API key: ")?;
            auth.set_key(nx_base::compat::py_strip(&key))
        })
        .await
    }

    fn accepts_key(&self) -> bool {
        true
    }

    fn set_key(&self, key: &str) -> Result<(), AuthError> {
        self.check_key(key)?;
        let _lock = self.store.locked()?;
        crate::accounts::check_storable(self.base, &self.provider)?;
        self.store.write(&self.provider, Some(json!({"api_key": key})))
    }
}
