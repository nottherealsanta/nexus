"""A tool's output is stored once: in its tool message. An `inserted` tool row keeps none and reads it from there."""
from __future__ import annotations

import pytest
from test_native_inspector import data  # noqa: F401 - the shared inspector fixture

from nexus.inspector_data import inspect
from nexus.llmhub.types import Message, Text, ToolCall, ToolResult


def _run_call(s, sid, call_id: str, output: str) -> str:
    turn = s.start_turn(sid)
    call = ToolCall(call_id, "bash", '{"command":"echo hi"}')
    s.save_assistant_message(sid, Message("assistant", (Text("running"), call)), turn_id=turn["id"])
    s.mark_tool_started(turn["id"], sid, call)
    s.mark_tool_finished(turn["id"], sid, call, ToolResult(call_id, output))
    s.save_tool_message(sid, Message("tool", (ToolResult(call_id, output),)), turn_id=turn["id"])
    s.finish_turn(turn["id"], "completed")
    return turn["id"]


def _stored_output(s, turn_id: str, call_id: str):
    return s.db.execute("select output from turn_tool where turn_id = ? and call_id = ?",
                        (turn_id, call_id)).fetchone()["output"]


def test_an_inserted_result_is_stored_once_and_still_read(data):  # noqa: F811
    rt, sid = data
    s = rt.store
    turn_id = _run_call(s, sid, "c1", "the needle output")
    assert _stored_output(s, turn_id, "c1") is None  # the tool message is the only copy
    [row] = s.tools_for_turn(turn_id)
    assert row["state"] == "inserted" and row["output"] == "the needle output"


def test_a_finished_result_keeps_its_output_until_the_message_holds_it(data):  # noqa: F811
    rt, sid = data
    s = rt.store
    turn = s.start_turn(sid)
    call = ToolCall("c2", "bash", "{}")
    s.mark_tool_started(turn["id"], sid, call)
    s.mark_tool_finished(turn["id"], sid, call, ToolResult("c2", "durable before the message"))
    assert _stored_output(s, turn["id"], "c2") == "durable before the message"  # crash recovery restores it


@pytest.mark.parametrize("message_output", ["same", "different"])
def test_old_duplicates_are_cleared_only_when_equal(data, message_output):  # noqa: F811
    rt, sid = data
    s = rt.store
    turn_id = _run_call(s, sid, "c3", "same")
    with s.db:  # an old row, written before outputs were stored once
        s.db.execute("update turn_tool set output = ? where turn_id = ?",
                     ("same" if message_output == "same" else "an older copy", turn_id))
    assert s.dedupe_tool_outputs(limit=10) == (1 if message_output == "same" else 0)
    expected = None if message_output == "same" else "an older copy"
    assert _stored_output(s, turn_id, "c3") == expected
    assert s.dedupe_tool_outputs(limit=10) == 0  # the cursor moved past it


def test_the_inspector_finds_a_turn_by_its_tool_output(data):  # noqa: F811
    rt, sid = data
    s = rt.store
    turn_id = _run_call(s, sid, "c4", "a distinctive haystack")
    _run_call(s, sid, "c5", "something else")
    records = inspect(s, sid, view="Steps", q="distinctive")["records"]
    assert [r["id"] for r in records] == [turn_id]
