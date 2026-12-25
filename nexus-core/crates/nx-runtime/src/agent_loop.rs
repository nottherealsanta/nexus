//! loop.py.

use nx_types::Message;

/// A message to add before the next model call, with what it records.
pub struct Notice {
    pub message: Message,
}
