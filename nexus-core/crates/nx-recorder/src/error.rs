//! A recorder failure with a stable code for the service/HTTP layer.

use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Recorder,
    NotFound,
    Conflict,
    Invalid,
    Corrupt,
    Security,
    /// An operating system failure (Python's `OSError`), not a recorder rule.
    Io,
}

#[derive(Clone, Debug)]
pub struct RecorderError {
    pub kind: ErrorKind,
    pub code: String,
    pub message: String,
    pub details: Box<Map<String, Value>>,
}

pub type Result<T, E = RecorderError> = std::result::Result<T, E>;

impl RecorderError {
    pub fn new(kind: ErrorKind, code: impl Into<String>, message: impl Into<String>) -> Self {
        let code = code.into();
        let mut message = message.into();
        if message.is_empty() {
            message.clone_from(&code);
        }
        Self { kind, code, message, details: Box::default() }
    }
    pub fn base(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Recorder, code, message)
    }
    pub fn not_found(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotFound, code, message)
    }
    pub fn conflict(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Conflict, code, message)
    }
    pub fn invalid(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, code, message)
    }
    pub fn corrupt(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Corrupt, code, message)
    }
    pub fn security(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Security, code, message)
    }
    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.details.insert(key.to_owned(), value.into());
        self
    }
}

impl std::fmt::Display for RecorderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RecorderError {}

impl From<std::io::Error> for RecorderError {
    fn from(error: std::io::Error) -> Self {
        Self::new(ErrorKind::Io, "recording_unreadable", error.to_string())
    }
}
