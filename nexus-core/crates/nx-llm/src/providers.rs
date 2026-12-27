//! The provider table: which wire dialect each provider speaks, where, and its quirks as data
//! (`llmhub/providers.py`).
//!
//! | id       | dialect   | endpoint                              | models.dev id  |
//! | -------- | --------- | ------------------------------------- | -------------- |
//! | codex    | responses | chatgpt.com/backend-api/codex         | openai         |
//! | claude   | messages  | api.anthropic.com/v1                  | anthropic      |
//! | grok     | responses | cli-chat-proxy.grok.com/v1            | xai            |
//! | copilot  | chat      | api.githubcopilot.com                 | github-copilot |
//! | opencode | chat      | opencode.ai/zen/go/v1 (OpenCode Go)   | opencode-go    |
//! | openai   | responses | api.openai.com/v1 (API key)           | openai         |
//! | groq     | chat      | api.groq.com/openai/v1 (API key)      | groq           |
//! | nvidia   | chat      | integrate.api.nvidia.com/v1 (API key) | nvidia         |
//! | opendesign | chat    | amr-link.open-design.ai/v1 (API key)  | none (`/v1/models`) |

use std::sync::{Arc, LazyLock};

use nx_types::{Provider, ProviderError};

use crate::anthropic::{AnthropicProvider, MessagesOptions};
use crate::auth::HeaderSource;
use crate::chat::{ChatProvider, ChatQuirks};
use crate::responses::{ResponsesProvider, ResponsesQuirks};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dialect {
    Responses(ResponsesQuirks),
    Chat(ChatQuirks),
    Messages,
    Scripted,
}

#[derive(Clone, Debug)]
pub struct ProviderInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub dialect: Dialect,
    pub base_url: String,
    /// Provider id on models.dev.
    pub catalog_id: &'static str,
    /// A live multi-step tool turn has run through this adapter.
    pub verified: bool,
}

pub(crate) fn dev_mode() -> bool {
    std::env::var("NEXUS10_DEV").is_ok_and(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

/// Development only (the parity harness): where every provider is served instead, or none.
fn dev_base() -> Option<String> {
    let base = std::env::var("NEXUS_DEV_PROVIDER_BASE").ok().filter(|_| dev_mode())?;
    Some(base.trim_end_matches('/').to_string()).filter(|b| !b.is_empty())
}

/// The table, with the offline mock in development and its endpoints moved to `base`.
pub(crate) fn build_table(dev: bool, base: Option<&str>) -> Vec<ProviderInfo> {
    let row = |id, label, dialect, url: &str, catalog_id, verified| ProviderInfo {
        id,
        label,
        dialect,
        base_url: base.map_or_else(|| url.to_string(), |base| format!("{base}/{id}")),
        catalog_id,
        verified,
    };
    let chat = Dialect::Chat(ChatQuirks::default());
    let codex = ResponsesQuirks {
        encrypted_reasoning: true,
        replay_raw: true,
        prompt_cache_key: true,
        session_header: Some("session-id"),
        thread_headers: true,
        instructions_in_input: true,
        ..ResponsesQuirks::default()
    };
    let openai = ResponsesQuirks {
        encrypted_reasoning: true,
        replay_raw: true,
        prompt_cache_key: true,
        ..ResponsesQuirks::default()
    };
    let grok = ResponsesQuirks { session_header: Some("x-grok-conv-id"), ..ResponsesQuirks::default() };
    let copilot = ChatQuirks { initiator_header: true, vision_header: true, session_header: None };
    let opencode = ChatQuirks { session_header: Some("x-opencode-session"), ..ChatQuirks::default() };
    let mut table = vec![
        row(
            "codex",
            "ChatGPT (Codex)",
            Dialect::Responses(codex),
            "https://chatgpt.com/backend-api/codex",
            "openai",
            true,
        ),
        row("claude", "Claude", Dialect::Messages, "https://api.anthropic.com/v1", "anthropic", true),
        row("grok", "xAI (SuperGrok)", Dialect::Responses(grok), "https://cli-chat-proxy.grok.com/v1", "xai", true),
        row(
            "copilot",
            "GitHub Copilot",
            Dialect::Chat(copilot),
            "https://api.githubcopilot.com",
            "github-copilot",
            true,
        ),
        row("opencode", "OpenCode Go", Dialect::Chat(opencode), "https://opencode.ai/zen/go/v1", "opencode-go", true),
        row("openai", "OpenAI (API key)", Dialect::Responses(openai), "https://api.openai.com/v1", "openai", false),
        row("groq", "Groq", chat, "https://api.groq.com/openai/v1", "groq", true),
        row("nvidia", "NVIDIA", chat, "https://integrate.api.nvidia.com/v1", "nvidia", true),
        row("opendesign", "OpenDesign", chat, "https://amr-link.open-design.ai/v1", "opendesign", false),
    ];
    if dev {
        let mut mock = row("mock", "Offline mock", Dialect::Scripted, "mock://", "mock", true);
        mock.base_url = "mock://".into();
        table.push(mock);
    }
    table
}

static TABLE: LazyLock<Vec<ProviderInfo>> = LazyLock::new(|| build_table(dev_mode(), dev_base().as_deref()));

/// Every provider, read from the environment once.
pub fn table() -> &'static [ProviderInfo] {
    &TABLE
}

pub fn info(id: &str) -> Option<&'static ProviderInfo> {
    table().iter().find(|p| p.id == id)
}

pub const COPILOT_RESPONSES: ResponsesQuirks = ResponsesQuirks {
    encrypted_reasoning: true,
    replay_raw: true,
    prompt_cache_key: true,
    initiator_header: true,
    vision_header: true,
    session_header: None,
    thread_headers: false,
    instructions_in_input: false,
};

/// Copilot serves its GPT models on `/responses` only; models.dev marks those with
/// `provider.npm = @ai-sdk/openai`.
pub fn copilot_uses_responses(model: Option<&str>) -> bool {
    let Some(model) = model.filter(|m| !m.is_empty()) else { return false };
    match crate::catalog::cached_entry("github-copilot", model) {
        Some(entry) => entry.get("provider").and_then(|p| p.get("npm")).is_some_and(|n| n == "@ai-sdk/openai"),
        None => ["gpt-5.", "gpt-6", "grok-", "mai-"].iter().any(|p| model.starts_with(p)),
    }
}

/// The adapter for base provider `provider_id`; `instance` names the account and tags its reasoning.
pub fn make(
    provider_id: &str,
    auth: Option<Arc<dyn HeaderSource>>,
    model: Option<&str>,
    instance: Option<&str>,
) -> Result<Arc<dyn Provider>, ProviderError> {
    let info = info(provider_id).ok_or_else(|| ProviderError::new(format!("unknown provider {provider_id}")))?;
    let name = instance.unwrap_or(info.id);
    if info.dialect == Dialect::Scripted {
        let model = model.filter(|m| !m.is_empty()).unwrap_or("hello");
        return Ok(Arc::new(crate::mock::MockProvider::new(model)));
    }
    let auth = auth.ok_or_else(|| ProviderError::new(format!("{provider_id}: no sign-in")))?;
    Ok(match info.dialect {
        Dialect::Messages => {
            let provider = AnthropicProvider::new(name, auth, MessagesOptions::default())?;
            // The Messages adapter has its URL built in; development sends it elsewhere.
            Arc::new(match dev_base() {
                Some(_) => provider.with_url(format!("{}/messages", info.base_url)),
                None => provider,
            })
        }
        _ if provider_id == "copilot" && copilot_uses_responses(model) => {
            Arc::new(ResponsesProvider::new(name, &info.base_url, auth, COPILOT_RESPONSES))
        }
        Dialect::Responses(quirks) => Arc::new(ResponsesProvider::new(name, &info.base_url, auth, quirks)),
        Dialect::Chat(quirks) => {
            let base = auth.base_url().filter(|_| dev_base().is_none());
            Arc::new(ChatProvider::new(name, base.as_deref().unwrap_or(&info.base_url), auth, quirks))
        }
        Dialect::Scripted => return Err(ProviderError::new("unreachable dialect")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_development_base_moves_every_provider_and_the_mock_is_dev_only() {
        for info in build_table(true, Some("http://127.0.0.1:9")) {
            let expected = match info.id {
                "mock" => "mock://".into(),
                id => format!("http://127.0.0.1:9/{id}"),
            };
            assert_eq!(info.base_url, expected);
        }
        assert!(!build_table(false, None).iter().any(|p| p.id == "mock"));
    }
}
