//! Small helpers: Python's `secrets`.

use base64::Engine;

fn random(count: usize) -> Vec<u8> {
    let mut bytes = vec![0; count];
    if let Err(error) = getrandom::fill(&mut bytes) {
        // There is no safe substitute for a token.
        tracing::error!("no random bytes: {error}");
        std::process::abort();
    }
    bytes
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn token_hex(count: usize) -> String {
    hex(&random(count))
}

pub(crate) fn token_urlsafe(count: usize) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random(count))
}
