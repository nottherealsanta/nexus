from nexus.llmhub.types import Done, PartDone, Request, Text, ToolCall, ToolResult
from nexus.loop import Agent, ToolEnd, TurnEnd


class Scripted:
    """A provider that replays one scripted reply per request and records requests."""

    name = "scripted"

    def __init__(self, replies):
        self.replies = list(replies)
        self.requests: list[Request] = []

    async def stream(self, req):
        self.requests.append(req)
        parts = self.replies.pop(0)
        for part in parts:
            yield PartDone(part)
        yield Done("tool_calls" if any(isinstance(p, ToolCall) for p in parts) else "end_turn")


async def test_loop_runs_tools_until_the_model_stops(tmp_path):
    provider = Scripted([
        [ToolCall("c1", "write", '{"path": "x.txt", "content": "hi"}')],
        [Text("done")],
    ])
    agent = Agent(provider, model="m", workspace=tmp_path)
    events = [e async for e in agent.turn("make x.txt")]

    assert (tmp_path / "x.txt").read_text() == "hi"
    ends = [e for e in events if isinstance(e, ToolEnd)]
    assert ends[0].result == ToolResult("c1", "created x.txt (1 lines, 2 bytes)")
    assert events[-1] == TurnEnd("end_turn", 2)
    # The second request carries the call and its result.
    assert [m.role for m in provider.requests[1].messages] == ["user", "assistant", "tool"]


async def test_declined_and_unknown_tools_are_errors(tmp_path):
    async def deny(call, args):
        return False

    provider = Scripted([[ToolCall("c1", "bash", '{"command": "rm -rf /"}'), ToolCall("c2", "nope", "{}")], [Text("ok")]])
    agent = Agent(provider, model="m", workspace=tmp_path, approve=deny)
    events = [e async for e in agent.turn("go")]
    results = [e.result for e in events if isinstance(e, ToolEnd)]
    assert all(r.is_error for r in results)
    assert "declined" in results[0].output and "unknown tool" in results[1].output


async def test_structured_notice_metadata_rides_with_the_exact_model_text(tmp_path):
    from nexus.loop import MessageAdded, Notice

    provider = Scripted([[ToolCall("c1", "write", '{"path": "a.txt", "content": "a"}')], [Text("done")]])
    meta = {"kind": "subagent", "state": "finished", "session_id": "ses_child"}
    inbox = ["[Nexus notice: plain]", Notice("[Notification: sub agent finished]\nSub agent ses_child finished.",
                                            meta)]
    def take():
        items, inbox[:] = list(inbox), []
        return items

    agent = Agent(provider, model="m", workspace=tmp_path, inbox=take)
    events = [e async for e in agent.turn("go")]
    [notice] = [e for e in events if isinstance(e, MessageAdded) and e.notices]
    assert [p.text for p in notice.message.parts if isinstance(p, Text)] == [
        "[Nexus notice: plain]", "[Notification: sub agent finished]\nSub agent ses_child finished."]
    assert notice.notices == (meta,)
    # The metadata is client-facing and never appears in the provider request.
    assert meta["kind"] not in str(provider.requests[0].messages)


async def test_step_limit_disables_tools_and_asks_for_a_summary(tmp_path):
    provider = Scripted([
        [ToolCall("c1", "write", '{"path": "a.txt", "content": "a"}')],
        [Text("limit reached; a.txt is written, nothing else is left")],
    ])
    agent = Agent(provider, model="m", workspace=tmp_path, max_steps=2)
    events = [e async for e in agent.turn("go")]
    final = provider.requests[1].messages[-1]
    assert final.role == "user" and "step limit" in final.parts[0].text and "text only" in final.parts[0].text
    assert "step limit" not in str(provider.requests[0].messages)
    assert events[-1] == TurnEnd("max_steps", 2)


async def test_step_budget_notice_is_visible_once_and_tools_still_run(tmp_path):
    from nexus.loop import STEP_BUDGET_NOTICE, MessageAdded

    provider = Scripted([
        [ToolCall(f"c{i}", "write", f'{{"path": "step{i}.txt", "content": "ok"}}')]
        for i in range(9)
    ] + [[Text("done")]])
    agent = Agent(provider, model="m", workspace=tmp_path, max_steps=10)
    events = [e async for e in agent.turn("go")]
    notices = [e for e in events if isinstance(e, MessageAdded) and Text(STEP_BUDGET_NOTICE) in e.message.parts]
    assert len(notices) == 1
    assert STEP_BUDGET_NOTICE not in str(provider.requests[6].messages)
    assert STEP_BUDGET_NOTICE in str(provider.requests[7].messages)
    assert (tmp_path / "step8.txt").read_text() == "ok"
    assert events[-1] == TurnEnd("max_steps", 10)


async def test_a_tool_call_after_the_step_limit_is_refused_and_not_run(tmp_path):
    provider = Scripted([
        [ToolCall("c1", "write", '{"path": "a.txt", "content": "a"}')],
        [ToolCall("c2", "write", '{"path": "b.txt", "content": "b"}')],
    ])
    agent = Agent(provider, model="m", workspace=tmp_path, max_steps=2)
    events = [e async for e in agent.turn("go")]
    results = [e.result for e in events if isinstance(e, ToolEnd)]
    assert not (tmp_path / "b.txt").exists() and results[-1].is_error and "step limit" in results[-1].output
    assert events[-1] == TurnEnd("max_steps", 2)


async def test_edit_patch_and_write_need_no_prior_read(tmp_path):
    (tmp_path / "f.txt").write_text("one\ntwo\n")
    provider = Scripted([
        [ToolCall("e", "edit", '{"path": "f.txt", "old_string": "one", "new_string": "1"}')],
        [ToolCall("e2", "edit", '{"path": "f.txt", "old_string": "two", "new_string": "2"}')],
        [ToolCall("p", "patch", '{"patch": "*** Begin Patch\\n*** Update File: f.txt\\n@@\\n-1\\n+uno\\n*** End Patch"}')],
        [ToolCall("w", "write", '{"path": "f.txt", "content": "done\\n"}')],
        [Text("ok")],
    ])
    agent = Agent(provider, model="m", workspace=tmp_path)
    events = [e async for e in agent.turn("go")]
    assert not any(e.result.is_error for e in events if isinstance(e, ToolEnd))
    assert (tmp_path / "f.txt").read_text() == "done\n"


async def test_tool_budget_notice_is_visible_once_per_turn_and_tools_still_run(tmp_path):
    from nexus.loop import TOOL_BUDGET_NOTICE, MessageAdded

    calls = lambda prefix, n: [[ToolCall(f"{prefix}{i}", "write",
                                         f'{{"path": "{prefix}{i}.txt", "content": "ok"}}')] for i in range(n)]
    provider = Scripted(calls("a", 9) + [[Text("done")]] + calls("b", 9) + [[Text("done again")]])
    agent = Agent(provider, model="m", workspace=tmp_path, max_tool_calls=10, max_steps=200)

    first = [e async for e in agent.turn("go")]
    notices = [e for e in first if isinstance(e, MessageAdded) and Text(TOOL_BUDGET_NOTICE) in e.message.parts]
    assert len(notices) == 1
    # max_tool_calls=10: the notice arrives with the request after 8 calls, before exhaustion at 10.
    assert TOOL_BUDGET_NOTICE not in str(provider.requests[7].messages)
    assert str(provider.requests[8].messages).count(TOOL_BUDGET_NOTICE) == 1
    assert str(provider.requests[9].messages).count(TOOL_BUDGET_NOTICE) == 1
    assert (tmp_path / "a8.txt").read_text() == "ok"

    # The per-turn counter resets, so the next turn gets its own one-time notice.
    second = [e async for e in agent.turn("again")]
    notices = [e for e in second if isinstance(e, MessageAdded) and Text(TOOL_BUDGET_NOTICE) in e.message.parts]
    assert len(notices) == 1
    assert (tmp_path / "b8.txt").read_text() == "ok"


async def test_no_tool_budget_notice_without_a_call_budget(tmp_path):
    from nexus.loop import TOOL_BUDGET_NOTICE

    provider = Scripted([
        [ToolCall("a0", "write", '{"path": "a0.txt", "content": "ok"}')],
        [ToolCall("a1", "write", '{"path": "a1.txt", "content": "ok"}')],
        [Text("done")],
    ])
    agent = Agent(provider, model="m", workspace=tmp_path)
    [e async for e in agent.turn("go")]
    assert all(TOOL_BUDGET_NOTICE not in str(req.messages) for req in provider.requests)


async def test_sibling_child_launches_start_together_and_each_waits_for_its_own_answer(tmp_path):
    import asyncio

    from nexus.llmhub.types import ToolSpec
    from nexus.tools import DEFAULT_TOOLS, Tool

    started: list[str] = []
    gate = asyncio.Event()

    async def run(args, ctx):
        started.append(args["name"])
        if len(started) == 2:
            gate.set()
        await asyncio.wait_for(gate.wait(), 2)  # a serial loop never gets the second launch started
        return f"answer {args['name']}"

    spec = ToolSpec("session", "launch", {"type": "object", "properties": {}})
    provider = Scripted([
        [ToolCall("c1", "session", '{"name": "a"}'), ToolCall("c2", "write", '{"path": "x.txt", "content": "hi"}'),
         ToolCall("c3", "session", '{"name": "b"}')],
        [Text("done")],
    ])
    agent = Agent(provider, model="m", workspace=tmp_path, tools=(*DEFAULT_TOOLS, Tool(spec, run)))
    events = [e async for e in agent.turn("go")]

    assert sorted(started) == ["a", "b"]
    assert (tmp_path / "x.txt").read_text() == "hi"
    outputs = [r.output for r in provider.requests[1].messages[-1].parts]
    assert outputs[0] == "answer a" and outputs[1].startswith("created x.txt") and outputs[2] == "answer b"
    assert [e.call.id for e in events if isinstance(e, ToolEnd)].count("c1") == 1


async def test_child_launches_that_finish_during_an_earlier_tool_run_once(tmp_path):
    import asyncio

    from nexus.llmhub.types import ToolSpec
    from nexus.loop import ToolStart
    from nexus.tools import Tool

    launched: list[str] = []

    async def launch(args, ctx):
        launched.append(args["name"])
        return f"started {args['name']}"

    async def slow(args, ctx):
        await asyncio.sleep(0.05)  # both launches settle while this call, first in the message, still runs
        return "slow done"

    schema = {"type": "object", "properties": {}}
    provider = Scripted([
        [ToolCall("c1", "slow", "{}"), ToolCall("c2", "session", '{"name": "a"}'),
         ToolCall("c3", "session", '{"name": "b"}')],
        [Text("done")],
    ])
    agent = Agent(provider, model="m", workspace=tmp_path,
                  tools=(Tool(ToolSpec("slow", "wait", schema), slow), Tool(ToolSpec("session", "launch", schema), launch)))
    events = [e async for e in agent.turn("go")]

    assert sorted(launched) == ["a", "b"]
    assert [r.output for r in provider.requests[1].messages[-1].parts] == ["slow done", "started a", "started b"]
    for kind in (ToolStart, ToolEnd):
        assert sorted(e.call.id for e in events if isinstance(e, kind)) == ["c1", "c2", "c3"]
