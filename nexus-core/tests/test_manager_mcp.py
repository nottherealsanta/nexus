"""Manager MCP tools: global servers only, frozen at episode creation, authority and audit in code."""
from __future__ import annotations

import copy
import json
from types import SimpleNamespace

import pytest
from manager_support import Harness

from nexus.manager.turn import TurnState
from nexus.mcp import bridge
from nexus.mcp.manager import McpManager
from nexus.mcp.search import Entry
from nexus.mcp.search import Result as McpSearchResult
from nexus.tools.base import ToolError


class FakeTool:
    def __init__(self, name: str, read_only: bool) -> None:
        self.name = name
        self.description = f"{name} test tool"
        self.input_schema = {"type": "object", "properties": {"text": {"type": "string"}}}
        self.annotations = SimpleNamespace(read_only_hint=True) if read_only else None


class FakeConnection:
    state = "connected"
    error = None

    def __init__(self, server: str, tools: list[tuple[str, bool]]) -> None:
        self.config = SimpleNamespace(name=server, enabled=True)
        self.tools = [FakeTool(name, read_only) for name, read_only in tools]


class FakeMcp:
    """The subset of McpManager the Manager and Runtime MCP proxies use, without spawning a server."""

    def __init__(self, servers: dict[str, list[tuple[str, bool]]]) -> None:
        self.connections = {name: FakeConnection(name, tools) for name, tools in servers.items()}
        self.calls: list[tuple[str, dict]] = []
        self.connected: list[str] = []

    def names(self, *, enabled_only: bool = True) -> list[str]:
        return sorted(self.connections)

    async def connect_all(self, names: list[str]) -> dict[str, str | None]:
        self.connected = list(names)
        return {n: None for n in names}

    def listing(self, names: list[str], *, full: bool, max_listed: int) -> str:
        return McpManager.listing_connections({n: self.connections[n] for n in names}, full=full, max_listed=max_listed)

    def approval(self, target: str) -> tuple[str, bool]:
        server, _, tool = target.partition("/")
        name = bridge.qualified_name(server, tool)
        connection = self.connections.get(server)
        if connection is not None:
            for known in connection.tools:
                if known.name == tool:
                    return name, bridge.read_only(known)
        return name, False

    async def search(self, query: str, *, servers: list[str], server: str | None, limit: int) -> McpSearchResult:
        entries = [Entry(s, t) for s in servers if s in self.connections for t in self.connections[s].tools]
        matches = tuple(e for e in entries if not query or query in e.tool.name or query in e.tool.description)
        return McpSearchResult(matches[:limit], len(matches))

    async def call(self, target: str, arguments: dict, save=None) -> tuple[str, bool]:
        self.calls.append((target, arguments))
        return f"{target} result {json.dumps(arguments, sort_keys=True)}", False

    async def close(self) -> None:
        pass


@pytest.fixture
async def h(tmp_path, monkeypatch):
    harness = Harness(tmp_path, monkeypatch)
    yield harness
    await harness.close()


def turn(h: Harness, episode_id: str, *, source: str = "typed", heard: str = "hello") -> TurnState:
    state = TurnState("mt_1", source, heard, index=1, episode_id=episode_id)
    h.manager.turn = state
    return state


async def test_new_episode_declares_mcp_globals_frozen_and_none_without_servers(h):
    mcp = FakeMcp({"fx": [("echo", True), ("write_note", False)]})
    h.rt.mcp = mcp
    # A project-scoped file in the Manager's own hidden project is never consulted.
    project_file = h.home / "manager" / ".mcp.json"
    project_file.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    project_file.write_text(json.dumps({"mcpServers": {"proj": {"command": "/nonexistent/proj"}}}),
                            encoding="utf-8")

    first = h.manager._new_episode("mock/manager_demo")
    snapshot = h.store.snapshot(first.id)
    assert {"mcp_tool_search", "mcp_call"} <= set(snapshot["tools"])
    assert snapshot["mcp"]["servers"] == ["fx"] and snapshot["mcp"]["scopes"] == {"fx": "global"}
    assert "fx/echo" in snapshot["tool_definitions"]["mcp_tool_search"]["description"]
    assert "proj" not in snapshot["tool_definitions"]["mcp_tool_search"]["description"]

    h.rt.mcp = FakeMcp({})
    none = h.manager._new_episode("mock/manager_demo")
    none_snapshot = h.store.snapshot(none.id)
    assert "mcp_tool_search" not in none_snapshot["tools"]
    assert "mcp_call" not in none_snapshot["tools"]
    # The project file alone still declares nothing.
    assert none_snapshot["mcp"]["servers"] == []


async def test_existing_episode_keeps_its_frozen_mcp_catalog_after_config_change(h):
    h.rt.mcp = FakeMcp({"fx": [("echo", True), ("write_note", False)]})
    first = h.manager._new_episode("mock/manager_demo")
    before = copy.deepcopy(h.store.snapshot(first.id))

    h.rt.mcp = FakeMcp({"other": [("ping", True)]})
    second = h.manager._new_episode("mock/manager_demo")
    assert h.store.snapshot(first.id) == before
    after = h.store.snapshot(second.id)
    assert after["mcp"]["servers"] == ["other"]
    assert "other/ping" in after["tool_definitions"]["mcp_tool_search"]["description"]
    assert "fx/echo" not in after["tool_definitions"]["mcp_tool_search"]["description"]

    old_agent = h.manager.build_agent(h.store.session(first.id))
    assert {"mcp_tool_search", "mcp_call"} <= set(old_agent.tools)


async def test_read_only_mcp_call_runs_on_a_notification_turn_and_is_audited(h):
    mcp = FakeMcp({"fx": [("echo", True), ("write_note", False)]})
    h.rt.mcp = mcp
    episode = h.manager._new_episode("mock/manager_demo")
    state = turn(h, episode.id, source="wake", heard="a notification started this")
    tools = h.manager.tools

    found = await tools.mcp_tool_search({"query": "echo"})
    assert "fx/echo" in found and "(read only)" in found
    result = await tools.mcp_call({"tool": "fx/echo", "arguments": {"text": "hi"}})
    assert result.startswith("fx/echo result")
    assert mcp.calls == [("fx/echo", {"text": "hi"})]
    assert not state.acted

    calls = [row for row in h.store.audit(tool="mcp_call") if row["ok"]]
    assert calls and calls[0]["heard"] == "a notification started this"
    assert calls[0]["target"] == "fx/echo" and "fx/echo result" in calls[0]["result"]
    searches = [row for row in h.store.audit(tool="mcp_tool_search") if row["ok"]]
    assert searches and searches[0]["heard"] == "a notification started this"


async def test_mutating_mcp_call_refused_without_authority_and_allowed_with_it(h):
    mcp = FakeMcp({"fx": [("echo", True), ("write_note", False)]})
    h.rt.mcp = mcp
    episode = h.manager._new_episode("mock/manager_demo")
    tools = h.manager.tools

    turn(h, episode.id, source="wake", heard="wake word only")
    with pytest.raises(ToolError, match="notification"):
        await tools.mcp_call({"tool": "fx/write_note", "arguments": {"text": "x"}})
    assert mcp.calls == []
    refused = h.store.audit(tool="mcp_call")[0]
    assert not refused["ok"] and refused["target"] == "fx/write_note"

    state = turn(h, episode.id, source="typed", heard="yes write the note")
    result = await tools.mcp_call({"tool": "fx/write_note", "arguments": {"text": "x"}})
    assert result.startswith("fx/write_note result") and state.acted
    assert mcp.calls == [("fx/write_note", {"text": "x"})]
    allowed = h.store.audit(tool="mcp_call")[0]
    assert allowed["ok"] and allowed["heard"] == "yes write the note"


async def test_project_scoped_server_is_not_callable_from_the_manager(h):
    mcp = FakeMcp({"fx": [("echo", True)]})
    h.rt.mcp = mcp
    episode = h.manager._new_episode("mock/manager_demo")
    turn(h, episode.id)
    with pytest.raises(ToolError, match="not available"):
        await h.manager.tools.mcp_call({"tool": "proj/echo", "arguments": {}})
    assert mcp.calls == []


async def test_episode_creation_connects_enabled_global_servers(h):
    mcp = FakeMcp({"fx": [("echo", True)]})
    h.rt.mcp = mcp
    session = await h.manager.debug_session()
    assert mcp.connected == ["fx"]
    assert {"mcp_tool_search", "mcp_call"} <= set(h.store.snapshot(session["id"])["tools"])
