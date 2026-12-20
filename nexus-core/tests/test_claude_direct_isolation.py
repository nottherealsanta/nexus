import dataclasses

import pytest

from nexus.llmhub.anthropic import AnthropicProvider
from nexus.llmhub.auth import SIGN_INS
from nexus.llmhub.auth.claude_direct import ClaudeDirectAuth
from nexus.llmhub.catalog import models_for
from nexus.llmhub.chat import ChatProvider
from nexus.llmhub.hub import provider_for, split_ref
from nexus.llmhub.providers import PROVIDERS, make
from nexus.llmhub.responses import ResponsesProvider
from nexus.llmhub.types import Request


class Auth:
    async def headers(self):
        return {}


@pytest.mark.parametrize("provider,kind", [("claude", AnthropicProvider), ("codex", ResponsesProvider),
    ("openai", ResponsesProvider), ("grok", ResponsesProvider), ("copilot", ChatProvider),
    ("opencode", ChatProvider), ("groq", ChatProvider), ("nvidia", ChatProvider), ("opendesign", ChatProvider)])
def test_existing_provider_routes_are_independent(provider, kind, monkeypatch, tmp_path):
    monkeypatch.setattr("nexus.llmhub.catalog.cache_path", lambda: tmp_path / "none.json")
    assert type(make(provider, Auth(), "claude-haiku-4-5")) is kind


def test_claude_is_the_only_registered_direct_provider():
    assert [f.name for f in dataclasses.fields(Request)] == [
        "model", "instructions", "messages", "tools", "reasoning_effort", "conversation_id", "thread_id"]
    assert SIGN_INS["claude"] is ClaudeDirectAuth
    assert "claude-direct" not in PROVIDERS and "claude-direct" not in SIGN_INS
    assert split_ref("claude-direct/model") == ("claude", "model")
    assert isinstance(provider_for("claude-direct/model")[0], AnthropicProvider)


def test_claude_catalog_uses_direct_policy():
    catalog = {"anthropic": {"models": {"claude-haiku-4-5": {
        "name": "Haiku", "tool_call": True, "reasoning": True, "reasoning_options": [{"type": "effort", "values": ["low", "high"]}]}}}}
    [direct] = models_for(catalog, "claude")
    assert direct.name == "Haiku" and direct.efforts != ("low", "high")


def test_direct_discovery_fails_closed_for_damaged_credentials(tmp_path, monkeypatch):
    from nexus.llmhub.auth.store import CredentialStore

    monkeypatch.delenv("CLAUDE_CODE_OAUTH_TOKEN", raising=False)
    store = CredentialStore(tmp_path / "auth.json")
    store.write("claude-direct", {"access_token": "sk-ant-oat-test", "expires_at": "invalid"})
    assert not ClaudeDirectAuth(store).logged_in()
    store.path.write_text("not JSON")
    assert not ClaudeDirectAuth(store).logged_in()


def test_direct_default_store_is_separate_and_no_env_autoconnect(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path))
    monkeypatch.setenv("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat-env")
    auth = ClaudeDirectAuth()
    assert auth.store.path == tmp_path / "claude-direct" / "auth.json"
    assert not auth.logged_in()
    assert auth._token() == "sk-ant-oat-env"  # explicit direct inference still accepts the environment token


@pytest.mark.asyncio
async def test_direct_lock_does_not_wait_for_shared_provider_lock(tmp_path):
    import asyncio

    from nexus.llmhub.auth.store import CredentialStore

    other = CredentialStore(tmp_path / "auth.json")
    direct = ClaudeDirectAuth(CredentialStore(tmp_path / "direct" / "auth.json"))
    async with other.alocked():
        async with asyncio.timeout(1):
            async with direct.store.alocked():
                direct.store.write("claude-direct", {"source": "test"})
