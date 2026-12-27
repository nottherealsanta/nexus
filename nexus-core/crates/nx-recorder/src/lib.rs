//! The recorder.

pub mod api;
mod error;
mod fsx;
pub mod host;
pub mod scheduler;
pub mod segmenter;
pub mod service;
pub mod store;
pub mod transcript;
pub mod transcript_log;

pub use error::{ErrorKind, RecorderError, Result};
