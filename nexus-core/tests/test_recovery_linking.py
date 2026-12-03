"""Recovery's startup reads stay bounded per session and per turn."""
from __future__ import annotations

from pathlib import Path

from nexus.bench import fixture
from nexus.bus import Bus
from nexus.llmhub.types import Message, Text, ToolCall, ToolResult
from nexus.recovery import Recovery
from nexus.runtime import Runtime, message_json
from nexus.store import Store


def _session(store: Store, workspace: Path):
    project, _ = store.project_for_path(str(workspace))
    return store.create_session(project, title="recovery", agent="build")


def _event(store: Store, session_id: str, data: dict) -> dict:
    bus = Bus()
    bus.attach(store)
    return bus.publish("message.added", data, session_id=session_id)


def test_recovery_links_each_session_with_one_event_read(tmp_path, monkeypatch):
    workspace = tmp_path / "proj"
    workspace.mkdir()
    store = Store(tmp_path / "nexus.db")
    try:
        session = _session(store, workspace)
        linked = store.append_message(session.id, Message("user", (Text("linked"),)))
        first = _event(store, session.id, message_json(linked))
        unlinked = store.append_message(session.id, Message("user", (Text("unlinked"),)))
        other = _session(store, workspace)
        other_message = store.append_message(other.id, Message("user", (Text("other"),)))
        other_event = _event(store, other.id, message_json(other_message))
    finally:
        store.close()

    reads: list[str] = []
    original = Store.message_events

    def counted(self, session_id):
        reads.append(session_id)
        return original(self, session_id)

    def forbidden(self, session_id, message_id):
        raise AssertionError("event_for_message must not run per message during recovery")

    monkeypatch.setattr(Store, "message_events", counted)
    monkeypatch.setattr(Store, "event_for_message", forbidden)
    runtime = Runtime(Store(tmp_path / "nexus.db"), Bus())
    try:
        runtime.recover()
        assert sorted(reads) == sorted([session.id, other.id])
        assert runtime.store.message_event_id(linked.id) == first["id"]
        assert runtime.store.message_event_id(other_message.id) == other_event["id"]
        assert runtime.store.message_event_id(unlinked.id) is not None
        # The message without an announcement was published exactly once.
        announcements = [e for e in runtime.store.events(session.id, limit=5000)
                         if e["type"] == "message.added" and e["data"].get("id") == unlinked.id]
        assert len(announcements) == 1
    finally:
        runtime.store.close()


def test_tools_for_turn_fills_inserted_output_in_one_batch(tmp_path, monkeypatch):
    workspace = tmp_path / "proj"
    workspace.mkdir()
    store = Store(tmp_path / "nexus.db")
    try:
        session = _session(store, workspace)
        turn = store.start_turn(session.id)
        call = ToolCall("call_1", "bash", '{"command": "echo hi"}')
        store.mark_tool_started(turn["id"], session.id, call)
        store.save_tool_message(session.id, Message("tool", (ToolResult(call.id, "hi"),)),
                                turn_id=turn["id"])

        def forbidden(*args, **kwargs):
            raise AssertionError("tools_for_turn must not read one output per row")

        monkeypatch.setattr(Store, "_result_output", forbidden)
        [row] = store.tools_for_turn(turn["id"])
        assert row["state"] == "inserted" and row["output"] == "hi"
    finally:
        store.close()


def test_losses_does_not_read_inserted_tool_output(tmp_path, monkeypatch):
    workspace = tmp_path / "proj"
    workspace.mkdir()
    store = Store(tmp_path / "nexus.db")
    try:
        session = _session(store, workspace)
        turn = store.start_turn(session.id)
        call = ToolCall("call_code", "code", '{"source": "1 + 1"}')
        store.mark_tool_started(turn["id"], session.id, call)
        store.save_tool_message(session.id, Message("tool", (ToolResult(call.id, "2"),)),
                                turn_id=turn["id"])
        store.finish_turn(turn["id"], "completed", steps=1)

        def forbidden(*args, **kwargs):
            raise AssertionError("recovery losses must not read tool output")

        monkeypatch.setattr(Store, "_result_output", forbidden)
        runtime = Runtime(store, Bus())
        losses = Recovery(runtime)._losses(session.id, runtime.store.turn(turn["id"]))
        assert losses["kernels"] is True
    finally:
        store.close()


def test_bench_fixture_links_messages_and_finishes_recovery(tmp_path):
    manifest = fixture.generate(tmp_path / "f" / "small.db", "small")
    store = Store(tmp_path / "f" / "small.db")
    try:
        def count(sql: str) -> int:
            return store.db.execute(sql).fetchone()[0]

        assert count("select count(*) from message where event_id is null") == 0
        assert count("select count(*) from turn where recovery != 'done'") == 0
        assert count("select count(*) from turn where status != 'completed'") == 0
        assert count("select count(*) from event where type = 'message.added'") == count(
            "select count(*) from message")
        assert count("select count(*) from message where event_id != -1") == count(
            "select count(*) from message")
        assert manifest["counts"]["turn"] == count("select count(*) from turn")
    finally:
        store.close()
