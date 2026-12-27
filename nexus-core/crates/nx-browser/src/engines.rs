//! The browser engines Core can drive, and the `browser.engine` setting's choices (`browser_engines.py`).
//!
//! The agent's Nexus browser is one of three composable components: the CEF `nexus-browser-engine` (paired
//! with Rune's live pane), a separately installed Chrome for Testing, or a system Chrome/Chromium/Edge.
//! `auto` keeps the original precedence: CEF, then Chrome for Testing, then a system browser. The user's own
//! browser (`browser: "user"`) is a separate feature, not an engine.

use std::path::PathBuf;

pub const AUTO: &str = "auto";
pub const CEF: &str = "cef";
pub const CHROME_FOR_TESTING: &str = "chrome-for-testing";
pub const SYSTEM: &str = "system";

pub const CHOICES: [&str; 4] = [AUTO, CEF, CHROME_FOR_TESTING, SYSTEM];
pub const DEFAULT: &str = AUTO;
pub const AUTO_ORDER: [&str; 3] = [CEF, CHROME_FOR_TESTING, SYSTEM];
pub const INSTALLABLE: [&str; 2] = [CEF, CHROME_FOR_TESTING];

pub fn label(engine: &str) -> &'static str {
    match engine {
        AUTO => "Automatic",
        CHROME_FOR_TESTING => "Chrome for Testing",
        SYSTEM => "System Chrome/Chromium/Edge",
        _ => "Nexus engine (CEF)",
    }
}

pub fn live_viewer(engine: &str) -> bool {
    engine == CEF
}

/// An engine found on this machine.
#[derive(Clone, Debug, PartialEq)]
pub struct Located {
    pub engine: &'static str,
    pub name: String,
    pub binary: PathBuf,
    pub is_nexus: bool,
}
