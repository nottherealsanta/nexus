//! One error type for the crate; the messages are Python's.

use nx_types::CoreError;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Db(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Python's `ValueError` (and `TypeError`).
    #[error("{0}")]
    Value(String),
    /// Python's `KeyError`.
    #[error("{0}")]
    Key(String),
    /// No such record (`LookupError`).
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    InputNotFound(String),
    /// An input is already starting a turn.
    #[error("{0}")]
    InputBusy(String),
    /// `StoreError`: the database cannot be opened or worked on without risking its contents.
    #[error("{0}")]
    Store(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn value(message: impl Into<String>) -> Self {
        Self::Value(message.into())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Value(e.to_string())
    }
}

impl From<nx_types::codec::CodecError> for Error {
    fn from(e: nx_types::codec::CodecError) -> Self {
        Self::Value(e.0)
    }
}

impl From<Error> for CoreError {
    fn from(e: Error) -> Self {
        match e {
            Error::Value(m) | Error::Key(m) => CoreError::Invalid(m),
            Error::NotFound(m) => CoreError::NotFound(m),
            Error::InputNotFound(m) => CoreError::InputNotFound(m),
            Error::InputBusy(m) => CoreError::InputBusy(m),
            other => CoreError::Internal(other.to_string()),
        }
    }
}
