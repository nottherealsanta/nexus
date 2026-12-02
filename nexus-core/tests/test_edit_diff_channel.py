"""The UI-only diff of a line-range edit: stored with the call, never sent to the model."""
from __future__ import annotations

import json

from test_native_inspector import data  # noqa: F401 - the shared inspector fixture

from nexus.codec import message_from_json, message_to_json, to_json
from nexus.llmhub.anthropic_schema import normalize_tool_schema
from nexus.llmhub.chat import build_body, flatten_root_combinators
from nexus.llmhub.types import Message, Request, Text, ToolCall, ToolResult
from nexus.loop import ToolEnd
from nexus.tools.edit import TOOL as EDIT

DIFF = "--- a/f.txt\n+++ b/f.txt\n@@ -1 +1 @@\n-SECRET-OLD-LINE\n+new"


def test_the_diff_survives_the_message_codec_and_the_store(data):  # noqa: F811
    rt, sid = data
    s = rt.store
    result = ToolResult("c1", "edited f.txt (line 1 → 1 line; version now abcdef)", diff=DIFF)
    assert message_from_json(json.loads(json.dumps(message_to_json(Message("tool", (result,)))))).parts[0].diff == DIFF
    turn = s.start_turn(sid)
    call = ToolCall("c1", "edit", "{}")
    s.save_assistant_message(sid, Message("assistant", (Text("x"), call)), turn_id=turn["id"])
    s.mark_tool_started(turn["id"], sid, call)
    s.mark_tool_finished(turn["id"], sid, call, result)
    [row] = s.tools_for_turn(turn["id"])
    assert row["diff"] == DIFF  # durable before the tool message exists (crash recovery)
    s.save_tool_message(sid, Message("tool", (result,)), turn_id=turn["id"])
    [row] = s.tools_for_turn(turn["id"])
    assert row["state"] == "inserted" and row["diff"] == DIFF
    stored = [m for m in s.messages(sid) if m.message.role == "tool"][-1]
    assert stored.message.parts[0].diff == DIFF


def test_recovery_restores_the_diff_of_a_finished_call():
    from nexus.recovery import classify_call

    row = {"state": "finished", "output": "ok", "is_error": 0, "media": [], "diff": DIFF}
    _, result = classify_call(ToolCall("c1", "edit", "{}"), row, {}, {}, {})
    assert result.diff == DIFF


def test_the_diff_never_reaches_a_provider_request():
    result = ToolResult("c1", "edited f.txt (line 1 → 1 line; version now abcdef)", diff=DIFF)
    req = Request("m", "", messages=(Message("user", (Text("go"),)),
                                 Message("assistant", (ToolCall("c1", "edit", "{}"),)),
                                 Message("tool", (result,))))
    assert "SECRET-OLD-LINE" not in json.dumps(build_body(req, origin="test"))


async def test_the_loop_attaches_the_diff_and_the_next_request_omits_it(tmp_path):
    from test_loop import Scripted

    from nexus.loop import Agent

    (tmp_path / "f.txt").write_text("SECRET-OLD-LINE\n")
    from nexus.tools.read import file_version

    version = file_version((tmp_path / "f.txt").read_bytes())
    args = json.dumps({"path": "f.txt", "version": version, "lines": [{"start": 1, "end": 1, "text": "new"}]})
    provider = Scripted([[ToolCall("c1", "edit", args)], [Text("done")]])
    events = [e async for e in Agent(provider, model="m", workspace=tmp_path).turn("go")]
    [end] = [e for e in events if isinstance(e, ToolEnd)]
    assert end.result.diff and "-SECRET-OLD-LINE" in end.result.diff and "+new" in end.result.diff
    assert "SECRET-OLD-LINE" not in end.result.output
    assert "SECRET-OLD-LINE" not in json.dumps(build_body(provider.requests[1], origin="test"))
    assert (tmp_path / "f.txt").read_text() == "new\n"
    assert json.loads(json.dumps(to_json(end)))["result"]["diff"] == end.result.diff


def test_the_three_branch_schema_is_folded_for_claude_and_chat_completions():
    schema = EDIT.spec.parameters
    branches = [{"required": ["old_string", "new_string"]}, {"required": ["edits"]}, {"required": ["version", "lines"]}]
    assert schema["anyOf"] == branches
    for folded in (normalize_tool_schema(schema), flatten_root_combinators(schema)):
        assert "anyOf" not in folded and folded["required"] == ["path"]
        assert {"version", "lines", "edits", "old_string"} <= set(folded["properties"])
        assert json.dumps(branches[2], separators=(",", ":")) in folded["description"]
    assert "anyOf" in schema  # the stored definition is untouched
