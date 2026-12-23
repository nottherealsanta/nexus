"""Copilot serves its GPT models on /responses and everything else on /chat/completions."""

import json

from nexus.llmhub import catalog
from nexus.llmhub.chat import ChatProvider
from nexus.llmhub.providers import copilot_uses_responses, make
from nexus.llmhub.responses import ResponsesProvider


class _Auth:
    async def headers(self):
        return {}


def test_copilot_gpt_models_use_responses(monkeypatch, tmp_path):
    monkeypatch.setattr("nexus.llmhub.catalog.cache_path", lambda: tmp_path / "none.json")
    assert copilot_uses_responses("gpt-6-luna")
    assert not copilot_uses_responses("claude-sonnet-5")
    assert isinstance(make("copilot", _Auth(), "gpt-6-luna"), ResponsesProvider)
    assert isinstance(make("copilot", _Auth(), "claude-sonnet-5"), ChatProvider)


def test_copilot_routing_parses_the_catalog_once_until_it_changes(monkeypatch, tmp_path):
    path = tmp_path / "models.dev.json"
    monkeypatch.setattr(catalog, "cache_path", lambda: path)
    monkeypatch.setattr(catalog, "_parsed", None)
    parses = []
    loads = json.loads
    monkeypatch.setattr(catalog.json, "loads", lambda *a, **k: parses.append(1) or loads(*a, **k))

    def write(npm):
        path.write_text(json.dumps({"github-copilot": {"models": {"m": {"provider": {"npm": npm}}}}}))

    write("@ai-sdk/openai")
    assert all(isinstance(make("copilot", _Auth(), "m"), ResponsesProvider) for _ in range(5))
    assert len(parses) == 1
    write("@ai-sdk/openai-compatible")
    assert isinstance(make("copilot", _Auth(), "m"), ChatProvider)
    assert len(parses) == 2


