use nx_types::CoreError;
use serde_json::{Value, json};

/// The failures of `files.py`: `ValueError`, `NotText`, `FsError` and `StaleFile`.
#[derive(Clone, Debug, PartialEq)]
pub enum FileError {
    Value(String),
    /// A file the built-in editor cannot show: binary, not UTF-8, or over the size limit.
    NotText {
        message: String,
        mime: Option<String>,
        size: Option<u64>,
        reason: &'static str,
    },
    /// A host-scoped file operation failed with an HTTP status and stable error code.
    Fs {
        message: String,
        code: &'static str,
        status: u16,
    },
    /// The file is not at the revision the writer read; nothing was written.
    Stale {
        message: String,
        revision: Option<String>,
    },
}

impl FileError {
    pub fn value(message: impl Into<String>) -> Self {
        Self::Value(message.into())
    }

    pub fn fs(message: impl Into<String>, code: &'static str) -> Self {
        Self::Fs { message: message.into(), code, status: 400 }
    }

    pub fn fs_status(message: impl Into<String>, code: &'static str, status: u16) -> Self {
        Self::Fs { message: message.into(), code, status }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Value(message) => message,
            Self::NotText { message, .. } | Self::Fs { message, .. } | Self::Stale { message, .. } => message,
        }
    }

    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::Fs { code, .. } => Some(code),
            Self::NotText { .. } => Some("not_text"),
            Self::Stale { .. } => Some("stale_file"),
            Self::Value(_) => None,
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            Self::Value(_) => 400,
            Self::NotText { .. } => 415,
            Self::Fs { status, .. } => *status,
            Self::Stale { .. } => 409,
        }
    }

    /// The HTTP body the file routes send.
    pub fn body(&self) -> Value {
        match self {
            Self::NotText { message, mime, size, reason } => {
                json!({"error": message, "code": "not_text", "mime": mime, "size": size, "reason": reason})
            }
            Self::Fs { message, code, .. } => json!({"error": message, "code": code}),
            Self::Stale { message, revision } => {
                json!({"error": message, "code": "stale_file", "current_revision": revision})
            }
            Self::Value(message) => json!({"error": message}),
        }
    }
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for FileError {}

impl From<FileError> for CoreError {
    fn from(error: FileError) -> Self {
        match error {
            FileError::Value(message) => Self::Invalid(message),
            FileError::Fs { message, code, status } => Self::Status { status, message, code: Some(code.into()) },
            FileError::NotText { .. } => {
                Self::Status { status: 415, message: error.message().into(), code: Some("not_text".into()) }
            }
            FileError::Stale { message, revision } => Self::Conflict {
                message,
                code: Some("stale_file".into()),
                payload: json!({"current_revision": revision}).as_object().cloned(),
            },
        }
    }
}

/// `WorktreeError` and `GitError`: a Git or path validation failure, with an optional machine code.
#[derive(Clone, Debug, PartialEq)]
pub struct GitError {
    pub message: String,
    pub code: Option<&'static str>,
    pub status: u16,
}

impl GitError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None, status: 400 }
    }

    pub fn coded(message: impl Into<String>, code: &'static str, status: u16) -> Self {
        Self { message: message.into(), code: Some(code), status }
    }
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GitError {}

impl From<GitError> for CoreError {
    fn from(error: GitError) -> Self {
        match error.code {
            None => Self::Invalid(error.message),
            Some(code) => Self::Status { status: error.status, message: error.message, code: Some(code.into()) },
        }
    }
}
