"""Step-cost fixes: refresh shares live history and the read-repeat guard follows it."""
from __future__ import annotations

from conftest import remembering

from nexus.llmhub.types import Message, Text, ToolCall, ToolResult
from nexus.server import make_runtime
from nexus.store import Store
from nexus.tools import ToolContext


async def test_refresh_reads_no_store_messages_and_guard_sees_live_history(tmp_path, monkeypatch):
    home = tmp_path / "home"
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    class Provider:
        name = "scripted"

    monkeypatch.setattr("nexus.runtime.provider_for", lambda ref: (Provider(), ref.partition("/")[2]))
    store = remembering(Store(tmp_path / "nexus.db"), "scripted/m")
    rt = make_runtime(store)
    workspace = tmp_path / "proj"
    workspace.mkdir()
    (workspace / "a.txt").write_text("first\nsecond\n")
    try:
        project = rt.open_project(str(workspace))
        session = rt.create_session(project, title=None, model=None, permission=None)
        store.append_message(session.id, Message("user", (Text("one"),)))
        active = rt._agent(session)
        before = active.request()
        calls: list[str] = []
        original = store.messages

        def counting(session_id: str):
            calls.append(session_id)
            return original(session_id)

        monkeypatch.setattr(store, "messages", counting)
        rt._refresh_call(active, session.id)
        assert calls == []
        after = active.request()
        assert after.messages == before.messages
        assert after.tools == before.tools and after.instructions == before.instructions

        read = active.tools["read"].run
        first = await read({"path": "a.txt"}, ToolContext(workspace, call_id="c1"))
        active.messages.append(Message("assistant", (ToolCall("c1", "read", '{"path": "a.txt"}'),)))
        active.messages.append(Message("tool", (ToolResult("c1", first),)))
        second = await read({"path": "a.txt"}, ToolContext(workspace, call_id="c2"))
        assert "unchanged since your read at call c1" in second
    finally:
        store.close()
