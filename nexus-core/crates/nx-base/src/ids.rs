//! `store.new_id` and Python's `secrets.token_hex`.

use std::fmt::Write;
use std::time::{SystemTime, UNIX_EPOCH};

/// `secrets.token_hex(bytes)`.
pub fn token_hex(bytes: usize) -> String {
    let mut raw = vec![0; bytes];
    getrandom::fill(&mut raw).expect("the OS random source");
    raw.iter().fold(String::with_capacity(bytes * 2), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// `<prefix>_<milliseconds in hex><8 random hex digits>`.
pub fn new_id(prefix: &str) -> String {
    let millis = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    format!("{prefix}_{millis:x}{}", token_hex(4))
}
