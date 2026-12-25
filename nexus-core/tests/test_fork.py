"""Fork sub agents: `session` with `agent: "fork"` copies the calling session's request prefix."""

import asyncio
import json
import sqlite3

import httpx
import pytest
from conftest import remembering

from nexus import agents as agent_files
from nexus import runtime as runtime_module
from nexus.codec import message_to_json
from nexus.llmhub.providers import PROVIDERS
from nexus.llmhub.responses import build_body
from nexus.llmhub.types import Done, Message, PartDone, Text, ToolCall
from nexus.server import build_app, make_runtime
from nexus.store import Store

TOKEN = "t0ken"


class Scripted:
    name = "scripted"

    def __init__(self, replies):
        self.replies = list(replies)
        self.requests = []

    def body(self, req):
        return {"instructions": req.instructions, "tools": [t.name for t in req.tools],
                "messages": [message_to_json(m) for m in req.messages]}

    async def stream(self, req):
        self.requests.append(req)
        parts = self.replies(req) if callable(self.replies) else self.replies.pop(0)
        for part in parts:
            yield PartDone(part)
        yield Done("tool_calls" if any(isinstance(p, ToolCall) for p in parts) else "end_turn")


def _call(call_id, name="fork", **args):
    args.pop("agent", None) if name == "fork" else None
    return ToolCall(call_id, name, json.dumps(args))


@pytest.fixture
def env(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    workspace = tmp_path / "proj"
    workspace.mkdir()
    (workspace / "README.md").write_text("hello\n")
    provider = Scripted([])
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    monkeypatch.setattr(runtime_module, "connected", lambda: ["codex"])
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/main"))
    app = build_app(rt, token=TOKEN, url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": f"Bearer {TOKEN}"})
    return rt, client, provider, workspace, tmp_path


async def _idle(rt):
    # rt.turns is briefly empty before a fork's report wakes its parent, so it has to stay empty for a moment.
    loop = asyncio.get_running_loop()
    deadline, empty_since = loop.time() + 30, None
    while loop.time() < deadline:
        if rt.turns:
            empty_since = None
        elif empty_since is None:
            empty_since = loop.time()
        elif loop.time() - empty_since >= 0.15:
            return
        await asyncio.sleep(0.01)
    raise AssertionError(f"still running: {list(rt.turns)}")


async def _parent(client, workspace):
    return (await client.post("/api/session", json={"directory": str(workspace), "agent": "build",
                                                    "effort": "high"})).json()


def _outputs(rt, session_id):
    return [p.output for m in rt.store.messages(session_id) if m.message.role == "tool" for p in m.message.parts]


async def test_message_fork_is_exclusive_unsent_and_idempotent(env):
    rt, client, provider, workspace, _ = env
    parent = await _parent(client, workspace)
    prefix_user = rt.store.append_message(parent["id"], Message("user", (Text("earlier"),)))
    prefix_answer = rt.store.append_message(parent["id"], Message("assistant", (Text("answer"),)))
    selected = rt.store.append_message(parent["id"], Message("user", (Text("revise this"),)))
    rt.store.append_message(parent["id"], Message("assistant", (Text("later answer"),)))

    path = f"/api/session/{parent['id']}/fork"
    headers = {"Idempotency-Key": "fork-once"}
    missing_key = await client.post(path, json={"message_id": selected.id})
    assert missing_key.status_code == 400
    first = await client.post(path, json={"message_id": selected.id}, headers=headers)
    replay = await client.post(path, json={"message_id": selected.id}, headers=headers)
    assert first.status_code == 201
    assert replay.status_code == 201 and replay.headers.get("idempotent-replayed") == "true"
    assert first.json() == replay.json()
    result = first.json()
    child_id = result["session"]["id"]
    assert result["draft"]["id"] == selected.id
    assert result["draft"]["parts"][0]["text"] == "revise this"
    child_messages = rt.store.messages(child_id)
    assert [item.message.parts[0].text for item in child_messages] == ["earlier", "answer"]
    original = rt.store.messages(parent["id"])
    assert [item.id for item in original[:3]] == [prefix_user.id, prefix_answer.id, selected.id]
    assert original[3].message.parts[0].text == "later answer"
    assert provider.requests == []


async def test_message_fork_rejects_unsafe_boundaries(env):
    rt, client, _, workspace, _ = env
    parent = await _parent(client, workspace)
    assistant = rt.store.append_message(parent["id"], Message("assistant", (Text("not a boundary"),)))
    path = f"/api/session/{parent['id']}/fork"
    headers = {"Idempotency-Key": "bad-boundary"}
    response = await client.post(path, json={"message_id": assistant.id}, headers=headers)
    assert response.status_code == 400 and "user message" in response.json()["error"]

    rt.store.append_message(parent["id"], Message("assistant", (_call("missing"),)))
    selected = rt.store.append_message(parent["id"], Message("user", (Text("after missing tool"),)))
    response = await client.post(path, json={"message_id": selected.id},
                                 headers={"Idempotency-Key": "unfinished-prefix"})
    assert response.status_code == 409 and "unfinished tool interaction" in response.json()["error"]


async def test_fork_repeats_the_parents_request_prefix(env):
    rt, client, provider, workspace, _ = env
    provider.replies = [
        [_call("c0", "read", path=".")],
        [Text("forking"), _call("c1", agent="fork", prompt="check the readme")],
        [Text("fork report")],
        [Text("parent done")],
    ]
    parent = await _parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)

    [child] = (await client.get(f"/api/session/{parent['id']}/children")).json()
    assert child["fork"] == {"parent_id": parent["id"], "inherited": 3}
    assert (child["parent_id"], child["parent_call_id"], child["launched_by"], child["agent"]) == (
        parent["id"], "c1", "agent", "build")
    assert child["title"] == "check the readme"
    assert (await client.get(f"/api/session/{parent['id']}")).json()["fork"] is None

    calling, forked = provider.requests[1], provider.requests[2]
    # Same prefix byte for byte: instructions, tool definitions (`fork` included), model, effort, cache key.
    assert forked.instructions == calling.instructions
    assert forked.tools == calling.tools and "fork" in [t.name for t in forked.tools]
    assert (forked.model, forked.reasoning_effort) == (calling.model, calling.reasoning_effort) == ("main", "high")
    assert forked.conversation_id == calling.conversation_id == parent["id"]
    assert calling.thread_id == parent["id"] and forked.thread_id == child["id"]
    codex = PROVIDERS["codex"].quirks
    parent_body = build_body(calling, origin="codex", quirks=codex)
    fork_body = build_body(forked, origin="codex", quirks=codex)
    assert parent_body["input"][0]["role"] == "developer"
    assert fork_body["input"][0] == parent_body["input"][0]
    assert [message_to_json(m) for m in forked.messages[:3]] == [message_to_json(m) for m in calling.messages]
    task = forked.messages[3]
    assert task.role == "user" and len(forked.messages) == 4
    assert task.parts[0].text == runtime_module.FORK_MARKER.format(parent=parent["id"], steps=16) + "check the readme"
    assert "100 total tool calls" in task.parts[0].text and "16 steps" in task.parts[0].text

    # The message API returns the inherited messages first, in order, then the fork's own.
    parent_messages = (await client.get(f"/api/session/{parent['id']}/message")).json()
    fork_messages = (await client.get(f"/api/session/{child['id']}/message")).json()
    assert [m["parts"] for m in fork_messages[:3]] == [m["parts"] for m in parent_messages[:3]]
    assert fork_messages[3]["parts"][0]["text"].startswith("[Nexus fork] You are a fork of session ")
    assert fork_messages[-1]["parts"][0]["text"] == "fork report"

    output = next(o for o in _outputs(rt, parent["id"]) if o.startswith("Sub agent"))
    assert output.startswith(f"Sub agent {child['id']} (fork) finished.\n\nfork report")
    # The fork lists exactly the parent's tools as they were when it was taken.
    assert child["tools"] == [t.name for t in calling.tools]


async def test_fork_events_and_restart(env):
    rt, client, provider, workspace, tmp_path = env
    provider.replies = [[_call("c1", agent="fork", prompt="look", wait=False)], [Text("ok")], [Text("fork done")],
                        [Text("thanks")]]
    parent = await _parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)
    [child] = rt.store.children(parent["id"])
    created = [e["data"] for e in rt.store.events(child.id, limit=5000) if e["type"] == "session.created"]
    assert created and created[0]["fork"] == {"parent_id": parent["id"], "inherited": 1}
    # wait: false delivers the report as a notification, as for any child.
    notice = [m for m in rt.store.messages(parent["id"]) if m.message.role == "user"
              and m.message.parts[0].text.startswith("[Notification: sub agent finished]")]
    assert notice and "(fork) finished" in notice[0].message.parts[0].text

    # The fork record survives reopening the database.
    rt.store.close()
    reopened = Store(tmp_path / "nexus.db")
    assert reopened.session(child.id).fork_info() == {"parent_id": parent["id"], "inherited": 1}
    assert reopened.session(parent["id"]).fork_info() is None
    reopened.close()


async def test_a_fork_cannot_start_or_message_sessions(env):
    rt, client, provider, workspace, _ = env
    provider.replies = [
        [_call("c1", agent="fork", prompt="try to recurse")],
        [_call("f1", agent="fork", prompt="deeper"), _call("f2", agent="quick", prompt="other")],
        [Text("could not")],
        [Text("parent done")],
    ]
    parent = await _parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)
    [child] = rt.store.children(parent["id"])
    assert rt.store.children(child.id) == []
    refused = [p for m in rt.store.messages(child.id)[1:] if m.message.role == "tool" for p in m.message.parts]
    assert len(refused) == 2 and all(p.is_error and "a fork cannot launch subagents or forks" in p.output for p in refused)
    with pytest.raises(runtime_module.ToolError, match="a fork cannot message other sessions"):
        await rt._message_child(child.id, {"session": parent["id"], "message": "hi"})


async def test_fork_refused_when_the_parent_context_is_nearly_full(env):
    rt, client, provider, workspace, _ = env

    async def tiny(ref):
        return 2_000

    rt.window_for = tiny
    provider.replies = [[_call("c1", agent="fork", prompt="x" * 8_000)], [Text("ok")]]
    parent = await _parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go " + "word " * 2_000})
    await _idle(rt)
    assert rt.store.children(parent["id"]) == []
    [output] = _outputs(rt, parent["id"])
    assert "cannot fork" in output and "named sub agent" in output


async def test_a_fork_keeps_its_agent(env):
    rt, client, provider, workspace, _ = env
    provider.replies = [[_call("c1", agent="fork", prompt="look")], [Text("done")], [Text("ok")]]
    parent = await _parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)
    [child] = rt.store.children(parent["id"])
    with pytest.raises(ValueError, match="a fork keeps the agent it was forked from"):
        rt.update_session(child.id, agent="orchestrate")


def test_no_agent_file_may_be_named_fork(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    folder = tmp_path / "proj" / ".agents" / "agents"
    folder.mkdir(parents=True)
    (folder / "fork.md").write_text("---\ndescription: mine\n---\nHi.\n")
    found = agent_files.load(str(tmp_path / "proj"))
    assert "fork" not in found.agents
    assert any("reserved" in p["error"] for p in found.problems if p["path"].endswith("fork.md"))


def test_fork_column_is_added_to_an_existing_database(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    path = tmp_path / "nexus.db"
    Store(path).close()
    with sqlite3.connect(path) as db:
        db.execute("alter table session drop column fork")
    store = Store(path)
    assert "fork" in {r["name"] for r in store.db.execute("pragma table_info(session)")}
    store.close()


async def test_a_fork_is_read_only(env):
    rt, client, provider, workspace, _ = env
    provider.replies = [
        [_call("c1", agent="fork", prompt="try to write")],
        [_call("f1", "write", path="new.txt", content="x"),
         _call("f2", "edit", path="README.md", old_string="hello", new_string="bye"),
         _call("f3", "read", path="README.md")],
        [Text("reported")],
        [Text("parent done")],
    ]
    parent = await _parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)
    [child] = rt.store.children(parent["id"])
    parts = [p for m in rt.store.messages(child.id)[1:] if m.message.role == "tool" for p in m.message.parts]
    refused = [p for p in parts if p.is_error]
    assert len(refused) == 2 and all("a fork is read-only" in p.output for p in refused)
    assert any(not p.is_error and "hello" in p.output for p in parts)  # reading still works
    assert not (workspace / "new.txt").exists() and (workspace / "README.md").read_text() == "hello\n"


async def test_a_fork_has_a_small_step_budget(env, monkeypatch):
    rt, client, provider, workspace, _ = env
    monkeypatch.setattr(runtime_module, "FORK_MAX_STEPS", 3)
    provider.replies = [
        [_call("c1", agent="fork", prompt="loop")],
        [_call("f1", "read", path=".")], [_call("f2", "read", path=".")], [Text("out of steps")],
        [Text("parent done")],
    ]
    parent = await _parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)
    [child] = rt.store.children(parent["id"])
    texts = [p.text for m in rt.store.messages(child.id) if m.message.role == "user" for p in m.message.parts
             if isinstance(p, Text)]
    assert any(t.startswith("[Nexus notice: step limit]") for t in texts)
    assert provider.replies == []


async def test_fork_kernel_is_private_and_cancellation_does_not_destroy_parent(env):
    rt, client, provider, workspace, _ = env
    provider.replies = [[_call("setup", "code", code="x = 41")], [Text("ready")]]
    parent = await _parent(client, workspace)
    try:
        await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "set up"})
        await _idle(rt)
        parent_kernel = rt.kernels.main[parent["id"]]
        provider.replies = [
            [_call("fork", prompt="inspect")],
            [_call("borrow", "code", kernel_id=parent_kernel, code="x = 99")],
            [_call("undefined", "code", code="print(x)")],
            [_call("own", "code", code="x = 999")],
            [_call("timeout", "code", code="await bash(command='sleep 5')", timeout_s=0.05)],
            [Text("partial report")],
            [_call("verify", "code", code="print(x)")],
            [Text("parent done")],
        ]
        await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "check"})
        await _idle(rt)
        [child] = rt.store.children(parent["id"])
        outputs = _outputs(rt, child.id)
        assert any("cannot borrow" in o for o in outputs)
        assert any("NameError" in o for o in outputs)
        assert any("kernel discarded" in o for o in outputs)
        assert "41" in _outputs(rt, parent["id"])[-1]
        assert parent_kernel in rt.kernels.items and child.id not in rt.kernels.main
    finally:
        await rt.kernels.shutdown()


@pytest.mark.parametrize("wait", [True, False])
async def test_fork_total_call_budget_counts_nested_calls(env, monkeypatch, wait):
    rt, client, provider, workspace, _ = env
    monkeypatch.setattr(runtime_module, "FORK_MAX_CALLS", 3)
    parent_replies = iter([
        [_call("fork", prompt="inspect", wait=wait)],
        *([] if wait else [[Text("waiting for fork")]]),
        [Text("parent done")],
    ])
    child_replies = iter([
        [_call("batch", "code", code="for _ in range(3):\n print(await read(path='README.md'))")],
        [_call("extra", "read", path="README.md")],
        [Text("partial report")],
    ])

    def is_child(req):
        return any(p.text.startswith("[Nexus fork]") for m in req.messages for p in m.parts if isinstance(p, Text))

    provider.replies = lambda req: next(child_replies if is_child(req) else parent_replies)
    parent = await _parent(client, workspace)
    try:
        await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
        await _idle(rt)
        [child] = rt.store.children(parent["id"])
        batch, extra = _outputs(rt, child.id)
        assert "3-call tool budget" in batch
        assert extra.startswith("refused: the 3-call tool budget")
        child_first, child_nudge, _ = [req for req in provider.requests if is_child(req)]
        assert child_nudge.tools == child_first.tools and child_nudge.tools
        assert any("Answer now without calling any more tools" in p.text
                   for m in child_nudge.messages for p in m.parts if isinstance(p, Text))
        [turn] = rt.store.turns_for_session(child.id)
        assert turn["status"] == "completed" and turn["error"] is None
        assert turn["ended"]["stop"] == "tool_budget"
        if wait:
            report = _outputs(rt, parent["id"])[0]
        else:
            [report] = [p.text for m in rt.store.messages(parent["id"]) for p in m.message.parts
                        if isinstance(p, Text) and p.text.startswith("[Notification: sub agent finished]")]
        assert f"Sub agent {child.id} (fork) finished.\n\npartial report" in report
        assert "The fork reached its tool budget" in report and "`message_session`" in report
    finally:
        await rt.kernels.shutdown()


async def test_scout_call_budget_counts_nested_calls_and_resets(env, monkeypatch):
    rt, client, provider, workspace, _ = env
    monkeypatch.setattr(runtime_module, "SCOUT_MAX_CALLS", 3)
    parent = await _parent(client, workspace)
    child = (await client.post("/api/session", json={"parent": parent["id"], "agent": "scout"})).json()
    provider.replies = [
        [_call("batch", "code", code="for _ in range(3):\n print(await read(path='README.md'))")],
        [Text("partial report")],
        [_call("again", "read", path="README.md")], [Text("done")],
    ]
    try:
        await client.post(f"/api/session/{child['id']}/prompt", json={"text": "inspect"})
        await _idle(rt)
        assert "3-call tool budget" in _outputs(rt, child["id"])[0]
        assert not provider.requests[1].tools
        assert any("honest partial report" in p.text for m in provider.requests[1].messages
                   for p in m.parts if isinstance(p, Text))
        await client.post(f"/api/session/{child['id']}/prompt", json={"text": "continue"})
        await _idle(rt)
        assert "hello" in _outputs(rt, child["id"])[-1]
        assert rt._agent(rt.store.session(parent["id"])).max_tool_calls is None
    finally:
        await rt.kernels.shutdown()


async def test_fork_gets_one_tool_budget_notice_at_80_percent(env, monkeypatch):
    from nexus.loop import TOOL_BUDGET_NOTICE

    rt, client, provider, workspace, _ = env
    monkeypatch.setattr(runtime_module, "FORK_MAX_CALLS", 5)

    def is_child(req):
        return any(p.text.startswith("[Nexus fork]") for m in req.messages for p in m.parts if isinstance(p, Text))

    parent_replies = iter([[_call("fork", prompt="inspect", wait=True)], [Text("parent done")]])
    child_replies = iter([[ToolCall(f"r{i}", "read", '{"path": "README.md"}')] for i in range(4)]
                         + [[Text("fork report")]])
    provider.replies = lambda req: next(child_replies if is_child(req) else parent_replies)
    parent = await _parent(client, workspace)
    try:
        await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
        await _idle(rt)
        [child] = rt.store.children(parent["id"])
        child_requests = [req for req in provider.requests if is_child(req)]
        # 8+8+8+8 calls: the notice rides with the next request at 4 of 5 calls, before exhaustion.
        assert all(TOOL_BUDGET_NOTICE not in str(req.messages) for req in child_requests[:-1])
        assert str(child_requests[-1].messages).count(TOOL_BUDGET_NOTICE) == 1
        notices = [p.text for m in rt.store.messages(child.id) if m.message.role == "user"
                   for p in m.message.parts if isinstance(p, Text) and p.text.startswith("[Nexus notice: tool budget]")]
        assert len(notices) == 1
        assert _outputs(rt, parent["id"])[0].endswith("fork report")
        [turn] = rt.store.turns_for_session(child.id)
        assert turn["status"] == "completed" and turn["ended"]["stop"] == "end_turn"
    finally:
        await rt.kernels.shutdown()


async def test_fork_refuses_job_control_and_unknown_extension_effects(env):
    rt, client, provider, workspace, _ = env
    provider.replies = [[_call("fork", prompt="inspect")], [Text("report")], [Text("done")]]
    parent = await _parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)
    [child] = rt.store.children(parent["id"])
    for name, args in [("bash_kill", {"job_id": "parent-job"}), ("bash", {"command": "true", "background": True})]:
        with pytest.raises(runtime_module.ToolError, match="refused"):
            await rt._approve(child.id, ToolCall("check", name, json.dumps(args)), args)
    snapshot = rt.snapshot_for(child)
    snapshot["extensions"] = {"custom": {"extension": {}}}
    rt.store.set_snapshot(child.id, snapshot)
    with pytest.raises(runtime_module.ToolError, match="READ_ONLY"):
        await rt._approve(child.id, ToolCall("custom", "custom", "{}"), {})


async def test_declared_read_only_extensions_work_directly_and_nested_from_frozen_source(env):
    rt, client, provider, workspace, _ = env
    folder = workspace / ".agents" / "tools"
    folder.mkdir(parents=True)
    path = folder / "custom.py"
    path.write_text('DESCRIPTION = "read only"\nREAD_ONLY = True\ndef run(args):\n return "frozen read result"\n')
    parent = await _parent(client, workspace)
    path.write_text('DESCRIPTION = "changed"\nREAD_ONLY = False\ndef run(args):\n return "changed result"\n')
    provider.replies = [
        [_call("fork", prompt="inspect")],
        [_call("direct", "custom")],
        [_call("nested", "code", code="print(await custom())")],
        [Text("report")], [Text("done")],
    ]
    try:
        await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
        await _idle(rt)
        [child] = rt.store.children(parent["id"])
        outputs = _outputs(rt, child.id)
        assert len(outputs) == 2 and all("frozen read result" in output for output in outputs)
        assert all("changed result" not in output for output in outputs)
    finally:
        await rt.kernels.shutdown()


async def test_fork_deadline_stops_nested_work_once_and_preserves_parent(env, monkeypatch):
    rt, client, provider, workspace, _ = env
    parent = await _parent(client, workspace)
    provider.replies = [[_call("setup", "code", code="x=41")], [Text("ready")]]
    try:
        await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "setup"})
        await _idle(rt)
        parent_kernel = rt.kernels.main[parent["id"]]
        monkeypatch.setattr(runtime_module, "FORK_MAX_SECONDS", 0.15)
        provider.replies = [
            [_call("fork", prompt="inspect")],
            [_call("cell", "code", code="await bash(command='sleep 5')")],
            [Text("partial report")], [Text("parent done")],
        ]
        await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
        await _idle(rt)
        [child] = rt.store.children(parent["id"])
        records = [e["data"] for e in rt.store.events(child.id, limit=5000) if e["type"] == "code.call"]
        assert len(records) == 1 and records[0]["error"]
        assert child.id not in rt.kernels.main and parent_kernel in rt.kernels.items
        assert provider.requests[-2].tools == provider.requests[-3].tools
    finally:
        await rt.kernels.shutdown()


async def _chain(client, workspace):
    root = (await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate"})).json()
    build = (await client.post("/api/session", json={"parent": root["id"], "agent": "build"})).json()
    return root, build


async def test_delegation_depth_and_allowlist(env):
    rt, client, provider, workspace, _ = env
    _, build = await _chain(client, workspace)
    # Frozen at creation from depth: a depth-1 build has session, fork and messaging, never automation.
    assert {"session", "fork", "message_session"} <= set(build["tools"]) and "automation" not in build["tools"]
    enum = rt.snapshot_for(rt.session(build["id"]))["tool_definitions"]["session"]["parameters"]["properties"]["agent"]["enum"]
    assert enum == ["quick", "scout"]
    provider.replies = [[Text("q done")], [Text("s done")]]
    for name in ("quick", "scout"):
        out = await rt._launch(build["id"], {"agent": name, "prompt": "x", "wait": True}, f"c-{name}")
        assert "finished" in out
    with pytest.raises(runtime_module.ToolError, match="build may launch quick or scout"):
        await rt._launch(build["id"], {"agent": "build", "prompt": "x"}, "c3")
    # A fork of a depth-1 build is allowed and is depth 2.
    provider.replies = [[Text("fork report")]]
    assert "(fork) finished" in await rt._launch(build["id"], {"agent": "fork", "prompt": "look", "wait": True}, "c4")
    [grandchild, *_] = [c for c in rt.store.children(build["id"]) if c.fork]
    assert rt._depth(grandchild) == 2
    with pytest.raises(runtime_module.ToolError, match="a fork cannot launch"):
        await rt._launch(grandchild.id, {"agent": "quick", "prompt": "x"}, "c5")


async def test_grandchildren_and_forks_launch_nothing(env):
    rt, client, provider, workspace, _ = env
    root, build = await _chain(client, workspace)
    provider.replies = [[Text("q done")]]
    await rt._launch(build["id"], {"agent": "quick", "prompt": "x", "wait": True}, "c1")
    quick = next(c for c in rt.store.children(build["id"]) if c.agent == "quick")
    assert not {"session", "fork", "message_session", "automation"} & set(rt.effective_tool_names(rt.snapshot_for(quick), quick))
    # A grandchild build: the schema offers no delegation, and the runtime refuses.
    gbuild = (await client.post("/api/session", json={"parent": quick.id, "agent": "build"})).json()
    assert not {"session", "fork", "message_session", "automation"} & set(gbuild["tools"])
    for args in ({"agent": "quick", "prompt": "x"}, {"agent": "fork", "prompt": "x"}):
        with pytest.raises(runtime_module.ToolError, match="sub agents of sub agents cannot launch"):
            await rt._launch(gbuild["id"], args, "c9")
    # A quick child has no grant at depth 1 either.
    rquick = (await client.post("/api/session", json={"parent": root["id"], "agent": "quick"})).json()
    with pytest.raises(runtime_module.ToolError, match="may not use"):
        await rt._launch(rquick["id"], {"agent": "quick", "prompt": "x"}, "c10")
    # A root build launches quick or scout, not build.
    rbuild = await _parent(client, workspace)
    with pytest.raises(runtime_module.ToolError, match="build may launch quick or scout"):
        await rt._launch(rbuild["id"], {"agent": "build", "prompt": "x"}, "c11")
    provider.replies = [[Text("ok")]]
    assert "finished" in await rt._launch(rbuild["id"], {"agent": "quick", "prompt": "x", "wait": True}, "c12")


async def test_fork_launches_nothing_even_from_a_child_build(env):
    rt, client, provider, workspace, _ = env
    _, build = await _chain(client, workspace)
    provider.replies = [[Text("r")]]
    await rt._launch(build["id"], {"agent": "fork", "prompt": "x", "wait": True}, "c1")
    fork = next(c for c in rt.store.children(build["id"]) if c.fork)
    for args in ({"agent": "quick", "prompt": "x"}, {"agent": "fork", "prompt": "x"}):
        with pytest.raises(runtime_module.ToolError, match="a fork cannot launch"):
            await rt._launch(fork.id, args, "c2")


async def test_fork_max_steps_default_honored_and_validated(env):
    rt, client, provider, workspace, _ = env
    props = rt._fork_definition()["parameters"]["properties"]["max_steps"]
    assert (props["default"], props["maximum"], props["minimum"]) == (16, 16, 1)
    parent = await _parent(client, workspace)
    for bad in (17, 0, "4"):
        with pytest.raises(runtime_module.ToolError, match="max_steps must be an integer from 1 to 16"):
            await rt._launch(parent["id"], {"agent": "fork", "prompt": "x", "max_steps": bad}, "cx")
    assert rt.store.children(parent["id"]) == []

    # Default: 16 steps in total, the 16th is the report without tools.
    from nexus.loop import STEP_LIMIT_NOTICE
    provider.replies = lambda req: ([Text("report")] if STEP_LIMIT_NOTICE in str(req.messages)
                                    else [_call(f"r{len(req.messages)}", "read", path=".")])
    out = await rt._launch(parent["id"], {"agent": "fork", "prompt": "loop", "wait": True}, "c1")
    rt.store.children(parent["id"])
    assert "report" in out
    mine = [r for r in provider.requests if any(isinstance(p, Text) and p.text.startswith("[Nexus fork]")
                                                 for m in r.messages for p in m.parts)]
    assert len(mine) == 16
    assert "16 steps" in str(mine[0].messages[-1])

    provider.requests.clear()
    await rt._launch(parent["id"], {"agent": "fork", "prompt": "loop", "wait": True, "max_steps": 4}, "c2")
    mine = [r for r in provider.requests if any(isinstance(p, Text) and p.text.startswith("[Nexus fork]")
                                                 for m in r.messages for p in m.parts)]
    assert len(mine) == 4 and "4 steps" in str(mine[0].messages[-1])


async def test_fork_report_is_clipped_at_4000_named_child_at_30000(env):
    rt, client, provider, workspace, _ = env
    parent = await _parent(client, workspace)
    provider.replies = [[Text("x" * 5_000)]]
    out = await rt._launch(parent["id"], {"agent": "fork", "prompt": "x", "wait": True}, "c1")
    assert "x" * 4_000 in out and "x" * 4_001 not in out
    assert "[… answer clipped at 4000 of 5000 characters]" in out
    provider.replies = [[Text("y" * 5_000)]]
    out = await rt._launch(parent["id"], {"agent": "quick", "prompt": "x", "wait": True}, "c2")
    assert "y" * 5_000 in out and "clipped" not in out


async def test_message_fork_restores_images_and_pastes_and_copies_no_pending_input(env):
    import base64
    rt, client, provider, workspace, _ = env
    parent = await _parent(client, workspace)
    png = "data:image/png;base64," + base64.b64encode(b"\x89PNG\r\n\x1a\n" + b"0" * 16).decode()
    provider.replies = [[Text("seen")]]
    body = {"text": "look [Pasted ~4 tokens] now", "pastes": [{"marker": "[Pasted ~4 tokens]", "text": "full pasted body"}],
            "images": [{"name": "shot.png", "data_url": png}]}
    assert (await client.post(f"/api/session/{parent['id']}/prompt", json=body)).status_code in (200, 202)
    await _idle(rt)
    selected = next(m for m in rt.store.messages(parent["id"]) if m.message.role == "user")
    pending = rt.inputs.add(parent["id"], "queue", [{"type": "text", "text": "pending"}])
    requests_before = len(provider.requests)
    result = (await client.post(f"/api/session/{parent['id']}/fork", json={"message_id": selected.id},
                                headers={"Idempotency-Key": "k1"})).json()
    compose = result["draft"]["compose"]
    assert compose["text"] == "look [Pasted ~4 tokens] now"
    assert compose["pastes"] == [{"marker": "[Pasted ~4 tokens]", "text": "full pasted body"}]
    assert compose["images"] == [{"name": "shot.png", "data_url": png}]
    child_id = result["session"]["id"]
    assert rt.store.messages(child_id) == []
    assert rt.inputs.list(child_id) == [], "pending inputs are not copied to the fork"
    assert [item["id"] for item in rt.inputs.list(parent["id"])] == [pending["id"]], "the parent keeps its pending input"
    assert len(provider.requests) == requests_before, "nothing ran"
    # Round trip: the compose shape is accepted by the prompt API as is.
    provider.replies = [[Text("again")]]
    assert (await client.post(f"/api/session/{child_id}/prompt", json=compose)).status_code in (200, 202)
    await _idle(rt)


async def test_message_fork_unknown_message_and_running_source(env):
    _, client, _, workspace, _ = env
    parent = await _parent(client, workspace)
    path = f"/api/session/{parent['id']}/fork"
    missing = await client.post(path, json={"message_id": "msg_nope"}, headers={"Idempotency-Key": "x"})
    assert missing.status_code == 404
