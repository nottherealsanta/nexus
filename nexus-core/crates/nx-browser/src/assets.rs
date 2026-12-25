//! The non-Rust files the browser code ships: the extension, the theme, the in-page JavaScript and the
//! browser-use launcher. They move later; this module is the only place that knows where they are.

use std::path::PathBuf;

macro_rules! asset {
    ($name:literal) => {
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../nexus/", $name))
    };
}
pub(crate) use asset;

/// The folder holding `browser_extension/`, `browser_theme/` and `browser_launch.py`.
pub const ASSETS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../nexus");

pub fn launcher_script() -> PathBuf {
    PathBuf::from(ASSETS_DIR).join("browser_launch.py")
}
