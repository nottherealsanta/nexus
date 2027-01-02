//! Reporting back: Core tells the user on WhatsApp when a session he handed over from there is done or needs him,
//! and passes his own words on to exactly that report. The server implements it (`nx-server/src/follow.rs`); the
//! Manager's tools only arm it and hand over the answer.

use async_trait::async_trait;

/// The user's answer to one report. The model chooses only the report; the words are the user's own.
#[derive(Clone, Debug)]
pub struct Reply {
    /// The `#n` of the report.
    pub number: u64,
    /// What the user typed in this turn, verbatim.
    pub heard: String,
    /// The message of ours the user replied to on WhatsApp.
    pub quoted: Option<String>,
    /// The conversation the answer was given in.
    pub episode_id: String,
}

#[async_trait]
pub trait Follow: Send + Sync {
    /// Report on this root session from `since` (the time just before the work was handed over).
    fn arm(&self, root_id: &str, since: f64) -> Result<(), String>;

    /// Send Knuth's own message of a turn that no WhatsApp message started, once per key.
    fn say(&self, key: &str, text: &str) -> Result<(), String>;

    async fn answer(&self, reply: Reply) -> Result<String, String>;
}
