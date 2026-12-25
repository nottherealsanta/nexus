//! The recorder.

mod error;
mod fsx;
pub mod host;
pub mod segmenter;
pub mod store;
pub mod transcript;

pub use error::{ErrorKind, RecorderError, Result};
