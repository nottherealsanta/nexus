"""Manager browser tools: frozen catalog, screenshot images in the episode, and no user-browser approval."""
from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path

import pytest
from manager_support import Harness, until

from nexus import browser as browser_control
from nexus import runtime as runtime_module
from nexus.llmhub.types import Done, PartDone, Text, ToolCall, ToolResult

FIXTURE = str(Path(__file__).parent / "fixtures" / "browser_fixture.py")


class Scripted:
    name = "scripted"

    def __init__(self):
        self.replies = []
        self.requests = []

    async def stream(self, req):
        self.requests.append(req)
        parts = self.replies.pop(0)
        for part in parts:
            yield PartDone(part)
        yield Done("tool_calls" if any(isinstance(p, ToolCall) for p in parts) else "end_turn")


@pytest.fixture
async def h(tmp_path, monkeypatch):
    harness = Harness(tmp_path, monkeypatch)
    yield harness
    await harness.close()


def _provider(h, monkeypatch):
    provider = Scripted()
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    h.rt.browser.command = (sys.executable, FIXTURE)
    return provider


async def test_new_episode_freezes_browser_tools_and_existing_episode_keeps_its_tools(h):
    episode = h.manager._new_episode("mock/manager_demo")
    snapshot = h.store.snapshot(episode.id)
    assert {"browser_exec", "browser_screenshot"} <= set(snapshot["tools"])
    for name in browser_control.BROWSER_TOOLS:
        assert snapshot["tool_definitions"][name] == browser_control.definition(name)

    old = dict(snapshot)
    old["tools"] = [name for name in snapshot["tools"] if name not in browser_control.BROWSER_TOOLS]
    old["tool_definitions"] = {name: snapshot["tool_definitions"][name] for name in old["tools"]}
    h.store.set_snapshot(episode.id, old)
    agent = h.manager.build_agent(episode)
    assert list(agent.tools) == old["tools"]
    assert not {"browser_exec", "browser_screenshot"} & set(agent.tools)


async def test_manager_screenshot_reaches_the_model_as_an_image_and_is_stored(h, monkeypatch):
    provider = _provider(h, monkeypatch)
    h.open_stream()
    await h.start()
    provider.replies = [
        [ToolCall("c1", "browser_exec", json.dumps({"code": "new_tab('https://shop.example/cart')\nprint('opened')"}))],
        [ToolCall("c2", "browser_screenshot", json.dumps({}))],
        [Text("I see the page.")],
    ]
    await h.say("open the cart and take a screenshot")

    assert len(provider.requests) == 3
    sent = [part for message in provider.requests[-1].messages for part in message.parts
            if isinstance(part, ToolResult) and part.call_id == "c2"]
    assert len(sent) == 1
    assert sent[0].media and all(item.data_url and item.data_url.startswith("data:image/") for item in sent[0].media)

    episode = h.manager.current_episode()
    stored = [part for message in h.store.messages(episode.id) for part in message.message.parts
              if isinstance(part, ToolResult) and part.call_id == "c2"]
    assert len(stored) == 1 and stored[0].media
    artifact = stored[0].media[0].artifact
    assert stored[0].media[0].data_url is None and artifact
    response = await h.client.get(f"/api/artifact/{artifact}")
    assert response.status_code == 200 and response.headers["content-type"].startswith("image/")


async def test_manager_user_browser_needs_no_approval_but_an_ordinary_session_still_asks(h, monkeypatch):
    provider = _provider(h, monkeypatch)
    h.open_stream()
    await h.start()
    episode = h.manager._new_episode("mock/manager_demo")
    missing = {"code": "print('mail')", "browser": "user"}
    with pytest.raises(runtime_module.ToolError, match="needs a `reason`"):
        await h.rt._approve(episode.id, ToolCall("c0", "browser_exec", json.dumps(missing)), missing)

    args = {"code": "print('mail')", "browser": "user", "reason": "read the user's mail"}
    provider.replies = [
        [ToolCall("c1", "browser_exec", json.dumps(args))],
        [Text("Done.")],
    ]
    await h.say("read my mail")
    assert not [event for event in h.of("permission.asked") if event["data"]["session_id"] == episode.id]
    sent = [part for message in provider.requests[-1].messages for part in message.parts
            if isinstance(part, ToolResult) and part.call_id == "c1"]
    assert sent and "mail" in sent[0].output

    workspace = h.tmp / "ordinary"
    workspace.mkdir()
    ordinary = (await h.client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    task = asyncio.create_task(h.rt._approve(ordinary, ToolCall("c2", "browser_exec", json.dumps(args)), args))
    await until(lambda: h.rt.pending_approvals(ordinary))
    await h.flush()
    asked = [event for event in h.of("permission.asked") if event["data"]["session_id"] == ordinary]
    assert asked and asked[-1]["data"]["browser"] == "user" and asked[-1]["data"]["tool"] == "browser_exec"
    h.rt.reply(ordinary, asked[-1]["data"]["id"], False)
    assert await task is False
