"""The request prefix stays byte-identical as an agent turn progresses, on every wire dialect, so provider prompt
caches keep hitting. Copilot's Responses route also carries the cache key and replays reasoning."""
import itertools
import json

import pytest

from nexus.llmhub import chat, responses
from nexus.llmhub.providers import COPILOT_RESPONSES, PROVIDERS, copilot_uses_responses, make
from nexus.llmhub.types import Done, PartDone, Reasoning, Text, ToolCall
from nexus.loop import Agent


class Scripted:
    name = "scripted"

    def __init__(self, replies):
        self.replies = list(replies)
        self.requests = []

    async def stream(self, req):
        self.requests.append(req)
        parts = self.replies.pop(0)
        for part in parts:
            yield PartDone(part)
        yield Done("tool_calls" if any(isinstance(p, ToolCall) for p in parts) else "end_turn")


class _Auth:
    async def headers(self):
        return {}


def _reasoning(origin):
    return Reasoning("think", origin=origin, raw={"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "enc"})


@pytest.mark.parametrize("dialect", ["codex", "copilot-responses", "chat"])
async def test_each_step_extends_the_previous_request(tmp_path, dialect):
    origin = {"codex": "codex", "copilot-responses": "copilot", "chat": "opencode"}[dialect]
    provider = Scripted([
        [_reasoning(origin), ToolCall("c1", "write", '{"path": "a.txt", "content": "a"}')],
        [ToolCall("c2", "write", '{"path": "b.txt", "content": "b"}')],
        [Text("done")],
    ])
    agent = Agent(provider, model="m", workspace=tmp_path, instructions="stable", conversation_id="conv")
    [e async for e in agent.turn("go")]

    if dialect == "chat":
        bodies = [chat.build_body(r, origin=origin) for r in provider.requests]
        history = "messages"
    else:
        quirks = PROVIDERS["codex"].quirks if dialect == "codex" else COPILOT_RESPONSES
        bodies = [responses.build_body(r, origin=origin, quirks=quirks) for r in provider.requests]
        history = "input"
        assert all(b["prompt_cache_key"] == "conv" for b in bodies)
    assert len(bodies) == 3
    for earlier, later in itertools.pairwise(bodies):
        assert {k: v for k, v in earlier.items() if k != history} == {k: v for k, v in later.items() if k != history}
        assert json.dumps(later[history][:len(earlier[history])]) == json.dumps(earlier[history])
        assert len(later[history]) > len(earlier[history])
    if dialect != "chat":
        assert any(item.get("type") == "reasoning" for item in bodies[-1]["input"])


def test_copilot_responses_route_gets_cache_key_and_replay(monkeypatch, tmp_path):
    monkeypatch.setattr("nexus.llmhub.catalog.cache_path", lambda: tmp_path / "none.json")
    assert copilot_uses_responses("gpt-6-luna")
    provider = make("copilot", _Auth(), "gpt-6-luna")
    assert provider._quirks is COPILOT_RESPONSES
    assert COPILOT_RESPONSES.initiator_header and COPILOT_RESPONSES.vision_header
