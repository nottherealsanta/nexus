//! What a CLI command may fail with.

use std::fmt;

/// The errors `cli.main` prints: expected errors in red with exit 1, SystemExit texts without color, and
/// argparse's own exits.
#[derive(Debug, Clone)]
pub enum Error {
    /// An expected error (`_expected_errors`): red text to stderr, exit 1.
    Expected(String),
    /// `SystemExit("...")` as daemon.serve raises on a failed bind: plain text to stderr, exit 1.
    Plain(String),
    /// Exit with this status after printing the message (if any).
    Exit(i32, String),
    /// argparse's own exit: help/version on stdout, or usage + error on stderr.
    ArgExit { code: i32, stdout: String, stderr: String },
    /// Ctrl-C.
    Interrupted,
}

impl Error {
    pub fn expected(message: impl Into<String>) -> Self {
        Error::Expected(message.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Expected(m) | Error::Plain(m) | Error::Exit(_, m) => f.write_str(m),
            Error::ArgExit { code, .. } => write!(f, "exit {code}"),
            Error::Interrupted => f.write_str("interrupted"),
        }
    }
}

impl std::error::Error for Error {}

impl std::convert::From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Error::Expected(error.to_string())
    }
}

impl std::convert::From<nx_base::paths::HomeError> for Error {
    fn from(error: nx_base::paths::HomeError) -> Self {
        Error::Expected(error.to_string())
    }
}

impl std::convert::From<nx_config::ConfigError> for Error {
    fn from(error: nx_config::ConfigError) -> Self {
        Error::Expected(error.to_string())
    }
}

impl std::convert::From<nx_llm::auth::AuthError> for Error {
    fn from(error: nx_llm::auth::AuthError) -> Self {
        Error::Expected(error.message)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
