//! The Manager's system prompt. The text is a file next to the source, unedited from Python; the tests in `tests/`
//! compare it with the Python prompt.

pub const PROMPT: &str = include_str!("prompt.txt");
