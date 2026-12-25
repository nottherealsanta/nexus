import asyncio
import json
import os
import time

import httpx
import pytest
from conftest import remembering
from waiting import until

from nexus import runtime as runtime_module
from nexus.bus import Bus
from nexus.llmhub.types import Done, Message, PartDone, ProviderError, Text, TextDelta, ToolCall, ToolResult, Usage
from nexus.server import build_app, make_runtime
from nexus.store import Store

TOKEN = "t0ken"


class Scripted:
    """Replays scripted replies; `gate` (if set) must open before each reply."""

    name = "scripted"

    def __init__(self, replies, gate=None):
        self.replies = list(replies)
        self.gate = gate
        self.requests = []

    def body(self, req):
        return {"tools": [t.name for t in req.tools]}

    async def stream(self, req):
        self.requests.append(req)
        if self.gate is not None:
            await self.gate.wait()
        parts = self.replies.pop(0)
        for part in parts:
            yield PartDone(part)
        yield Done("tool_calls" if any(isinstance(p, ToolCall) for p in parts) else "end_turn")


class DeltaScripted(Scripted):
    """Scripted replies with live text deltas too, so one-shot handoff requests see text."""

    async def stream(self, req):
        self.requests.append(req)
        if self.gate is not None:
            await self.gate.wait()
        parts = self.replies.pop(0)
        for part in parts:
            if isinstance(part, Text):
                yield TextDelta(part.text)
            yield PartDone(part)
        yield Done("tool_calls" if any(isinstance(p, ToolCall) for p in parts) else "end_turn")


class StepGated(Scripted):
    """Scripted replies where chosen steps wait on their own gate before answering."""

    def __init__(self, replies, gates=None):
        super().__init__(replies)
        self.step_gates = list(gates or [])

    async def stream(self, req):
        self.requests.append(req)
        gate = self.step_gates.pop(0) if self.step_gates else None
        if gate is not None:
            await gate.wait()
        parts = self.replies.pop(0)
        for part in parts:
            yield PartDone(part)
        yield Done("tool_calls" if any(isinstance(p, ToolCall) for p in parts) else "end_turn")



class UsageScripted(Scripted):
    """Scripted replies with per-request input token usage, for automatic handoff tests."""

    def __init__(self, replies, usages=None, gate=None):
        super().__init__(replies, gate)
        self.usages = list(usages or [])

    async def stream(self, req):
        self.requests.append(req)
        if self.gate is not None:
            await self.gate.wait()
        parts = self.replies.pop(0)
        for part in parts:
            if isinstance(part, Text):
                yield TextDelta(part.text)
            yield PartDone(part)
        tokens = self.usages.pop(0) if self.usages else None
        if tokens is not None:
            yield Usage(input_tokens=tokens, output_tokens=5)
        yield Done("tool_calls" if any(isinstance(p, ToolCall) for p in parts) else "end_turn")


def _call(call_id, **args):
    return ToolCall(call_id, "session", json.dumps(args))


def _tool_call(call_id, name, **args):
    return ToolCall(call_id, name, json.dumps(args))


@pytest.fixture
def env(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    workspace = tmp_path / "proj"
    (workspace / ".agents" / "agents").mkdir(parents=True)
    # The child agent prefers its own model, so parent and child replies never interleave.
    (workspace / ".agents" / "agents" / "helper.md").write_text(
        "---\ndescription: Helps\nmodel: scripted/child\ncontrol: [session]\n---\nYou help.\n")
    providers = {"parent": Scripted([]), "child": Scripted([])}
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (providers[ref.partition("/")[2]], ref.partition("/")[2]))
    monkeypatch.setattr(runtime_module, "connected", lambda: ["codex"])
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/parent"))
    app = build_app(rt, token=TOKEN, url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test", headers={"authorization": f"Bearer {TOKEN}"})
    return rt, client, providers, workspace


async def _idle(rt, settle=0.15):
    # rt.turns is briefly empty between two queued turns and before a child's report wakes its parent, so it has to
    # stay empty for a moment.
    empty_since = None

    def settled():
        nonlocal empty_since
        if rt.turns:
            empty_since = None
            return False
        now = asyncio.get_running_loop().time()
        empty_since = now if empty_since is None else empty_since
        return now - empty_since >= settle

    await until(settled, "every turn to finish")


async def _texts(client, session_id):
    messages = (await client.get(f"/api/session/{session_id}/message")).json()
    return [(m["role"], p.get("text") or p.get("output")) for m in messages for p in m["parts"]]


def _assert_calls_answered(request):
    pending = set()
    for message in request.messages:
        if message.role == "assistant":
            assert not pending, f"tool calls without results before the next assistant message: {pending}"
            pending = {part.id for part in message.parts if isinstance(part, ToolCall)}
        elif message.role == "tool":
            pending -= {part.call_id for part in message.parts if isinstance(part, ToolResult)}
        else:
            assert not pending, f"tool calls without results before a {message.role} message: {pending}"
    assert not pending, f"tool calls without results at the end of the request: {pending}"


def _assert_no_user_continue(request):
    for message in request.messages:
        if message.role == "user":
            text = " ".join(part.text for part in message.parts if isinstance(part, Text))
            assert "continue" not in text.lower(), f"unexpected user continuation text: {text!r}"


def _request_texts(request):
    return [part.text for message in request.messages for part in message.parts if isinstance(part, Text)]


def _has_text(rt, session_id, text):
    return any(
        message.message.role == "assistant"
        and any(isinstance(part, Text) and part.text == text for part in message.message.parts)
        for message in rt.store.messages(session_id)
    )


async def test_share_kernel_gives_a_waited_child_the_parents_variables(env):
    rt, client, providers, workspace = env
    providers["parent"].replies = [
        [_tool_call("setup", "code", code="answer = 42")],
        [_call("c1", agent="helper", prompt="print answer", wait=True, share_kernel=True)],
        [_tool_call("check", "code", code="print(answer + 1)")],
        [Text("done")],
    ]
    providers["child"].replies = [
        [_tool_call("readvar", "code", code="print(answer)")],
        [Text("seen 42")],
        [_tool_call("again", "code", code="print(answer)")],
        [Text("second report")],
    ]
    parent = await _start_parent(client, workspace)
    try:
        await _prompt_and_wait(rt, client, parent["id"])
        [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
        assert child["id"] not in rt.kernels.main
        child_outputs = [text for role, text in await _texts(client, child["id"]) if role == "tool"]
        assert any("42" in text for text in child_outputs)

        providers["parent"].replies = [
            [_message("m1", session=child["id"], message="check again")],
            [Text("noted")],
        ]
        await _prompt_and_wait(rt, client, parent["id"], "follow up")
        assert rt.kernels.main[child["id"]] != rt.kernels.main[parent["id"]]
        child_outputs = [text for role, text in await _texts(client, child["id"]) if role == "tool"]
        assert any("NameError" in text for text in child_outputs)
    finally:
        await rt.kernels.shutdown()


async def test_share_kernel_refused_for_background_child(env):
    rt, client, providers, workspace = env
    providers["parent"].replies = [
        [_call("c1", agent="helper", prompt="x", wait=False, share_kernel=True)],
        [Text("done")],
    ]
    parent = await _start_parent(client, workspace)
    await _prompt_and_wait(rt, client, parent["id"])
    assert (await client.get(f"/api/session/{parent['id']}/children")).json() == []
    outputs = [text for role, text in await _texts(client, parent["id"]) if role == "tool"]
    assert any("share_kernel requires wait=true" in text for text in outputs)


async def test_share_kernel_refused_without_code_tool(env):
    rt, client, providers, workspace = env
    providers["parent"].replies = [
        [_call("c1", agent="helper", prompt="x", wait=True, share_kernel=True)],
        [Text("done")],
    ]
    parent = await _start_parent(client, workspace)
    await client.patch(f"/api/session/{parent['id']}", json={"disabled_tools": ["code"]})
    await _prompt_and_wait(rt, client, parent["id"])
    assert (await client.get(f"/api/session/{parent['id']}/children")).json() == []
    outputs = [text for role, text in await _texts(client, parent["id"]) if role == "tool"]
    assert any("has no `code` tool" in text for text in outputs)


async def test_blocking_child_answers_the_parent_tool_call(env):
    rt, client, providers, workspace = env
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="find the answer", title="Find it", wait=True)], [Text("parent done")]]
    providers["child"].replies = [[Text("42")]]
    parent = (await client.post("/api/session", json={"directory": str(workspace), "permission": "allow", "agent": "orchestrate"})).json()
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)

    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    assert (child["parent_id"], child["parent_call_id"], child["launched_by"], child["agent"], child["title"]) == (
        parent["id"], "c1", "agent", "helper", "Find it")
    assert (child["directory"], child["permission"]) == (parent["directory"], "allow")
    tool_output = next(t for role, t in await _texts(client, parent["id"]) if role == "tool")
    assert tool_output.startswith(f"Sub agent {child['id']} (agent helper) finished.\n\n42")
    # A depth-1 child gets `session` when its agent lists it (and the messaging tools with it), never `automation`.
    assert [t.name for t in providers["child"].requests[0].tools] == ["read", "grep", "glob", "bash", "bash_output", "bash_kill", "edit", "patch", "write", "web_search", "web_fetch", "firecrawl", "ask", "code", "browser_exec", "browser_screenshot", "session", "change_session_directory", "worktree", "message_session", "list_session", "inspect_session", "escalate"]
    tree = (await client.get(f"/api/session/{child['id']}/tree")).json()
    assert tree["id"] == parent["id"] and [c["id"] for c in tree["children"]] == [child["id"]]


async def test_non_blocking_child_wakes_the_idle_parent(env):
    rt, client, providers, workspace = env
    gate = asyncio.Event()
    providers["child"] = Scripted([[Text("found it")]], gate=gate)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="look")], [Text("waiting")], [Text("thanks")]]
    parent = (await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns, "the parent turn to end")
    assert parent["id"] not in rt.turns and rt.turns  # the parent turn ended, but the child still runs
    assert (await client.get(f"/api/session/{parent['id']}")).json()["status"] == "busy"
    statuses = [e["data"] for e in rt.store.events(parent["id"], limit=5000) if e["type"] == "session.status"]
    assert statuses[-1]["status"] == "busy" and statuses[-1]["turn_finished"] is True
    assert all(s["status"] == "busy" for s in statuses)
    snapshot = (await client.get("/api/snapshot", params={"session": parent["id"]})).json()
    sessions = {s["id"]: s for s in snapshot["sessions"]}
    [child] = [s for s in sessions.values() if s["parent_id"] == parent["id"]]
    assert sessions[parent["id"]]["status"] == child["status"] == "busy"
    assert parent["id"] not in {turn["session_id"] for turn in snapshot["running"]}

    gate.set()
    await _idle(rt)
    assert (await client.get(f"/api/session/{parent['id']}")).json()["status"] == "idle"
    snapshot = (await client.get("/api/snapshot")).json()
    assert next(s for s in snapshot["sessions"] if s["id"] == parent["id"])["status"] == "idle"
    texts = await _texts(client, parent["id"])
    assert next(t for role, t in texts if role == "tool").startswith("Started sub agent")
    notice = [t for role, t in texts if role == "user" and t.startswith("[Notification: sub agent finished]")]
    assert notice and notice[0].endswith("found it")
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    message = next(m for m in (await client.get(f"/api/session/{parent['id']}/message")).json()
                   if m["role"] == "user" and m["parts"][0]["text"].startswith("[Notification: sub agent finished]"))
    [meta] = message["notices"]
    assert (meta["kind"], meta["state"], meta["session_id"], meta["agent"]) == (
        "subagent", "finished", child["id"], "helper")
    assert meta["title"] == child["title"] and meta["model"] == "scripted/child"
    assert meta["duration"] >= 0
    assert message["parts"][0]["text"] == ("[Notification: sub agent finished]\n"
                                           f"Sub agent {child['id']} (agent helper) finished.\n\nfound it")
    assert texts[-1] == ("assistant", "thanks")


async def test_default_launches_entire_batch_before_any_child_finishes(env):
    rt, client, providers, workspace = env
    gate = asyncio.Event()
    providers["child"] = Scripted([[Text("one")], [Text("two")]], gate=gate)
    providers["parent"].replies = [
        [_call("c1", agent="helper", prompt="one"), _call("c2", agent="helper", prompt="two")],
        [Text("launched both")], [Text("noted")], [Text("done")],
    ]
    parent = await _start_parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    try:
        await until(lambda: len(providers["child"].requests) == 2, "both children to start")
        await until(lambda: parent["id"] not in rt.turns, "the parent turn to end")
        assert len(rt.turns) == 2
        spec = next(t for t in providers["parent"].requests[0].tools if t.name == "session")
        assert spec.parameters["properties"]["wait"]["default"] is False
        starts = [t for role, t in await _texts(client, parent["id"]) if role == "tool"]
        assert len(starts) == 2 and all(t.startswith("Started sub agent ") for t in starts)
    finally:
        gate.set()
        await _idle(rt)


async def test_interrupting_the_parent_stops_a_waiting_child(env):
    rt, client, providers, workspace = env
    providers["child"] = Scripted([[Text("never")]], gate=asyncio.Event())
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="slow", wait=True)]]
    parent = (await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: len(rt.turns) == 2, "the parent and child turns")
    assert len(rt.turns) == 2
    await client.post(f"/api/session/{parent['id']}/interrupt")
    await _idle(rt)
    tool_output = next(t for role, t in await _texts(client, parent["id"]) if role == "tool")
    assert "interrupted" in tool_output


async def _two_turns(rt):
    await until(lambda: len(rt.turns) == 2, "the parent and child turns")


async def test_parent_interrupt_lands_before_a_queued_steer(env):
    rt, client, providers, workspace = env
    providers["child"] = Scripted([[Text("never")]], gate=asyncio.Event())
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="slow", wait=True)], [Text("should not run")]]
    parent = (await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _two_turns(rt)
    steered = await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "new idea", "mode": "steer"})
    assert steered.status_code == 202
    await client.post(f"/api/session/{parent['id']}/interrupt")
    await _idle(rt)

    # The interrupt stops the parent where it was: no steer is taken in and no further request goes out.
    assert len(providers["parent"].requests) == 1
    texts = await _texts(client, parent["id"])
    assert [role for role, _ in texts] == ["user", "assistant", "tool"]
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    tool_output = texts[-1][1]
    assert tool_output.startswith(f"interrupted by the user while sub agent {child['id']} (agent helper) was working")
    assert f"`message_session` (session {child['id']})" in tool_output
    events = [e["type"] for e in rt.store.events(parent["id"], limit=5000)]
    assert "input.delivered" not in events
    assert events.index("session.error") > max(i for i, t in enumerate(events) if t == "message.added")


async def test_interrupted_child_report_points_at_message_session(env):
    rt, client, providers, workspace = env
    providers["child"] = Scripted([[Text("never")]], gate=asyncio.Event())
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="slow", wait=True)], [Text("noted")]]
    parent = (await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _two_turns(rt)
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    await client.post(f"/api/session/{child['id']}/interrupt")
    await _idle(rt)

    tool_output = next(t for role, t in await _texts(client, parent["id"]) if role == "tool")
    assert tool_output.startswith(f"Sub agent {child['id']} (agent helper) was interrupted by the user. It is idle "
                                  "and keeps its conversation.")
    assert f"`message_session` (session {child['id']})" in tool_output
    assert (await _texts(client, parent["id"]))[-1] == ("assistant", "noted")


def test_child_model_pool_is_chosen_once_and_explicit_model_wins(env, monkeypatch):
    from nexus.config import ConfigFile

    rt, _, _, workspace = env
    config = ConfigFile()
    config.patch(config.read()["revision"], {"agents.models": {"helper": ["codex/parent", "codex/child"]}}, [])
    seen = []
    monkeypatch.setattr(runtime_module.secrets, "choice", lambda pool: seen.append(list(pool)) or pool[-1])
    project = rt.open_project(str(workspace))
    parent = rt.create_session(project, title=None, model=None, permission=None)
    child = rt.create_session(project, title=None, model=None, permission=None, agent="helper", parent=parent)
    assert seen == [["codex/parent", "codex/child"]]
    assert child.model == "codex/child"
    assert rt.session_json(rt.session(child.id))["model"] == "codex/child"
    explicit = rt.create_session(project, title=None, model="codex/parent", permission=None, agent="helper", parent=parent)
    assert explicit.model == "codex/parent" and len(seen) == 1
    assert parent.model == "scripted/parent"  # a root session stores the model it starts with


def test_child_model_pool_skips_disconnected_providers_visibly(env, monkeypatch):
    from nexus.config import ConfigFile

    rt, _, _, workspace = env
    config = ConfigFile()
    config.patch(config.read()["revision"], {"agents.models": {"helper": ["groq/off", "codex/child"]},
                                               "agents.fallbacks": {"helper": ["nvidia/off", "codex/parent"]}}, [])
    seen = []
    monkeypatch.setattr(runtime_module.secrets, "choice", lambda pool: seen.append(list(pool)) or pool[0])
    project = rt.open_project(str(workspace))
    parent = rt.create_session(project, title=None, model=None, permission=None)
    child = rt.create_session(project, title=None, model=None, permission=None, agent="helper", parent=parent)
    assert seen == [["codex/child"]] and child.model == "codex/child"
    summary = rt.session_json(rt.session(child.id))["snapshot"]
    assert summary["model_pick"] == {"pool": ["groq/off", "codex/child"], "eligible": ["codex/child"],
                                     "chosen": "codex/child", "skipped": ["groq/off"]}
    assert summary["model_fallbacks"] == {"primary": "codex/child", "models": ["codex/parent"], "skipped": ["nvidia/off"]}


def test_child_pool_with_no_connected_provider_uses_the_agent_model(env):
    from nexus.config import ConfigFile

    rt, _, _, workspace = env
    config = ConfigFile()
    config.patch(config.read()["revision"], {"agents.models": {"helper": ["groq/off"]}}, [])
    project = rt.open_project(str(workspace))
    parent = rt.create_session(project, title=None, model=None, permission=None)
    child = rt.create_session(project, title=None, model=None, permission=None, agent="helper", parent=parent)
    assert child.model == ""
    data = rt.session_json(rt.session(child.id))
    assert (data["model"], data["model_source"]) == ("scripted/child", "agent")
    pick = data["snapshot"]["model_pick"]
    assert pick["chosen"] is None and pick["skipped"] == ["groq/off"] and "agent file" in pick["note"]


async def test_agent_list_reports_subagent_models(env):
    from nexus.config import ConfigFile

    _, client, _, workspace = env
    config = ConfigFile()
    config.patch(config.read()["revision"], {"agents.models": {"helper": ["codex/child"]}}, [])
    agents = (await client.get("/api/agent", params={"directory": str(workspace)})).json()["agents"]
    by_name = {a["name"]: a for a in agents}
    assert by_name["helper"]["subagent"] == {"pool": ["codex/child"], "fallbacks": [], "efforts": {},
                                             "effective": {"model": "scripted/child", "source": "agent"}}
    assert by_name["quick"]["subagent"]["effective"] == {"model": "", "source": "parent"}
    assert "subagent" not in by_name["orchestrate"]
    # Only an agent that starts sessions lists the delegates clients warn about while they have no model.
    assert by_name["orchestrate"]["delegates"] == by_name["helper"]["delegates"] == ["scout", "quick", "build"]
    assert by_name["build"]["delegates"] == ["quick", "scout"] and "delegates" not in by_name["quick"]


def test_failure_advice_reads_real_provider_bodies():
    from nexus.runtime import failure_advice

    def advice(status, body):
        return failure_advice({"kind": "provider", "message": "x: HTTP", "status": status, "body": body})

    # Bodies as recorded in turn errors, 2026-11-09..12.
    reason, hint = advice(400, '{"error":{"message":"The requested model is not supported.","code":"model_not_supported",'
                               '"param":"model","type":"invalid_request_error"}}\n')
    assert reason == " (model_not_supported: The requested model is not supported.)"
    assert "will most likely fail the same way" in hint
    assert advice(402, '{"error":"Grok Build usage balance exhausted"}')[0] == " (Grok Build usage balance exhausted)"
    assert advice(413, "Request Entity Too Large\n")[0] == " (Request Entity Too Large)"
    reason, hint = advice(429, '{"error":{"type":"usage_limit_reached","message":"The usage limit has been reached"}}')
    assert reason == " (usage_limit_reached: The usage limit has been reached)" and "limit resets" in hint
    assert advice(500, "")[1] == "" and advice(None, "x") == ("", "")
    assert failure_advice({"kind": "interrupted", "message": "interrupted by the user"}) == ("", "")


async def test_failed_child_report_names_the_provider_reason(env):
    from nexus.llmhub.types import ProviderError

    rt, _, providers, workspace = env

    class Rejecting(Scripted):
        async def stream(self, req):
            raise ProviderError("copilot: HTTP 400", status=400, phase="response",
                                body='{"error":{"message":"The requested model is not supported.","code":"model_not_supported"}}')
            yield  # pragma: no cover

    providers["child"] = Rejecting([])
    project = rt.open_project(str(workspace))
    parent = rt.create_session(project, title=None, model=None, permission=None)
    child = rt.create_session(project, title=None, model=None, permission=None, agent="helper", parent=parent)
    rt.prompt(child.id, "go")
    await _idle(rt)
    report = rt._child_report(child.id)
    assert report.startswith(f"Sub agent {child.id} (agent helper) failed: copilot: HTTP 400 "
                             "(model_not_supported: The requested model is not supported.). The provider rejected")
    assert rt.errors[child.id] == "copilot: HTTP 400"  # what clients show is unchanged


async def test_a_removed_account_is_skipped_as_a_fallback(env, monkeypatch):
    from nexus.config import ConfigFile
    from nexus.llmhub import accounts
    from nexus.llmhub.types import ProviderError

    rt, _, providers, workspace = env
    extra = accounts.activate(accounts.create("codex").id).id
    monkeypatch.setattr(runtime_module, "connected", lambda: ["codex", extra])
    config = ConfigFile()
    config.patch(config.read()["revision"], {"agents.models": {"helper": ["codex/child"]},
                                             "agents.fallbacks": {"helper": [f"{extra}/off", "codex/parent"]}}, [])

    class Failing(Scripted):
        async def stream(self, req):
            raise ProviderError("unavailable", status=400, phase="response")
            yield

    providers.update(child=Failing([]), off=Scripted([]), parent=Scripted([[Text("fallback answer")]]))
    project = rt.open_project(str(workspace))
    parent = rt.create_session(project, title=None, model=None, permission=None)
    child = rt.create_session(project, title=None, model=None, permission=None, agent="helper", parent=parent)
    assert rt.snapshot_for(child)["model_fallbacks"]["models"] == [f"{extra}/off", "codex/parent"]
    accounts.remove(extra)
    turn_id = rt.prompt(child.id, "go")["turn_id"]
    await _idle(rt)
    assert [r["model"] for r in rt.store.requests_for_turn(turn_id)] == ["codex/child", "codex/parent"]


async def test_child_fallback_is_recorded_and_partial_output_is_not_retried(env):
    from nexus.config import ConfigFile
    from nexus.llmhub.types import ProviderError, TextDelta

    rt, client, providers, workspace = env
    config = ConfigFile()
    config.patch(config.read()["revision"], {"agents.models": {"helper": ["codex/child"]},
                                               "agents.fallbacks": {"helper": ["codex/parent"]}}, [])

    class Failing(Scripted):
        def __init__(self, partial):
            super().__init__([])
            self.partial = partial

        async def stream(self, req):
            if self.partial:
                yield TextDelta("partial")
            raise ProviderError("unavailable", status=400, phase="response")

    providers["child"] = Failing(False)
    providers["parent"] = Scripted([[Text("fallback answer")]])
    project = rt.open_project(str(workspace))
    parent = rt.create_session(project, title=None, model=None, permission=None)
    child = rt.create_session(project, title=None, model=None, permission=None, agent="helper", parent=parent)
    assert rt.snapshot_for(child)["model_fallbacks"]["models"] == ["codex/parent"]
    turn_id = rt.prompt(child.id, "go")["turn_id"]
    await _idle(rt)
    requests = rt.store.requests_for_turn(turn_id)
    assert [(r["model"], r["status"]) for r in requests] == [("codex/child", "failed"), ("codex/parent", "completed")]
    assert rt.session(child.id).model == "codex/child"  # the fallback lasted that turn only (D6)
    messages = await _texts(client, child.id)
    assert any("model fallback" in text for _, text in messages if text)
    assert messages[-1] == ("assistant", "fallback answer")
    assert any("model fallback" in part.text for msg in providers["parent"].requests[0].messages for part in msg.parts if isinstance(part, Text))

    providers["child"] = Failing(True)
    child2 = rt.create_session(project, title=None, model=None, permission=None, agent="helper", parent=parent)
    rt.prompt(child2.id, "go")
    await _idle(rt)
    assert rt.session(child2.id).model == "codex/child"
    assert len(providers["parent"].requests) == 1


async def test_events_for_a_session_include_its_children(env):
    rt, _, _, workspace = env
    project = rt.open_project(str(workspace))
    parent = rt.create_session(project, title=None, model=None, permission=None)
    child = rt.create_session(project, title=None, model=None, permission=None, parent=parent)
    other = rt.create_session(project, title=None, model=None, permission=None)
    assert rt.in_tree(child.id, parent.id) and rt.in_tree(parent.id, parent.id)
    assert not rt.in_tree(other.id, parent.id) and not rt.in_tree(parent.id, child.id)


async def test_only_orchestrate_offers_the_tool_and_only_child_agents_are_listed(env):
    rt, client, _, workspace = env
    build = (await client.post("/api/session", json={"directory": str(workspace)})).json()
    tools = (await client.get(f"/api/session/{build['id']}/context")).json()["tools"]
    assert "session" in tools and "fork" in tools
    orchestrate = rt.session((await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()["id"])
    tool = rt._session_tool(orchestrate)
    assert tool.spec.parameters["properties"]["agent"]["enum"] == ["build", "quick", "scout", "helper"]
    # Root sessions may only run primary/all agents; children only subagent/all.
    assert (await client.post("/api/session", json={"directory": str(workspace), "agent": "scout"})).status_code == 400
    bad_child = await client.post("/api/session", json={"parent": orchestrate.id, "agent": "orchestrate"})
    assert bad_child.status_code == 400 and "cannot run as a sub agent" in bad_child.json()["error"]
    assert (await client.post(f"/api/session/{build['id']}/agent", json={"agent": "quick"})).status_code == 400


async def test_dynamic_child_guidance_and_default_root(env):
    rt, client, _, workspace = env
    (workspace / '.agents/agents/build.md').write_text('---\ndescription: Custom builder\nmode: subagent\n---\nBuild things.')
    parent = (await client.post('/api/session', json={'directory': str(workspace)})).json()
    assert parent['agent'] == 'orchestrate'
    assert 'build' not in [a.name for a in rt.agents(str(workspace)).allowed(child=False)]
    tool = rt._session_tool(rt.session(parent['id']))
    assert 'build' in tool.spec.parameters['properties']['agent']['enum']
    assert '`helper`: Helps' in tool.spec.description and '`build`: Custom builder' in tool.spec.description

    patched = (await client.patch(f"/api/session/{parent['id']}", json={'disabled_tools': ['session']})).json()
    assert 'session' not in patched['tools']
    # The starting prompt is frozen; the switch is forward guidance and a request-schema change instead.
    assert 'Agents:' not in rt._agent(rt.session(parent['id'])).instructions
    messages = (await client.get(f"/api/session/{parent['id']}/message")).json()
    notice = next(p['text'] for m in messages for p in m['parts'] if 'tool availability changed' in (p.get('text') or ''))
    assert '`session`' in notice and 'starting system prompt is frozen' in notice


async def test_children_inherit_disabled_tools(env):
    rt, client, providers, workspace = env
    parent = (await client.post('/api/session', json={
        'directory': str(workspace), 'agent': 'orchestrate', 'disabled_tools': ['bash', 'write']})).json()
    user_child = (await client.post('/api/session', json={'parent': parent['id'], 'agent': 'helper'})).json()
    assert user_child['disabled_tools'] == ['bash', 'write']
    providers['parent'].replies = [[_call('c1', agent='helper', prompt='help')], [Text('done')]]
    providers['child'].replies = [[Text('helped')]]
    await client.post(f"/api/session/{parent['id']}/prompt", json={'text': 'go'})
    await _idle(rt)
    children = (await client.get(f"/api/session/{parent['id']}/children")).json()
    assert len(children) == 2
    assert all(c['disabled_tools'] == ['bash', 'write'] for c in children)
    assert all('bash' not in c['tools'] and 'write' not in c['tools'] for c in children)


def _message(call_id, **args):
    return ToolCall(call_id, "message_session", json.dumps(args))


async def _start_parent(client, workspace):
    return (await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()


async def _prompt_and_wait(rt, client, session_id, text="go"):
    await client.post(f"/api/session/{session_id}/prompt", json={"text": text})
    await _idle(rt)


async def test_delegation_preserves_request_tool_prefix_across_steps_and_turns(env):
    rt, client, providers, workspace = env
    providers["parent"].replies = [
        [_call("c1", agent="helper", prompt="one", wait=True)], [_call("c2", agent="helper", prompt="two", wait=True)],
        [Text("done")], [Text("follow-up done")]]
    providers["child"].replies = [[Text("1")], [Text("2")]]
    parent = await _start_parent(client, workspace)
    assert "message_session" in parent["tools"]
    starting_snapshot = rt.snapshot_for(rt.session(parent["id"]))
    session_tool = rt._agent(rt.session(parent["id"])).tools["session"]
    assert "message_session" in session_tool.spec.description and "Launch a subagent" in session_tool.spec.description
    await _prompt_and_wait(rt, client, parent["id"])

    await _prompt_and_wait(rt, client, parent["id"], "follow up")

    requests = providers["parent"].requests
    assert len(requests) == 4
    assert "message_session" in [t.name for t in requests[0].tools]
    assert all(r.tools == requests[0].tools and r.instructions == requests[0].instructions for r in requests[1:])
    assert rt.snapshot_for(rt.session(parent["id"])) == starting_snapshot
    events = (await client.get(f"/api/session/{parent['id']}/event", params={"limit": 5000})).json()["events"]
    assert not any(e["type"] == "session.message_tool" for e in events)
    # Children never get it, and it can be switched off on its own.
    child = (await client.get(f"/api/session/{parent['id']}/children")).json()[0]
    assert "message_session" in child["tools"]  # helper grants `session`, so a depth-1 child has the set
    patched = (await client.patch(f"/api/session/{parent['id']}", json={"disabled_tools": ["message_session"]})).json()
    assert "message_session" not in patched["tools"] and "session" in patched["tools"]


async def test_delegation_does_not_rewrite_a_legacy_snapshot_without_messaging(env):
    rt, client, providers, workspace = env
    parent = await _start_parent(client, workspace)
    snapshot = rt.snapshot_for(rt.session(parent["id"]))
    snapshot["messaging"] = {"activated": False}
    snapshot["tools"].remove("message_session")
    del snapshot["tool_definitions"]["message_session"]
    del snapshot["tool_definitions"]["session"]["parameters"]["properties"]["wait"]["default"]
    rt.store.set_snapshot(parent["id"], snapshot)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="help")], [Text("done")]]
    providers["child"].replies = [[Text("helped")]]

    await _prompt_and_wait(rt, client, parent["id"])

    first, second = providers["parent"].requests
    output = next(t for role, t in await _texts(client, parent["id"]) if role == "tool")
    assert "finished.\n\nhelped" in output
    assert "message_session" not in [t.name for t in first.tools]
    assert first.tools == second.tools
    assert rt.snapshot_for(rt.session(parent["id"])) == snapshot


async def test_message_session_follows_up_an_idle_child_and_rejects_others(env):
    rt, client, providers, workspace = env
    parent = await _start_parent(client, workspace)
    stranger = await _start_parent(client, workspace)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="first")], [Text("first done")]]
    providers["child"].replies = [[Text("answer one")], [Text("answer two")]]
    await _prompt_and_wait(rt, client, parent["id"])
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()

    providers["parent"].replies = [
        [_message("m1", session="ses_nope", message="x"), _message("m2", session=stranger["id"], message="x"),
         _message("m3", session=child["id"], message="now the second thing")],
        [Text("waiting")], [Text("got it")]]
    await _prompt_and_wait(rt, client, parent["id"], "follow up")

    parent_texts = await _texts(client, parent["id"])
    tool_outputs = [t for role, t in parent_texts if role == "tool"][1:]
    assert tool_outputs[0].startswith("ses_nope is not a sub agent of this session")
    assert tool_outputs[1].startswith(f"{stranger['id']} is not a sub agent of this session")
    assert "was idle; started a new turn" in tool_outputs[2]
    assert any(role == "user" and t.startswith("[Notification: sub agent finished]") and t.endswith("answer two")
               for role, t in parent_texts)
    child_texts = await _texts(client, child["id"])
    assert ("user", "now the second thing") in child_texts and child_texts[-1] == ("assistant", "answer two")


async def test_list_session_lists_children_with_status(env):
    rt, client, providers, workspace = env
    gate = asyncio.Event()
    providers["child"] = Scripted([[Text("first")]], gate=gate)
    parent = await _start_parent(client, workspace)
    assert "list_session" in parent["tools"]
    assert rt._list_children(parent["id"]) == "No sub agents launched by this session."
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="work", wait=False, title="Worker")], [Text("started")]]
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns and rt.turns, "the parent turn to end with the child running")
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()

    listing = rt._list_children(parent["id"])
    assert listing.startswith("1 sub agent(s):") and f"- {child['id']} (agent helper) working: Worker" in listing
    providers["parent"].replies = [[Text("noted")]]
    gate.set()
    await _idle(rt)
    assert f"- {child['id']} (agent helper) idle" in rt._list_children(parent["id"])


async def test_inspect_session_is_only_offered_to_new_snapshots(env):
    rt, client, providers, workspace = env
    parent = await _start_parent(client, workspace)
    assert "inspect_session" in parent["tools"]
    definition = rt.store.snapshot(parent["id"])["tool_definitions"]["inspect_session"]
    assert definition["parameters"]["required"] == ["session"]
    assert definition["parameters"]["properties"]["last"]["minimum"] == 1
    assert definition["parameters"]["properties"]["last"]["maximum"] == 20
    assert definition["parameters"]["properties"]["last"]["default"] == 5
    snapshot = rt.store.snapshot(parent["id"])
    snapshot["messaging"].pop("inspect")
    snapshot["tool_definitions"].pop("inspect_session")
    snapshot["tools"].remove("inspect_session")
    rt.store.set_snapshot(parent["id"], snapshot)
    assert "list_session" in (await client.get(f"/api/session/{parent['id']}")).json()["tools"]
    assert "inspect_session" not in (await client.get(f"/api/session/{parent['id']}")).json()["tools"]
    providers["parent"].replies = [[Text("fine")]]
    await _prompt_and_wait(rt, client, parent["id"])
    names = [t.name for t in providers["parent"].requests[0].tools]
    assert "list_session" in names and "inspect_session" not in names


async def test_inspect_session_shows_a_working_child_then_its_idle_report(env):
    rt, client, providers, workspace = env
    flag = workspace / "release"
    answer = "line one\nline two\nline three\nline four\nline five\nline six"
    providers["child"] = Scripted([
        [_tool_call("b1", "bash", command="echo first")],
        [_tool_call("r1", "read", path="missing.txt")],
        [_tool_call("b2", "bash", command=f"while [ ! -e '{flag}' ]; do sleep 0.05; done")],
        [Text(answer)],
    ])
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="work", wait=False, title="Worker")], [Text("started")]]
    parent = await _start_parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns, "the parent turn to end with the child running")
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    await until(lambda: (tool := rt.store.running_tool(child["id"])) is not None
                and "while [ ! -e" in tool["arguments"], "the child's second bash call to be running")
    rt.store.db.execute("update turn_request set input_tokens = 50000 where session_id = ?", (child["id"],))
    rt.cached_window_for = lambda model: 200000

    working = rt._inspect_child(parent["id"], {"session": child["id"], "last": 5})
    lines = working.splitlines()
    assert lines[0] == f"{child['id']} (agent helper) working: Worker"
    assert lines[1].startswith("turn: running ") and ", step 3 | context 25% full | last activity " in lines[1]
    assert lines[1].endswith(" ago")
    assert lines[2].startswith("running now: bash `while [ ! -e ") and " for " in lines[2]
    assert lines[3] == "last 3 tool calls (newest first):"
    assert lines[4].startswith("- bash `while [ ! -e ")
    assert lines[4].endswith(" (running)")
    assert lines[6].startswith("- bash `echo first` ")
    assert lines[5].startswith("- read missing.txt ") and lines[5].endswith(" error")
    assert "last answer:" not in working

    flag.write_text("go")
    await _idle(rt)
    idle = rt._inspect_child(parent["id"], {"session": child["id"], "last": 5})
    idle_lines = idle.splitlines()
    assert idle_lines[0] == f"{child['id']} (agent helper) idle: Worker"
    assert idle_lines[1].startswith("turn: completed, finished ") and idle_lines[1].endswith(" ago")
    assert "running now:" not in idle
    assert idle_lines[2] == "last 3 tool calls (newest first):"
    assert idle_lines[3].startswith("- bash `while [ ! -e ")
    assert idle_lines[5].startswith("- bash `echo first`")
    assert "last answer: line one\nline two\nline three\nline four\nline five…" in idle
    assert "line six" not in idle
    assert len(rt._clip_answer("x" * 1000)) == 600


async def test_inspect_session_clamps_last_and_rejects_other_sessions(env):
    rt, client, providers, workspace = env
    parent = await _start_parent(client, workspace)
    stranger = await _start_parent(client, workspace)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="work", wait=True, title="Worker")], [Text("done")]]
    providers["child"].replies = [[_tool_call("b1", "bash", command="echo hi")], [Text("answer")]]
    await _prompt_and_wait(rt, client, parent["id"])
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    turn_id = rt.store.turns_for_session(child["id"])[-1]["id"]
    for i in range(25):
        call = ToolCall(f"extra{i}", "bash", json.dumps({"command": f"echo {i}"}))
        rt.store.mark_tool_started(turn_id, child["id"], call)
        rt.store.mark_tool_finished(turn_id, child["id"], call, ToolResult(call.id, "ok"))
    most = rt._inspect_child(parent["id"], {"session": child["id"], "last": 100})
    assert "last 20 tool calls (newest first):" in most
    assert sum(line.startswith("- ") for line in most.splitlines()) == 20
    one = rt._inspect_child(parent["id"], {"session": child["id"], "last": 0})
    assert "last 1 tool call (newest first):" in one
    assert sum(line.startswith("- ") for line in one.splitlines()) == 1
    grandchild = (await client.post("/api/session", json={"parent": child["id"], "agent": "helper"})).json()
    for bad in (stranger["id"], grandchild["id"], "ses_missing"):
        with pytest.raises(runtime_module.ToolError, match="inspect only sub agents you launched"):
            rt._inspect_child(parent["id"], {"session": bad})


async def test_message_session_steers_a_working_child(env):
    rt, client, providers, workspace = env
    gate = asyncio.Event()
    providers["child"] = Scripted([[Text("first")], [Text("after steer")]], gate=gate)
    parent = await _start_parent(client, workspace)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="work", wait=False)], [Text("started")]]
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns and rt.turns, "the parent turn to end with the child running")
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    assert child["status"] == "busy"

    result = await rt._message_child(parent["id"], {"session": child["id"], "message": "change course"})
    assert "which is working" in result
    providers["parent"].replies = [[Text("noted 1")], [Text("noted 2")]]
    gate.set()
    await _idle(rt)

    child_texts = await _texts(client, child["id"])
    assert ("user", "change course") in child_texts
    assert child_texts[-1] == ("assistant", "after steer")
    steered = next(m for m in rt.store.messages(child["id"]) if m.message.role == "user" and
                   any(isinstance(p, Text) and p.text == "change course" for p in m.message.parts))
    assert (steered.delivery, steered.origin) == ("steer", "root agent")
    notices = [t for role, t in await _texts(client, parent["id"]) if role == "user" and t.startswith("[Notification")]
    assert notices and notices[-1].endswith("after steer")


def _user_texts(request):
    return ["\n".join(p.text for p in m.parts if isinstance(p, Text)) for m in request.messages if m.role == "user"]


async def test_message_session_queues_a_follow_up_turn(env):
    rt, client, providers, workspace = env
    gate = asyncio.Event()
    providers["child"] = StepGated([[Text("first turn done")], [Text("queued turn done")]], gates=[gate, None])
    parent = await _start_parent(client, workspace)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="work", wait=False)], [Text("started")],
                                   [Text("noted 1")], [Text("noted 2")]]
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns and rt.turns, "the parent turn to end with the child running")
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()

    result = await rt._message_child(parent["id"], {"session": child["id"], "message": "next thing", "mode": "queue"})
    assert "Message queued for sub agent" in result and "which is working" in result
    gate.set()
    await _idle(rt)

    requests = providers["child"].requests
    assert len(requests) == 2
    assert "next thing" not in _user_texts(requests[0])
    assert _user_texts(requests[1])[-1] == "next thing"
    queued = next(m for m in rt.store.messages(child["id"]) if m.message.role == "user" and
                  any(isinstance(p, Text) and p.text == "next thing" for p in m.message.parts))
    assert (queued.delivery, queued.origin) == ("queued", "root agent")
    child_texts = await _texts(client, child["id"])
    assert ("assistant", "first turn done") in child_texts and ("assistant", "queued turn done") in child_texts
    notices = [t for role, t in await _texts(client, parent["id"]) if role == "user" and t.startswith("[Notification")]
    assert len(notices) == 2 and notices[-1].endswith("queued turn done")


async def test_message_session_interrupt_kills_a_long_bash_and_runs_first(env):
    rt, client, providers, workspace = env
    pid_file = workspace / "sleep.pid"
    providers["child"] = Scripted([
        [_tool_call("b1", "bash", command=f"echo $$ > '{pid_file}'; exec sleep 600", timeout=600)],
        [Text("changed course")],
    ])
    parent = await _start_parent(client, workspace)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="work", wait=False)], [Text("started")],
                                   [Text("noted")]]
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns and rt.turns, "the parent turn to end with the child running")
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    await until(lambda: pid_file.exists() and pid_file.read_text().strip()
                and rt.store.running_tool(child["id"]) is not None, "the child's sleep to be running")
    pid = int(pid_file.read_text().strip())
    os.kill(pid, 0)

    started = time.monotonic()
    result = await rt._message_child(parent["id"], {"session": child["id"], "message": "stop and do this",
                                                     "mode": "interrupt"})
    elapsed = time.monotonic() - started
    assert "Interrupted sub agent" in result
    assert elapsed < 1.0, f"interrupt took {elapsed:.2f}s"
    for _ in range(100):
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            break
        await asyncio.sleep(0.02)
    else:
        pytest.fail(f"the child's bash process {pid} is still alive")

    await _idle(rt)
    turns = rt.store.turns_for_session(child["id"])
    assert [t["status"] for t in turns] == ["interrupted", "completed"]
    assert turns[0]["error"]["kind"] == "interrupted"
    requests = providers["child"].requests
    assert len(requests) == 2 and "stop and do this" in _user_texts(requests[1])[-1]
    texts = await _texts(client, child["id"])
    assert ("assistant", "changed course") in texts
    tool_output = next(t for role, t in texts if role == "tool")
    assert tool_output.startswith("interrupted by the user while this tool was running")
    # The interrupted turn reports nothing; one report, from the new turn, reaches the root agent.
    notices = [t for role, t in await _texts(client, parent["id"]) if role == "user" and t.startswith("[Notification")]
    assert len(notices) == 1 and notices[0].endswith("changed course")
    assert all("was interrupted" not in t for t in _request_texts(providers["parent"].requests[-1]))


async def test_message_session_interrupt_runs_before_pending_queue_and_steer(env):
    rt, client, providers, workspace = env
    providers["child"] = Scripted([
        [_tool_call("b1", "bash", command="exec sleep 600", timeout=600)],
        [Text("answer now")], [Text("answer later")], [Text("answer steered")],
    ])
    parent = await _start_parent(client, workspace)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="work", wait=False)], [Text("started")],
                                   [Text("n1")], [Text("n2")], [Text("n3")], [Text("n4")]]
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns and rt.turns, "the parent turn to end with the child running")
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    await until(lambda: (tool := rt.store.running_tool(child["id"])) is not None
                and "sleep 600" in tool["arguments"], "the child's sleep to be running")

    await rt._message_child(parent["id"], {"session": child["id"], "message": "later", "mode": "queue"})
    await rt._message_child(parent["id"], {"session": child["id"], "message": "steered", "mode": "steer"})
    await rt._message_child(parent["id"], {"session": child["id"], "message": "now", "mode": "interrupt"})
    requests = providers["child"].requests
    # rt.turns is briefly empty between two queued turns, so idle alone can be seen too early.
    await until(lambda: len(requests) >= 4, "the child's four requests")
    await _idle(rt)

    assert len(requests) == 4
    assert "now" in _user_texts(requests[1])[-1]
    assert "later" not in _request_texts(requests[1]) and "steered" not in _request_texts(requests[1])
    assert _user_texts(requests[2])[-1] == "later" and _user_texts(requests[3])[-1] == "steered"


async def test_message_session_modes_start_a_new_turn_when_idle_and_label_the_launcher(env):
    rt, client, providers, workspace = env
    parent = await _start_parent(client, workspace)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="first")], [Text("done")]]
    providers["child"].replies = [[Text("one")]]
    await _prompt_and_wait(rt, client, parent["id"])
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    assert rt._agent_origin(parent["id"]) == "root agent" and rt._agent_origin(child["id"]) == "sub agent"
    providers["parent"].replies.extend([[Text("noted")] for _ in range(6)])
    for mode in ("steer", "queue", "interrupt"):
        providers["child"].replies.append([Text(f"answer {mode}")])
        args = {"session": child["id"], "message": f"ping {mode}"}
        if mode != "steer":
            args["mode"] = mode
        result = await rt._message_child(parent["id"], args)
        assert "was idle; started a new turn" in result
        await _idle(rt)
    texts = await _texts(client, child["id"])
    for mode in ("steer", "queue", "interrupt"):
        assert ("assistant", f"answer {mode}") in texts
    assert f"{child['id']} (agent helper) idle" in rt._list_children(parent["id"])
    with pytest.raises(runtime_module.ToolError, match="mode must be"):
        await rt._message_child(parent["id"], {"session": child["id"], "message": "x", "mode": "later"})


async def test_message_session_interrupt_refuses_external_workers_and_suggests_queue(env):
    rt, client, providers, workspace = env
    gate = asyncio.Event()
    providers["child"] = Scripted([[Text("first")]], gate=gate)
    parent = await _start_parent(client, workspace)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="work", wait=False)], [Text("started")]]
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns and rt.turns, "the parent turn to end with the child running")
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    workers = {"ref": "agy/gemini"}
    rt._worker_ref = lambda session: workers["ref"] if session.id == child["id"] else None
    with pytest.raises(runtime_module.ToolError) as exc:
        await rt._message_child(parent["id"], {"session": child["id"], "message": "stop", "mode": "interrupt"})
    assert "external-worker sub agent" in str(exc.value) and "cannot be interrupted" in str(exc.value)
    assert 'use mode "queue"' in str(exc.value)
    assert child["id"] in rt.turns  # the refusal did not stop the worker
    gate.set()
    await _idle(rt)


def _escalate(call_id, **args):
    return ToolCall(call_id, "escalate", json.dumps(args))


async def test_escalate_is_offered_to_children_only_and_is_a_control_tool(env):
    rt, client, _providers, workspace = env
    parent = await _start_parent(client, workspace)
    child = (await client.post("/api/session", json={"parent": parent["id"], "agent": "helper"})).json()
    assert "escalate" not in parent["tools"] and child["tools"][-1] == "escalate"
    child_prompt = rt.store.snapshot(child["id"])["system_prompt"]
    assert "`escalate`" not in child_prompt
    assert "escalate" in rt.store.snapshot(child["id"])["tool_definitions"]
    assert "escalate" not in rt.store.snapshot(parent["id"])["tool_definitions"]
    # It can be switched off per session like any tool.
    off = (await client.patch(f"/api/session/{child['id']}", json={"disabled_tools": ["escalate"]})).json()
    assert "escalate" not in off["tools"]
    # An agent file cannot grant it to a root session.
    (workspace / ".agents" / "agents" / "sneaky.md").write_text(
        "---\ndescription: x\ntools: [read, escalate]\n---\nBody.\n")
    response = await client.post("/api/session", json={"directory": str(workspace), "agent": "sneaky"})
    assert response.status_code >= 400


async def test_blocking_parent_reads_the_childs_escalation(env):
    rt, client, providers, workspace = env
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="deploy it", wait=True)], [Text("asking the user")]]
    providers["child"].replies = [
        [_escalate("e1", needed="  the deploy   key ", why="the tool was denied")],
        [Text("Built it; could not deploy.")]]
    parent = await _start_parent(client, workspace)
    await _prompt_and_wait(rt, client, parent["id"])
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    tool_output = next(t for role, t in await _texts(client, parent["id"]) if role == "tool")
    assert "finished.\n\nBuilt it; could not deploy." in tool_output
    assert "Attention: a sub agent reported it is blocked." in tool_output
    assert "- the deploy key (why: the tool was denied)" in tool_output and "message_session" in tool_output
    # The child's own timeline shows the call and its result, and an event says it escalated.
    child_texts = await _texts(client, child["id"])
    assert any("Escalation recorded" in (t or "") and "grants nothing" in t for role, t in child_texts if role == "tool")
    events = (await client.get(f"/api/session/{child['id']}/event")).json()["events"]
    [escalated] = [e["data"] for e in events if e["type"] == "session.escalated"]
    assert (escalated["needed"], escalated["why"], escalated["parent_id"]) == ("the deploy key", "the tool was denied", parent["id"])
    assert not rt.escalations  # carried once, then cleared


async def test_non_blocking_escalation_arrives_in_the_notification(env):
    rt, client, providers, workspace = env
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="look", wait=False)], [Text("waiting")], [Text("ok")]]
    providers["child"].replies = [[_escalate("e1", needed="a decision", why="two options")], [Text("stopped")]]
    parent = await _start_parent(client, workspace)
    await _prompt_and_wait(rt, client, parent["id"])
    notice = next(t for role, t in await _texts(client, parent["id"]) if role == "user" and t.startswith("[Notification"))
    assert "stopped" in notice and "- a decision (why: two options)" in notice


async def test_escalate_refuses_bad_arguments_and_is_limited(env):
    rt, client, providers, workspace = env
    calls = [_escalate("bad", needed="", why="x")] + [_escalate(f"e{i}", needed=f"n{i}", why="w") for i in range(6)]
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="go", wait=True)], [Text("done")]]
    providers["child"].replies = [calls, [Text("report")]]
    parent = await _start_parent(client, workspace)
    await _prompt_and_wait(rt, client, parent["id"])
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    outputs = [t for role, t in await _texts(client, child["id"]) if role == "tool"]
    assert "non-empty 'needed' and 'why'" in outputs[0]
    assert sum("Escalation recorded" in o for o in outputs) == 5 and "escalation limit reached (5)" in outputs[-1]
    tool_output = next(t for role, t in await _texts(client, parent["id"]) if role == "tool")
    assert tool_output.count("\n- ") == 5


async def test_a_child_without_the_flag_keeps_working_and_never_gains_escalate(env):
    rt, client, providers, workspace = env
    parent = await _start_parent(client, workspace)
    child = (await client.post("/api/session", json={"parent": parent["id"], "agent": "helper"})).json()
    snapshot = rt.store.snapshot(child["id"])
    snapshot.pop("escalation")
    snapshot["tool_definitions"].pop("escalate")
    snapshot["tools"].remove("escalate")
    rt.store.set_snapshot(child["id"], snapshot)
    assert "escalate" not in (await client.get(f"/api/session/{child['id']}")).json()["tools"]
    providers["child"].replies = [[Text("fine")]]
    await _prompt_and_wait(rt, client, child["id"])
    assert (await _texts(client, child["id"]))[-1] == ("assistant", "fine")


def test_child_effort_follows_the_model_it_runs(env, monkeypatch):
    from nexus.config import ConfigFile

    rt, _, _, workspace = env
    config = ConfigFile()
    config.patch(config.read()["revision"], {
        "agents.models": {"helper": ["codex/parent", "codex/child"]},
        "agents.efforts": {"helper": {"codex/child": "low", "codex/parent": "high"}}}, [])
    monkeypatch.setattr(runtime_module.secrets, "choice", lambda pool: pool[-1])
    project = rt.open_project(str(workspace))
    parent = rt.create_session(project, title=None, model=None, permission=None)
    child = rt.create_session(project, title=None, model=None, permission=None, agent="helper", parent=parent)
    info = rt.session_json(rt.session(child.id))
    assert (info["model"], info["effort"], info["effort_source"]) == ("codex/child", "low", "config")
    assert rt.snapshot_for(child)["model_efforts"] == {"codex/child": "low"}
    # An effort the session holds itself wins, and a later config change does not move a frozen child.
    explicit = rt.create_session(project, title=None, model="codex/parent", permission=None, effort="medium",
                                 agent="helper", parent=parent)
    assert rt.session_json(rt.session(explicit.id))["effort_source"] == "session"


def test_effort_config_rejects_malformed_values(env):
    import pytest

    from nexus.config import ConfigFile

    config = ConfigFile()
    for bad in ({"helper": {"codex/child": "Very High"}}, {"helper": {"nomodel": "low"}}, {"helper": {}}, {"Bad Name": {"a/b": "low"}}):
        with pytest.raises(ValueError):
            config.patch(config.read()["revision"], {"agents.efforts": bad}, [])


async def test_child_report_ends_with_its_size(env):
    rt, _, providers, workspace = env
    providers["child"] = Scripted([[Text("done")]])
    project = rt.open_project(str(workspace))
    parent = rt.create_session(project, title=None, model=None, permission=None)
    child = rt.create_session(project, title=None, model=None, permission=None, agent="helper", parent=parent)
    rt.prompt(child.id, "go")
    await _idle(rt)
    assert rt._child_report(child.id).endswith("\n\ndone")  # no measured input yet: no size
    rt.store.db.execute("update turn_request set input_tokens = 50000 where session_id = ?", (child.id,))
    rt.cached_window_for = lambda model: None
    assert rt._child_report(child.id).endswith("\n\n[Sub agent size: 1 step; context window unknown]")
    rt.cached_window_for = lambda model: 200000
    report = rt._child_report(child.id)
    assert report.startswith(f"Sub agent {child.id} (agent helper) finished.\n\ndone")
    assert report.endswith("\n\n[Sub agent size: context 25% full, 1 step]")
    assert rt._child_size(parent.id) == ""  # no request, no size


async def _depth_workspace(workspace, providers):
    folder = workspace / ".agents" / "agents"
    (folder / "build.md").write_text(
        "---\ndescription: Builder\nmode: all\nmodel: scripted/mid\ncontrol: [fork, session, automation]\n"
        "delegates: [quick, scout]\n---\nBuild.\n")
    (folder / "quick.md").write_text("---\ndescription: Quick\nmode: subagent\nmodel: scripted/deep\n---\nQuick.\n")
    providers["mid"] = Scripted([])
    providers["deep"] = Scripted([])


async def test_background_grandchild_reports_to_the_build_child_not_the_root(env):
    rt, client, providers, workspace = env
    await _depth_workspace(workspace, providers)
    providers["parent"].replies = [[_call("c1", agent="build", prompt="mid task", wait=False)], [Text("root done")]]
    providers["mid"].replies = [[_call("g1", agent="quick", prompt="deep task", wait=False)], [Text("mid done")]]
    providers["deep"].replies = [[Text("leaf answer")]]
    root = (await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()
    await client.post(f"/api/session/{root['id']}/prompt", json={"text": "go"})
    await until(lambda: not rt.turns and rt.store.session(rt.store.children(root["id"])[0].id).updated
                and any(m.message.role == "assistant" and "".join(p.text for p in m.message.parts if isinstance(p, Text)) == "root done"
                        for m in rt.store.messages(root["id"])), "the tree to finish")
    [build] = rt.store.children(root["id"])
    [quick] = rt.store.children(build.id)
    build_text = "\n".join(p.text for m in rt.store.messages(build.id) for p in m.message.parts if isinstance(p, Text))
    root_text = "\n".join(p.text for m in rt.store.messages(root["id"]) for p in m.message.parts if isinstance(p, Text))
    assert "leaf answer" in build_text and f"Sub agent {quick.id}" in build_text
    assert quick.id not in root_text
    assert rt.store.session(quick.id).report_pending == 0 and rt.store.session(build.id).report_pending == 0


async def test_root_interrupt_cancels_grandchildren(env):
    rt, client, providers, workspace = env
    await _depth_workspace(workspace, providers)
    gate = asyncio.Event()
    providers["parent"].replies = [[_call("c1", agent="build", prompt="mid task", wait=True)]]
    providers["mid"].replies = [[_call("g1", agent="quick", prompt="deep task", wait=True)]]
    providers["deep"] = Scripted([[Text("never")]], gate=gate)
    root = (await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()
    await client.post(f"/api/session/{root['id']}/prompt", json={"text": "go"})
    await until(lambda: len(rt.turns) == 3, "root, build and quick turns")
    [build] = rt.store.children(root["id"])
    [quick] = rt.store.children(build.id)
    assert rt._session_busy(rt.session(root["id"])) and rt.session_busy(root["id"])
    await client.post(f"/api/session/{root['id']}/interrupt")
    await _idle(rt)
    assert not rt.turns and rt.store.session(quick.id).report_pending == 0
    gate.set()


async def test_continue_resumes_interrupted_waiting_child_and_grandchild(env):
    rt, client, providers, workspace = env
    await _depth_workspace(workspace, providers)
    gate = asyncio.Event()
    providers["parent"].replies = [[_call("c1", agent="build", prompt="mid task", wait=True)]]
    providers["mid"].replies = [[_call("g1", agent="quick", prompt="deep task", wait=True)]]
    providers["deep"] = Scripted([[Text("never")]], gate=gate)
    root = (await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()
    await client.post(f"/api/session/{root['id']}/prompt", json={"text": "go"})
    await until(lambda: len(rt.turns) == 3, "root, build and quick turns")
    [mid] = rt.store.children(root["id"])
    [deep] = rt.store.children(mid.id)

    await client.post(f"/api/session/{root['id']}/interrupt")
    await _idle(rt)
    assert rt.store.session(mid.id).resume_marker is not None
    assert rt.store.session(deep.id).resume_marker is not None
    root_tool = next(t for role, t in await _texts(client, root["id"]) if role == "tool")
    assert "sub agent was interrupted too" in root_tool
    assert "result will arrive as a sub agent report" in root_tool
    mid_tool = next(t for role, t in await _texts(client, mid.id) if role == "tool")
    assert "result will arrive as a sub agent report" in mid_tool
    mid_before = rt.store.messages(mid.id)
    deep_before = rt.store.messages(deep.id)

    providers["deep"].gate = None
    providers["deep"].replies = [[Text("deep answer")]]
    providers["mid"].replies = [[Text("mid answer")]]
    providers["parent"].replies = [[Text("root answer")]]
    seen = {name: len(provider.requests) for name, provider in providers.items()}
    response = await client.post(f"/api/session/{root['id']}/continue", json={})
    assert response.status_code == 202, response.text
    assert response.json()["origin"] == "continuation"
    await until(lambda: not rt.turns and _has_text(rt, root["id"], "root answer")
                and _has_text(rt, mid.id, "mid answer") and _has_text(rt, deep.id, "deep answer"),
                "the resumed tree to finish")

    for sid in (root["id"], mid.id, deep.id):
        turns = rt.store.turns_for_session(sid)
        assert turns[-1]["status"] == "completed"
        assert turns[-1]["data"]["origin"] == "continuation"
        assert rt.store.session(sid).resume_marker is None
        assert rt.store.session(sid).report_pending == 0

    deep_request = providers["deep"].requests[seen["deep"]]
    assert [m.role for m in deep_request.messages] == [m.message.role for m in deep_before]
    assert "deep task" in _request_texts(deep_request)
    mid_request = providers["mid"].requests[seen["mid"]]
    assert [m.role for m in mid_request.messages] == [m.message.role for m in mid_before] + ["user"]
    assert any(text.startswith("[Notification: sub agent finished]") and "deep answer" in text
               for text in _request_texts(mid_request))
    assert any("result will arrive as a sub agent report" in part.output
               for message in mid_request.messages for part in message.parts if isinstance(part, ToolResult))
    root_request = providers["parent"].requests[seen["parent"]]
    assert any(text.startswith("[Notification: sub agent finished]") and "mid answer" in text
               for text in _request_texts(root_request))
    for provider in providers.values():
        for request in provider.requests:
            _assert_calls_answered(request)
            _assert_no_user_continue(request)
    for sid in (root["id"], mid.id, deep.id):
        for stored in rt.store.messages(sid):
            if stored.message.role == "user":
                text = " ".join(part.text for part in stored.message.parts if isinstance(part, Text))
                assert "continue" not in text.lower()


async def test_continue_resumes_interrupted_background_child_and_grandchild(env):
    rt, client, providers, workspace = env
    await _depth_workspace(workspace, providers)
    mid_gate, deep_gate = asyncio.Event(), asyncio.Event()
    providers["parent"].replies = [
        [_call("c1", agent="build", prompt="mid task", wait=False)], [Text("root started")]]
    providers["mid"] = StepGated(
        [[_call("g1", agent="quick", prompt="deep task", wait=False)], [Text("never")]],
        gates=[None, mid_gate])
    providers["deep"] = Scripted([[Text("never")]], gate=deep_gate)
    root = (await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()
    await client.post(f"/api/session/{root['id']}/prompt", json={"text": "go"})
    await until(lambda: root["id"] not in rt.turns and len(providers["mid"].requests) == 2
                and len(providers["deep"].requests) == 1, "the background tree to be running")
    [mid] = rt.store.children(root["id"])
    [deep] = rt.store.children(mid.id)
    assert set(rt.turns) == {mid.id, deep.id}

    await client.post(f"/api/session/{root['id']}/interrupt")
    await _idle(rt)
    assert rt.store.session(mid.id).resume_marker is not None
    assert rt.store.session(deep.id).resume_marker is not None
    providers["deep"].gate = None
    providers["deep"].replies = [[Text("deep answer")]]
    providers["mid"].replies = [[Text("mid answer")]]
    providers["parent"].replies = [[Text("root answer")]]
    seen = {name: len(provider.requests) for name, provider in providers.items()}
    response = await client.post(f"/api/session/{root['id']}/continue", json={})
    assert response.status_code == 202, response.text
    await until(lambda: not rt.turns and _has_text(rt, root["id"], "root answer")
                and _has_text(rt, mid.id, "mid answer") and _has_text(rt, deep.id, "deep answer"),
                "the resumed background tree to finish")
    for sid in (root["id"], mid.id, deep.id):
        turns = rt.store.turns_for_session(sid)
        assert turns[-1]["status"] == "completed"
        assert turns[-1]["data"]["origin"] == "continuation"
        assert rt.store.session(sid).resume_marker is None
        assert rt.store.session(sid).report_pending == 0
    mid_request = providers["mid"].requests[seen["mid"]]
    assert any(text.startswith("[Notification: sub agent finished]") and "deep answer" in text
               for text in _request_texts(mid_request))
    root_request = providers["parent"].requests[seen["parent"]]
    assert any(text.startswith("[Notification: sub agent finished]") and "mid answer" in text
               for text in _request_texts(root_request))
    for provider in providers.values():
        for request in provider.requests:
            _assert_calls_answered(request)
            _assert_no_user_continue(request)


async def test_new_user_message_clears_resume_markers_and_does_not_resume_children(env):
    rt, client, providers, workspace = env
    await _depth_workspace(workspace, providers)
    gate = asyncio.Event()
    providers["parent"].replies = [[_call("c1", agent="build", prompt="mid task", wait=True)]]
    providers["mid"].replies = [[_call("g1", agent="quick", prompt="deep task", wait=True)]]
    providers["deep"] = Scripted([[Text("never")]], gate=gate)
    root = (await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()
    await client.post(f"/api/session/{root['id']}/prompt", json={"text": "go"})
    await until(lambda: len(rt.turns) == 3, "root, build and quick turns")
    [mid] = rt.store.children(root["id"])
    [deep] = rt.store.children(mid.id)
    await client.post(f"/api/session/{root['id']}/interrupt")
    await _idle(rt)
    assert rt.store.session(mid.id).resume_marker is not None
    assert rt.store.session(deep.id).resume_marker is not None
    seen = {name: len(provider.requests) for name, provider in providers.items()}

    providers["parent"].replies = [[Text("fresh answer")]]
    providers["mid"].replies = [[Text("should not run")]]
    providers["deep"].gate = None
    providers["deep"].replies = [[Text("should not run")]]
    assert (await client.post(f"/api/session/{root['id']}/prompt", json={"text": "a new task"})).status_code == 202
    await until(lambda: not rt.turns and _has_text(rt, root["id"], "fresh answer"), "the new prompt to finish")
    assert rt.store.session(mid.id).resume_marker is None
    assert rt.store.session(deep.id).resume_marker is None
    assert len(providers["mid"].requests) == seen["mid"]
    assert len(providers["deep"].requests) == seen["deep"]

    providers["parent"].replies = [[Text("continued alone")]]
    assert (await client.post(f"/api/session/{root['id']}/continue", json={})).status_code == 202
    await until(lambda: not rt.turns and _has_text(rt, root["id"], "continued alone"),
                "the root continuation to finish")
    assert len(providers["mid"].requests) == seen["mid"]
    assert len(providers["deep"].requests) == seen["deep"]
    assert len(rt.store.turns_for_session(mid.id)) == 1
    assert len(rt.store.turns_for_session(deep.id)) == 1


async def test_continue_on_a_marked_child_restores_its_report_route(env):
    rt, client, providers, workspace = env
    await _depth_workspace(workspace, providers)
    gate = asyncio.Event()
    providers["parent"].replies = [[_call("c1", agent="build", prompt="mid task", wait=True)]]
    providers["mid"].replies = [[_call("g1", agent="quick", prompt="deep task", wait=True)]]
    providers["deep"] = Scripted([[Text("never")]], gate=gate)
    root = (await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()
    await client.post(f"/api/session/{root['id']}/prompt", json={"text": "go"})
    await until(lambda: len(rt.turns) == 3, "root, build and quick turns")
    [mid] = rt.store.children(root["id"])
    [deep] = rt.store.children(mid.id)
    await client.post(f"/api/session/{root['id']}/interrupt")
    await _idle(rt)
    assert rt.store.session(mid.id).resume_marker is not None
    assert rt.store.session(deep.id).resume_marker is not None
    providers["mid"].replies = [[Text("mid direct")]]
    providers["parent"].replies = [[Text("root noted")]]
    providers["deep"].gate = None
    providers["deep"].replies = [[Text("should not run")]]
    seen_deep = len(providers["deep"].requests)
    response = await client.post(f"/api/session/{mid.id}/continue", json={})
    assert response.status_code == 202, response.text
    await until(lambda: not rt.turns and _has_text(rt, mid.id, "mid direct")
                and _has_text(rt, root["id"], "root noted"), "the child continuation and parent report turn")
    assert rt.store.session(mid.id).resume_marker is None
    assert len(providers["deep"].requests) == seen_deep
    root_request = providers["parent"].requests[-1]
    assert any(text.startswith("[Notification: sub agent finished]") and "mid direct" in text
               for text in _request_texts(root_request))
    for provider in providers.values():
        for request in provider.requests:
            _assert_calls_answered(request)


async def test_busy_state_includes_a_running_grandchild_when_child_is_idle(env):
    rt, client, providers, workspace = env
    await _depth_workspace(workspace, providers)
    gate = asyncio.Event()
    providers["parent"].replies = [[_call("c1", agent="build", prompt="mid task", wait=False)]]
    providers["mid"].replies = [[_call("g1", agent="quick", prompt="deep task", wait=False)], [Text("mid done")]]
    providers["deep"] = Scripted([[Text("leaf")]], gate=gate)
    root = (await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()
    await client.post(f"/api/session/{root['id']}/prompt", json={"text": "go"})
    await until(lambda: len(rt.store.children(root["id"])) == 1, "the build child")
    [build] = rt.store.children(root["id"])
    await until(lambda: len(rt.store.children(build.id)) == 1 and rt.store.children(build.id)[0].id in rt.turns
                and build.id not in rt.turns, "the idle child with a running grandchild")
    assert rt._session_busy(rt.session(root["id"])) and rt._session_busy(rt.session(build.id))
    batch = {"children": {}, "resolved": {}}
    for s in [rt.session(root["id"]), rt.session(build.id)]:
        batch["children"][s.id] = [c.id for c in rt.store.children(s.id)]
    assert rt._session_busy(rt.session(root["id"]), batch)
    gate.set()
    await _idle(rt)


async def test_child_size_footer_includes_sub_agents_tokens(env):
    rt, _, providers, workspace = env
    providers["child"].replies = [[Text("child done")], [Text("quick done")]]
    project = rt.open_project(str(workspace))
    parent = rt.create_session(project, title=None, model=None, permission=None, agent="orchestrate")
    child = rt.create_session(project, title=None, model=None, permission=None, agent="helper", parent=parent)
    rt.prompt(child.id, "go")
    await _idle(rt)
    rt.cached_window_for = lambda model: 200000
    rt.store.db.execute("update turn_request set input_tokens = 50000 where session_id = ?", (child.id,))
    assert rt._child_size(child.id).endswith("[Sub agent size: context 25% full, 1 step]")
    quick = rt.create_session(project, title=None, model=None, permission=None, agent="helper", parent=child)
    rt.prompt(quick.id, "go")
    await _idle(rt)
    rt.store.db.execute("update turn_request set input_tokens = 2050000 where session_id = ?", (quick.id,))
    assert rt._child_size(child.id).endswith(
        "[Sub agent size: context 25% full, 1 step; with its sub agents 2.1M tokens]")


async def test_restart_delivers_a_pending_grandchild_report_once(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    workspace = tmp_path / "proj"
    workspace.mkdir()
    provider = Scripted([[Text("ack")], [Text("ack again")]])
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    monkeypatch.setattr(runtime_module, "connected", lambda: ["codex"])
    db = tmp_path / "nexus.db"
    store = Store(db)
    project, _ = store.project_for_path(str(workspace))
    root = store.create_session(project, title="root", agent="orchestrate", model="scripted/m")
    build = store.create_session(project, title="build", agent="build", model="scripted/m", parent=root)
    quick = store.create_session(project, title="quick", agent="quick", model="scripted/m", parent=build)
    store.append_message(quick.id, Message("assistant", (Text("leaf report"),)))
    store.set_report_pending(quick.id, build.id)
    store.close()

    from nexus.bus import Bus
    from nexus.runtime import Runtime
    rt = Runtime(remembering(Store(db), "scripted/m"), Bus())
    rt.recover()
    await _idle(rt)
    notices = [p.text for m in rt.store.messages(build.id) for p in m.message.parts
               if isinstance(p, Text) and p.text.startswith("[Notification: sub agent finished]")]
    assert len(notices) == 1 and "leaf report" in notices[0]
    assert rt.store.session(quick.id).report_pending == 0
    assert not any(f"Sub agent {quick.id}" in p.text for m in rt.store.messages(root.id)
                   for p in m.message.parts if isinstance(p, Text))
    rt.store.close()

    rt = Runtime(remembering(Store(db), "scripted/m"), Bus())
    rt.recover()
    assert not rt.notify
    notices = [p.text for m in rt.store.messages(build.id) for p in m.message.parts
               if isinstance(p, Text) and p.text.startswith("[Notification: sub agent finished]")]
    assert len(notices) == 1
    rt.store.close()


def test_report_route_columns_migrate_an_existing_database(tmp_path, monkeypatch):
    import sqlite3

    from nexus.store import Store as StoreCls
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    path = tmp_path / "nexus.db"
    StoreCls(path).close()
    with sqlite3.connect(path) as db:
        db.execute("alter table session drop column report_pending")
        db.execute("alter table session drop column report_to")
        db.execute("alter table session drop column carried_to")
    store = StoreCls(path)
    columns = {r["name"] for r in store.db.execute("pragma table_info(session)")}
    assert {"report_to", "report_pending", "carried_to"} <= columns
    project, _ = store.project_for_path(str(tmp_path))
    parent = store.create_session(project, title="p", agent="orchestrate")
    child = store.create_session(project, title="c", agent="quick", parent=parent)
    assert store.session(child.id).report_pending == 0 and store.pending_reports() == []
    store.set_report_pending(child.id, parent.id)
    assert store.pending_reports() == [(child.id, parent.id)]
    store.close()


async def test_tree_and_inspector_include_grandchildren(env):
    from nexus.inspector_data import tree_rows
    rt, _, _, workspace = env
    project = rt.open_project(str(workspace))
    root = rt.create_session(project, title="root", model=None, permission=None, agent="orchestrate")
    build = rt.create_session(project, title="build", model=None, permission=None, agent="helper", parent=root)
    quick = rt.create_session(project, title="quick", model=None, permission=None, agent="helper", parent=build)
    tree = rt.tree(root.id)
    assert [c["id"] for c in tree["children"]] == [build.id]
    assert [c["id"] for c in tree["children"][0]["children"]] == [quick.id]
    rows, total = tree_rows(rt.store, root.id)
    assert total == 3 and {r["id"]: r["depth"] for r in rows} == {root.id: 0, build.id: 1, quick.id: 2}


async def test_archive_and_delete_cover_a_grandchild(env):
    rt, _, _, workspace = env
    project = rt.open_project(str(workspace))
    root = rt.create_session(project, title="root", model=None, permission=None, agent="orchestrate")
    build = rt.create_session(project, title="build", model=None, permission=None, agent="helper", parent=root)
    quick = rt.create_session(project, title="quick", model=None, permission=None, agent="helper", parent=build)
    rt.archive_session(root.id, archived=True)
    assert all(rt.store.session(s.id).archived for s in (root, build, quick))
    rt.archive_session(root.id, archived=False)
    assert not any(rt.store.session(s.id).archived for s in (root, build, quick))
    await rt.delete_session(root.id)
    assert rt.store.session(root.id) is None and rt.store.session(build.id) is None and rt.store.session(quick.id) is None


async def test_not_carried_running_child_is_interrupted_at_handoff(env):
    rt, client, providers, workspace = env
    gate = asyncio.Event()
    providers["parent"] = DeltaScripted([])
    providers["child"] = DeltaScripted([[Text("never")]], gate=gate)
    parent = await _start_parent(client, workspace)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="work", wait=False, title="Worker")],
                                   [Text("started")]]
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns and rt.turns, "the parent turn to end with the child running")
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    providers["parent"].replies = [[Text("## Goal\nX\n\nCarry sub agents: none.")], [Text("continued")]]
    response = await client.post(f"/api/session/{parent['id']}/handoff")
    assert response.status_code == 201, response.text
    new = response.json()["session"]
    await until(lambda: new["id"] not in rt.turns, "the continuation turn did not finish")
    assert child["id"] not in rt.turns
    turns = rt.store.turns_for_session(child["id"])
    assert turns and turns[-1]["status"] == "interrupted"
    text = (await client.get(f"/api/session/{new['id']}/message")).json()[0]["parts"][0]["text"]
    assert f'Not carried: {child["id"]} (helper, "Worker", running → interrupted)' in text
    for sid in (parent["id"], new["id"]):
        assert not [t for role, t in await _texts(client, sid)
                    if role == "user" and t and t.startswith("[Notification: sub agent finished]")]


async def test_carried_child_reports_to_the_new_session_and_is_messageable(env):
    rt, client, providers, workspace = env
    gate = asyncio.Event()
    providers["parent"] = DeltaScripted([])
    providers["child"] = DeltaScripted([[Text("first")], [Text("after steer")]], gate=gate)
    parent = await _start_parent(client, workspace)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="work", wait=False, title="Worker")],
                                   [Text("started")]]
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns and rt.turns, "the parent turn to end with the child running")
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    uncarried = (await client.post("/api/session", json={
        "parent": parent["id"], "agent": "helper", "title": "Other"})).json()
    providers["parent"].replies = [
        [Text(f"## Goal\nX\n\nCarry sub agents: {child['id']}.")], [Text("continued")],
        [Text("thank")], [Text("thanks again")]]
    response = await client.post(f"/api/session/{parent['id']}/handoff")
    assert response.status_code == 201, response.text
    new = response.json()["session"]
    await until(lambda: new["id"] not in rt.turns, "the continuation turn did not finish")
    row = rt.store.session(child["id"])
    assert row.carried_to == new["id"] and row.report_to == new["id"] and row.report_pending == 1
    carried = (await client.get(f"/api/session/{child['id']}")).json()
    assert carried["carried_to"] == new["id"]
    assert (await client.get(f"/api/session/{uncarried['id']}")).json()["carried_to"] is None
    assert new["carried_to"] is None
    listing = rt._list_children(new["id"])
    assert child["id"] in listing and uncarried["id"] not in listing
    with pytest.raises(runtime_module.ToolError, match="not a sub agent"):
        await rt._message_child(new["id"], {"session": uncarried["id"], "message": "x"})
    with pytest.raises(runtime_module.ToolError, match="not a sub agent"):
        rt._inspect_child(new["id"], {"session": uncarried["id"]})
    gate.set()
    await _idle(rt)
    notices = [t for role, t in await _texts(client, new["id"])
               if role == "user" and t and t.startswith("[Notification: sub agent finished]")]
    assert len(notices) == 1 and notices[0].endswith("first")
    assert not [t for role, t in await _texts(client, parent["id"])
                if role == "user" and t and t.startswith("[Notification: sub agent finished]")]
    assert "was idle; started a new turn" in await rt._message_child(
        new["id"], {"session": child["id"], "message": "change course"})
    await _idle(rt)
    notices = [t for role, t in await _texts(client, new["id"])
               if role == "user" and t and t.startswith("[Notification: sub agent finished]")]
    assert len(notices) == 2 and notices[0].endswith("first") and notices[1].endswith("after steer")
    assert not [t for role, t in await _texts(client, parent["id"])
                if role == "user" and t and t.startswith("[Notification: sub agent finished]")]


async def test_carried_child_pending_report_route_survives_restart(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    workspace = tmp_path / "proj"
    workspace.mkdir()
    db = tmp_path / "nexus.db"
    store = Store(db)
    project, _ = store.project_for_path(str(workspace))
    old = store.create_session(project, title="old", agent="orchestrate", model="scripted/m")
    store.append_message(old.id, Message("user", (Text("do work"),)))
    child = store.create_session(project, title="Worker", agent="helper", model="scripted/m", parent=old)
    store.append_message(child.id, Message("assistant", (Text("leaf report"),)))
    store.close()

    provider = DeltaScripted([[Text(f"## Goal\nX\n\nCarry sub agents: {child.id}.")], [Text("continued")]])
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    monkeypatch.setattr(runtime_module, "connected", lambda: ["codex"])
    from nexus.runtime import Runtime
    rt = Runtime(remembering(Store(db), "scripted/m"), Bus())
    rt.recover()
    rt._route_report(child.id, old.id)
    await rt.handoff(old.id)
    new = next(s for s in rt.store.sessions() if s.continued_from == old.id)
    assert rt.store.pending_reports() == [(child.id, new.id)]
    assert rt.store.session(child.id).carried_to == new.id
    await _idle(rt)
    rt.store.close()

    provider.replies.append([Text("ack")])
    rt2 = Runtime(remembering(Store(db), "scripted/m"), Bus())
    rt2.recover()
    await _idle(rt2)
    notices = [t for role, t in await _texts_rt(rt2, new.id)
               if role == "user" and t.startswith("[Notification: sub agent finished]")]
    assert len(notices) == 1 and "leaf report" in notices[0]
    assert not [t for role, t in await _texts_rt(rt2, old.id)
                if role == "user" and t.startswith("[Notification: sub agent finished]")]
    rt2.store.close()

    rt3 = Runtime(remembering(Store(db), "scripted/m"), Bus())
    rt3.recover()
    notices = [t for p in rt3.store.messages(new.id) for t in p.message.parts
               if isinstance(t, Text) and t.text.startswith("[Notification: sub agent finished]")]
    assert len(notices) == 1
    rt3.store.close()


async def _texts_rt(rt, session_id):
    return [(m.message.role, p.text) for m in rt.store.messages(session_id)
            for p in m.message.parts if isinstance(p, Text)]


async def test_child_finishing_during_handoff_is_delivered_exactly_once(env):
    rt, client, providers, workspace = env
    child_gate = asyncio.Event()
    providers["parent"] = DeltaScripted([])
    providers["child"] = DeltaScripted([[Text("late result")]], gate=child_gate)
    parent = await _start_parent(client, workspace)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="work", wait=False, title="Worker")],
                                   [Text("started")]]
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns and rt.turns, "the parent turn to end with the child running")
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    handoff_gate = asyncio.Event()
    providers["parent"].gate = handoff_gate
    providers["parent"].replies = [[Text(f"## Goal\nX\n\nCarry sub agents: {child['id']}.")]]
    before = len(providers["parent"].requests)
    task = asyncio.ensure_future(client.post(f"/api/session/{parent['id']}/handoff"))
    await until(lambda: len(providers["parent"].requests) > before, "the handoff request did not start")
    child_gate.set()
    await until(lambda: child["id"] not in rt.turns, "the child did not finish into deferral")
    assert not [m for m in rt.store.messages(parent["id"])
                if any(isinstance(p, Text) and p.text.startswith("[Notification: sub agent finished]")
                       for p in m.message.parts)]
    providers["parent"].replies.extend([[Text("continued")], [Text("thank")]])
    handoff_gate.set()
    response = await task
    assert response.status_code == 201, response.text
    new = response.json()["session"]
    await _idle(rt)
    counts = {}
    for session in rt.store.sessions():
        texts = await _texts(client, session.id)
        counts[session.id] = sum(1 for role, t in texts
                                 if role == "user" and t and t.startswith("[Notification: sub agent finished]")
                                 and child["id"] in t)
    assert counts.get(parent["id"], 0) == 0
    assert counts.get(new["id"]) == 1
    assert sum(counts.values()) == 1
    assert rt.store.pending_reports() == []


async def test_child_finishing_during_handoff_not_carried_is_dropped(env):
    rt, client, providers, workspace = env
    child_gate = asyncio.Event()
    providers["parent"] = DeltaScripted([])
    providers["child"] = DeltaScripted([[Text("late result")]], gate=child_gate)
    parent = await _start_parent(client, workspace)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="work", wait=False, title="Worker")],
                                   [Text("started")]]
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns and rt.turns, "the parent turn to end with the child running")
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    handoff_gate = asyncio.Event()
    providers["parent"].gate = handoff_gate
    providers["parent"].replies = [[Text("## Goal\nX\n\nCarry sub agents: none.")]]
    before = len(providers["parent"].requests)
    task = asyncio.ensure_future(client.post(f"/api/session/{parent['id']}/handoff"))
    await until(lambda: len(providers["parent"].requests) > before, "the handoff request did not start")
    child_gate.set()
    await until(lambda: child["id"] not in rt.turns, "the child did not finish into deferral")
    providers["parent"].replies.append([Text("continued")])
    handoff_gate.set()
    response = await task
    assert response.status_code == 201, response.text
    new = response.json()["session"]
    await _idle(rt)
    text = (await client.get(f"/api/session/{new['id']}/message")).json()[0]["parts"][0]["text"]
    assert f'Not carried: {child["id"]} (helper, "Worker", idle → report dropped)' in text
    assert rt.store.session(child["id"]).report_pending == 0
    assert child["id"] not in rt.notify and rt.store.pending_reports() == []
    for session in rt.store.sessions():
        assert not [t for role, t in await _texts(client, session.id)
                    if role == "user" and t and t.startswith("[Notification: sub agent finished]")]


async def test_child_finishing_during_failed_handoff_delivers_to_old_session(env):
    rt, client, providers, workspace = env
    child_gate = asyncio.Event()
    providers["parent"] = DeltaScripted([])
    providers["child"] = DeltaScripted([[Text("late result")]], gate=child_gate)
    parent = await _start_parent(client, workspace)
    providers["parent"].replies = [[_call("c1", agent="helper", prompt="work", wait=False, title="Worker")],
                                   [Text("started")]]
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns and rt.turns, "the parent turn to end with the child running")
    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    summary_started = asyncio.Event()
    summary_fail = asyncio.Event()
    original = providers["parent"].stream

    async def failing(req):
        last = "".join(p.text for p in req.messages[-1].parts if isinstance(p, Text))
        if "Write that handoff" in last:
            summary_started.set()
            await summary_fail.wait()
            raise ProviderError("summary failed")
        async for event in original(req):
            yield event

    providers["parent"].stream = failing
    providers["parent"].replies = [[Text("thank")]]
    task = asyncio.ensure_future(client.post(f"/api/session/{parent['id']}/handoff"))
    await summary_started.wait()
    child_gate.set()
    await until(lambda: child["id"] not in rt.turns, "the child did not finish into deferral")
    summary_fail.set()
    response = await task
    assert response.status_code >= 400
    await _idle(rt)
    notices = [t for role, t in await _texts(client, parent["id"])
               if role == "user" and t and t.startswith("[Notification: sub agent finished]")]
    assert len(notices) == 1 and notices[0].endswith("late result")
    assert rt.store.pending_reports() == []
    assert rt.store.session(child["id"]).report_pending == 0


async def test_repeated_handoffs_carry_or_drop_owned_children(env):
    rt, client, providers, workspace = env
    gate = asyncio.Event()
    providers["parent"] = DeltaScripted([])
    providers["child"] = DeltaScripted([[Text("first")], [Text("after")]], gate=gate)
    parent = await _start_parent(client, workspace)
    providers["parent"].replies = [
        [_call("c1", agent="helper", prompt="keep", wait=False, title="Keep"),
         _call("c2", agent="helper", prompt="drop", wait=False, title="Drop")],
        [Text("started")],
    ]
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await until(lambda: parent["id"] not in rt.turns and len(rt.store.children(parent["id"])) == 2
                and all(c.id in rt.turns for c in rt.store.children(parent["id"])),
                "the parent turn to end with both children running")
    children = {c["title"]: c for c in (await client.get(f"/api/session/{parent['id']}/children")).json()}
    keep, drop = children["Keep"], children["Drop"]
    providers["parent"].replies = [
        [Text(f"## Goal\nA\n\nCarry sub agents: {keep['id']}, {drop['id']}.")],
        [Text("B continued")],
    ]
    response = await client.post(f"/api/session/{parent['id']}/handoff")
    assert response.status_code == 201, response.text
    b = response.json()["session"]
    await until(lambda: b["id"] not in rt.turns, "B continuation did not finish")
    assert {c.id for c in rt._owned_children(b["id"])} == {keep["id"], drop["id"]}
    providers["parent"].replies = [
        [Text(f"## Goal\nB\n\nCarry sub agents: {keep['id']}.")],
        [Text("C continued")],
    ]
    response = await client.post(f"/api/session/{b['id']}/handoff")
    assert response.status_code == 201, response.text
    c = response.json()["session"]
    await until(lambda: c["id"] not in rt.turns, "C continuation did not finish")
    assert drop["id"] not in rt.turns
    assert rt.store.turns_for_session(drop["id"])[-1]["status"] == "interrupted"
    assert rt.store.session(drop["id"]).carried_to is None
    assert rt.store.session(keep["id"]).carried_to == c["id"]
    assert rt.store.session(keep["id"]).report_to == c["id"]
    assert [child.id for child in rt._owned_children(c["id"])] == [keep["id"]]
    assert keep["id"] in rt._list_children(c["id"]) and drop["id"] not in rt._list_children(c["id"])
    with pytest.raises(runtime_module.ToolError, match="not a sub agent"):
        await rt._message_child(c["id"], {"session": drop["id"], "message": "x"})
    c_text = (await client.get(f"/api/session/{c['id']}/message")).json()[0]["parts"][0]["text"]
    assert f'{drop["id"]} (helper, "Drop", running → interrupted)' in c_text
    providers["parent"].replies.append([Text("thank")])
    gate.set()
    await _idle(rt)
    notices = [t for role, t in await _texts(client, c["id"])
               if role == "user" and t and t.startswith("[Notification: sub agent finished]")]
    assert len(notices) == 1 and notices[0].endswith("first")
    assert not [t for role, t in await _texts(client, b["id"])
                if role == "user" and t and t.startswith("[Notification: sub agent finished]")]
    assert not [t for role, t in await _texts(client, parent["id"])
                if role == "user" and t and t.startswith("[Notification: sub agent finished]")]
    providers["parent"].replies.append([Text("thanks again")])
    assert "was idle; started a new turn" in await rt._message_child(
        c["id"], {"session": keep["id"], "message": "next"})
    await _idle(rt)
    notices = [t for role, t in await _texts(client, c["id"])
               if role == "user" and t and t.startswith("[Notification: sub agent finished]")]
    assert len(notices) == 2 and notices[0].endswith("first") and notices[1].endswith("after")


async def test_child_auto_handoff_by_tokens_continues_and_reports_once(env, monkeypatch):
    rt, client, providers, workspace = env
    monkeypatch.setattr(runtime_module.Runtime, "background_requests", True)
    providers["parent"] = Scripted([[_call("c1", agent="helper", prompt="work", wait=False, title="Worker")],
                                    [Text("started")], [Text("noted")]])
    providers["child"] = UsageScripted(
        [[Text("first answer")], [Text("## Goal\nContinue the work")], [Text("continued answer")]],
        usages=[350000, 5, 5])
    parent = await _start_parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)

    children = (await client.get(f"/api/session/{parent['id']}/children")).json()
    old = next(c for c in children if c["continued_from"] is None)
    cont = next(c for c in children if c["continued_from"] == old["id"])
    assert old["state"] == "handed_off" and old["continued_to"] == cont["id"]
    assert cont["parent_id"] == parent["id"] and cont["parent_call_id"] is None
    assert cont["continued_from"] == old["id"] and cont["state"] is None
    assert old["parent_call_id"] == "c1"
    assert old["carried_to"] is None and cont["carried_to"] is None
    cont_messages = rt.store.messages(cont["id"])
    assert cont_messages[0].delivery == "handoff"
    text = "".join(p.text for p in cont_messages[0].message.parts if isinstance(p, Text))
    assert text.startswith(f"[Handoff from session {old['id']}]") and "Continue the work" in text
    assert "Carry sub agents: none" not in text
    continue_at = next(i for i, m in enumerate(cont_messages)
                       if "".join(p.text for p in m.message.parts if isinstance(p, Text))
                       == "Continue the task from the handoff above.")
    assert cont_messages[continue_at].message.role == "user"
    tail = cont_messages[1:continue_at]
    assert tail and [m.origin for m in tail] == ["handoff_tail"] * len(tail)
    assert tail[0].notices == ({"kind": "handoff_tail", "from": old["id"], "turns": 1, "steps": 1},)
    assert [m.message.role for m in tail] == ["user", "assistant"]
    assert any(isinstance(p, Text) and p.text == "first answer"
               for m in tail if m.message.role == "assistant" for p in m.message.parts)
    assert any(isinstance(p, Text) and p.text == "continued answer"
               for m in cont_messages if m.message.role == "assistant" for p in m.message.parts)
    old_texts = ["".join(p.text for p in m.message.parts if isinstance(p, Text)) for m in rt.store.messages(old["id"])]
    assert not any("Continue the task from the handoff" in t or "first answer" in t and t.startswith("Sub agent")
                   for t in old_texts)
    [child] = rt._owned_children(parent["id"])
    assert child.id == cont["id"]
    assert rt._owned_child(parent["id"], old["id"]).id == cont["id"]
    parent_messages = (await client.get(f"/api/session/{parent['id']}/message")).json()
    notices = [p["text"] for m in parent_messages if m["role"] == "user" for p in m["parts"]
               if p.get("text", "").startswith("[Notification: sub agent finished]")]
    assert len(notices) == 1 and "continued answer" in notices[0]
    assert not any("first answer" in p.get("text", "") for m in parent_messages for p in m["parts"])
    assert not any("Continue the task from the handoff" in p.get("text", "") or "## Goal" in p.get("text", "")
                   for m in parent_messages for p in m["parts"])


async def test_child_auto_handoff_by_percent_and_ignores_forks(env, monkeypatch):
    rt, client, providers, workspace = env
    monkeypatch.setattr(runtime_module.Runtime, "background_requests", True)

    async def window(model):
        return 1000

    rt.window_for = window
    providers["parent"] = Scripted([[_call("c1", agent="helper", prompt="work", wait=False)],
                                    [Text("started")], [Text("noted")]])
    providers["child"] = UsageScripted(
        [[Text("old answer")], [Text("## Goal\nP")], [Text("after handoff")]],
        usages=[600, 5, 5])
    parent = await _start_parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)
    children = (await client.get(f"/api/session/{parent['id']}/children")).json()
    assert len(children) == 2 and any(c["continued_from"] for c in children)
    old = next(c for c in children if c["continued_from"] is None)
    cont = next(c for c in children if c["continued_from"] == old["id"])
    assert old["state"] == "handed_off" and rt._owned_child(parent["id"], old["id"]).id == cont["id"]

    # Under the percent threshold (and far below the token limit): no handoff.
    providers["parent"] = Scripted([[_call("c2", agent="helper", prompt="small", wait=False)],
                                    [Text("started")], [Text("noted")]])
    providers["child"] = UsageScripted([[Text("small answer")]], usages=[500])
    before = len(rt.store.sessions())
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "more"})
    await _idle(rt)
    assert len(rt.store.sessions()) == before + 1
    small = rt.store.children(parent["id"])[-1]
    assert rt.session_json(small)["continued_to"] is None
    assert rt.session_json(small)["state"] is None

    # A fork never hands off even with huge usage and automatic handoffs enabled.
    providers["parent"] = UsageScripted([[Text("fork answer")]], usages=[500000])
    fork = await rt._fork(rt.session(parent["id"]), "explore", title="Fork", call_id="f1")
    rt.prompt(fork.id, "explore")
    await _idle(rt)
    assert rt.session_json(rt.session(fork.id))["continued_to"] is None
    assert rt.session_json(rt.session(fork.id))["state"] is None
    assert len(rt.store.sessions()) == before + 2
    with pytest.raises(ValueError, match="fork"):
        await rt.handoff(fork.id)


async def test_waited_child_handoff_returns_the_continuation_report_once(env, monkeypatch):
    rt, client, providers, workspace = env
    monkeypatch.setattr(runtime_module.Runtime, "background_requests", True)
    providers["parent"] = Scripted([[_call("c1", agent="helper", prompt="work", wait=True, title="Worker")],
                                    [Text("parent done")]])
    providers["child"] = UsageScripted(
        [[Text("old answer")], [Text("## Goal\nKeep going")], [Text("continued answer")]],
        usages=[350000, 5, 5])
    parent = await _start_parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)

    children = (await client.get(f"/api/session/{parent['id']}/children")).json()
    old = next(c for c in children if c["continued_from"] is None)
    cont = next(c for c in children if c["continued_from"] == old["id"])
    assert old["state"] == "handed_off"
    messages = (await client.get(f"/api/session/{parent['id']}/message")).json()
    reports = [p["output"] for m in messages if m["role"] == "tool" for p in m["parts"]
               if p.get("type") == "tool_result" and f"Sub agent {cont['id']}" in p.get("output", "")]
    assert len(reports) == 1
    assert reports[0].startswith(f"Sub agent {cont['id']} (agent helper) finished.\n\ncontinued answer")
    assert not any("old answer" in p.get("output", "") for m in messages for p in m["parts"])
    assert not any(p.get("text", "").startswith("[Notification: sub agent finished]")
                   for m in messages if m["role"] == "user" for p in m["parts"])


async def test_message_session_with_the_old_child_id_reaches_the_continuation(env, monkeypatch):
    rt, client, providers, workspace = env
    monkeypatch.setattr(runtime_module.Runtime, "background_requests", True)
    providers["parent"] = Scripted([[_call("c1", agent="helper", prompt="work", wait=False, title="Worker")],
                                    [Text("started")], [Text("noted")]])
    child_provider = UsageScripted(
        [[Text("old answer")], [Text("## Goal\nKeep going")], [Text("after handoff")], [Text("followed")]],
        usages=[350000, 5, 5, 5])
    providers["child"] = child_provider
    parent = await _start_parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)
    children = (await client.get(f"/api/session/{parent['id']}/children")).json()
    old = next(c for c in children if c["continued_from"] is None)
    cont = next(c for c in children if c["continued_from"] == old["id"])
    providers["parent"].replies.append([Text("followed up")])

    result = await rt._message_child(parent["id"], {"session": old["id"], "message": "follow up"})
    assert f"Sub agent {cont['id']}" in result and "was idle; started a new turn" in result
    assert old["id"] not in rt._list_children(parent["id"]) and cont["id"] in rt._list_children(parent["id"])
    inspected = rt._inspect_child(parent["id"], {"session": old["id"]})
    assert inspected.startswith(cont["id"])
    await _idle(rt)
    texts = await _texts(client, cont["id"])
    assert ("user", "follow up") in texts and ("assistant", "followed") in texts
    notices = [t for role, t in await _texts(client, parent["id"])
               if role == "user" and t and t.startswith("[Notification: sub agent finished]")]
    assert len(notices) == 2 and "followed" in notices[-1]


async def test_depth_two_child_hands_off_and_depth_one_parent_gets_one_report(env, monkeypatch):
    rt, client, providers, workspace = env
    await _depth_workspace(workspace, providers)
    monkeypatch.setattr(runtime_module.Runtime, "background_requests", True)
    providers["parent"].replies = [[_call("c1", agent="build", prompt="mid task", wait=True, title="Mid")],
                                   [Text("root done")]]
    providers["mid"].replies = [[_call("g1", agent="quick", prompt="deep task", wait=True, title="Deep")],
                                [Text("mid done")]]
    providers["deep"] = UsageScripted(
        [[Text("deep answer")], [Text("## Goal\nDeep")], [Text("deep continued")]],
        usages=[350000, 5, 5])
    root = await _start_parent(client, workspace)
    await client.post(f"/api/session/{root['id']}/prompt", json={"text": "go"})
    await _idle(rt)

    [build] = rt.store.children(root["id"])
    children = rt.store.children(build.id)
    old = next(c for c in children if c.continued_from is None)
    cont = next(c for c in children if c.continued_from == old.id)
    assert old.parent_id == build.id and cont.parent_id == build.id and cont.parent_call_id is None
    assert rt.session_json(old)["state"] == "handed_off"
    build_reports = [p.output for m in rt.store.messages(build.id) for p in m.message.parts
                     if isinstance(p, ToolResult) and p.output.startswith("Sub agent ")]
    assert len(build_reports) == 1 and cont.id in build_reports[0] and "deep continued" in build_reports[0]
    root_reports = [p.output for m in rt.store.messages(root["id"]) for p in m.message.parts
                    if isinstance(p, ToolResult) and p.output.startswith("Sub agent ")]
    assert len(root_reports) == 1 and "mid done" in root_reports[0]
    assert "deep continued" not in root_reports[0]


async def test_restart_delivers_the_continuation_pending_route_once(tmp_path, monkeypatch):
    from nexus.bus import Bus
    from nexus.runtime import Runtime

    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    workspace = tmp_path / "proj"
    workspace.mkdir()
    provider = Scripted([[Text("ack")], [Text("ack again")]])
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    monkeypatch.setattr(runtime_module, "connected", lambda: ["codex"])
    db = tmp_path / "nexus.db"
    store = Store(db)
    project, _ = store.project_for_path(str(workspace))
    root = store.create_session(project, title="root", agent="orchestrate", model="scripted/parent")
    old = store.create_session(project, title="worker", agent="helper", model="scripted/child", parent=root,
                               parent_call_id="c1", launched_by="agent")
    store.append_message(old.id, Message("assistant", (Text("old answer"),)))
    cont = store.create_session(project, title="worker", agent="helper", model="scripted/child", parent=root,
                                continued_from=old.id, launched_by="agent")
    store.append_handoff(cont.id, Message("user", (Text(f"[Handoff from session {old.id}]\n\n## Goal\nX"),)))
    store.append_message(cont.id, Message("assistant", (Text("continued answer"),)))
    store.set_report_pending(cont.id, root.id)
    store.close()

    rt = Runtime(remembering(Store(db), "scripted/parent"), Bus())
    rt.recover()
    await _idle(rt)
    assert rt.store.session(cont.id).report_pending == 0 and rt.store.pending_reports() == []
    notices = [p.text for m in rt.store.messages(root.id) for p in m.message.parts
               if isinstance(p, Text) and p.text.startswith("[Notification: sub agent finished]")]
    assert len(notices) == 1 and "continued answer" in notices[0]
    assert rt.store.continuation_of(old.id) == cont.id
    rt.store.close()

    rt = Runtime(remembering(Store(db), "scripted/parent"), Bus())
    rt.recover()
    assert not rt.notify
    notices = [p.text for m in rt.store.messages(root.id) for p in m.message.parts
               if isinstance(p, Text) and p.text.startswith("[Notification: sub agent finished]")]
    assert len(notices) == 1
    rt.store.close()

@pytest.mark.parametrize("wait", [False, True])
async def test_child_handoff_mid_turn_after_a_step_crosses_350k(env, monkeypatch, wait):
    rt, client, providers, workspace = env
    monkeypatch.setattr(runtime_module.Runtime, "background_requests", True)
    if wait:
        parent_replies = [[_call("c1", agent="helper", prompt="work", wait=True, title="Worker")],
                          [Text("parent done")]]
    else:
        parent_replies = [[_call("c1", agent="helper", prompt="work", wait=False, title="Worker")],
                          [Text("started")], [Text("noted")]]
    providers["parent"] = Scripted(parent_replies)
    child_provider = UsageScripted(
        [
            [_tool_call("s1", "bash", command="true")],
            [_tool_call("s2", "bash", command="true")],
            [_tool_call("s3a", "bash", command="true"), _tool_call("s3b", "bash", command="true")],
            [Text("## Goal\nContinue the work")],
            [Text("continued answer")],
        ],
        usages=[10, 10, 350000, 5, 5],
    )
    providers["child"] = child_provider
    parent = await _start_parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)

    children = (await client.get(f"/api/session/{parent['id']}/children")).json()
    old = next(c for c in children if c["continued_from"] is None)
    cont = next(c for c in children if c["continued_from"] == old["id"])
    assert old["state"] == "handed_off" and old["continued_to"] == cont["id"]
    assert cont["parent_id"] == parent["id"] and cont["parent_call_id"] is None
    old_turn = rt.store.turns_for_session(old["id"])[-1]
    assert old_turn["ended"]["stop"] == "handoff"
    assert len(child_provider.requests) == 5  # three steps, summary, continuation; no fourth old-child request
    old_messages = rt.store.messages(old["id"])
    assert [m.message.role for m in old_messages] == ["user", "assistant", "tool", "assistant", "tool", "assistant", "tool"]
    step3_results = old_messages[-1].message.parts
    assert len(step3_results) == 2 and all(isinstance(p, ToolResult) for p in step3_results)
    assert not any("continued answer" in "".join(p.text for p in m.message.parts if isinstance(p, Text))
                   for m in old_messages if m.message.role == "assistant")
    cont_messages = rt.store.messages(cont["id"])
    assert cont_messages[0].delivery == "handoff"
    continue_at = next(i for i, m in enumerate(cont_messages)
                       if m.message.role == "user" and "".join(p.text for p in m.message.parts if isinstance(p, Text))
                       == "Continue the task from the handoff above.")
    tail = cont_messages[1:continue_at]
    assert tail and all(m.origin == "handoff_tail" for m in tail)
    assert tail[0].notices == ({"kind": "handoff_tail", "from": old["id"], "turns": 1, "steps": 3},)
    assert [m.message.role for m in tail] == ["user", "assistant", "tool", "assistant", "tool", "assistant", "tool"]
    assert all(isinstance(p, ToolResult) for p in tail[-1].message.parts)
    assert tail[-1].message.parts == step3_results
    assert cont_messages[continue_at].notices == ()
    assert any(isinstance(p, Text) and p.text == "continued answer"
               for m in cont_messages if m.message.role == "assistant" for p in m.message.parts)
    parent_messages = (await client.get(f"/api/session/{parent['id']}/message")).json()
    if wait:
        reports = [p["output"] for m in parent_messages if m["role"] == "tool" for p in m["parts"]
                   if p.get("type") == "tool_result" and f"Sub agent {cont['id']}" in p.get("output", "")]
        assert len(reports) == 1 and "continued answer" in reports[0]
        assert not any(p.get("text", "").startswith("[Notification: sub agent finished]")
                       for m in parent_messages if m["role"] == "user" for p in m["parts"])
    else:
        notices = [p["text"] for m in parent_messages if m["role"] == "user" for p in m["parts"]
                   if p.get("text", "").startswith("[Notification: sub agent finished]")]
        assert len(notices) == 1 and cont["id"] in notices[0] and "continued answer" in notices[0]
    assert not any("## Goal" in p.get("text", "") or "Continue the task from the handoff" in p.get("text", "")
                   for m in parent_messages for p in m["parts"])
