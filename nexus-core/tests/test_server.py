import asyncio
import base64
import json
import os
import subprocess
from importlib.metadata import version

import httpx
import pytest
from conftest import remembering
from waiting import until

from nexus import runtime as runtime_module
from nexus.llmhub.types import Done, PartDone, Text, ToolCall
from nexus.server import build_app, make_runtime
from nexus.store import Store

TOKEN = "t0ken"


class Scripted:
    name = "scripted"

    def __init__(self, replies):
        self.replies = list(replies)

    def body(self, req):
        return {"model": req.model, "messages": len(req.messages), "tools": [t.name for t in req.tools],
                "instructions": req.instructions, "effort": req.reasoning_effort}

    async def stream(self, req):
        parts = self.replies.pop(0)
        for part in parts:
            yield PartDone(part)
        yield Done("tool_calls" if any(isinstance(p, ToolCall) for p in parts) else "end_turn")


@pytest.fixture
def setup(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    provider = Scripted([])
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/m"))
    app = build_app(rt, token=TOKEN, url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test", headers={"authorization": f"Bearer {TOKEN}"})
    workspace = tmp_path / "proj"
    workspace.mkdir()
    return rt, client, provider, workspace


async def _wait_idle(rt, session_id):
    await until(lambda: session_id not in rt.turns, f"turn {session_id} to finish")


async def test_prompt_published_before_catalog_lookup_finishes(setup):
    rt, client, provider, workspace = setup
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    provider.replies = [[Text("done")]]
    started, release = asyncio.Event(), asyncio.Event()

    async def slow_catalog(ref):
        started.set()
        await release.wait()
        return True

    rt.image_input = slow_catalog
    try:
        assert (await client.post(f"/api/session/{sid}/prompt", json={"text": "hello"})).status_code == 202
        await asyncio.wait_for(started.wait(), 5)
        events = rt.store.events(sid)
        assert any(event["type"] == "message.added" for event in events)
        assert sid in rt.turns
    finally:
        release.set()
        await _wait_idle(rt, sid)
        await rt.shutdown()


@pytest.mark.slow("checks the one-second slow context stage diagnostic")
async def test_slow_context_catalog_stage_is_logged(setup, caplog):
    rt, client, _, workspace = setup
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]

    async def slow_window(model):
        await asyncio.sleep(1.01)

    rt.window_for = slow_window
    try:
        assert (await client.get(f"/api/session/{sid}/context")).status_code == 200
        assert "context stage catalog window took" in caplog.text
    finally:
        await rt.shutdown()


async def test_project_picker(setup, monkeypatch):
    from nexus import folder_picker

    _, client, _, workspace = setup
    started, release = asyncio.Event(), asyncio.Event()

    async def pick(directory):
        assert directory == str(workspace)
        started.set()
        await release.wait()
        return str(workspace)

    monkeypatch.setattr(folder_picker, "pick", pick)
    first = asyncio.create_task(client.post("/api/project/pick", json={"directory": str(workspace)}))
    await started.wait()
    conflict = await client.post("/api/project/pick", json={})
    assert conflict.status_code == 409
    assert conflict.json() == {"error": "A folder picker is already open"}
    release.set()
    assert (await first).json() == {"path": str(workspace)}

    async def cancel(directory):
        return None

    monkeypatch.setattr(folder_picker, "pick", cancel)
    assert (await client.post("/api/project/pick", json={})).json() == {"path": None}

    async def unavailable(directory):
        raise folder_picker.PickerUnavailable("No display")

    monkeypatch.setattr(folder_picker, "pick", unavailable)
    response = await client.post("/api/project/pick", json={})
    assert response.status_code == 501 and response.json() == {"error": "No display"}


async def test_retired_ls_keeps_old_snapshot_runnable(setup):
    rt, client, provider, workspace = setup
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    snapshot = rt.store.snapshot(sid)
    assert "ls" not in snapshot["tools"]
    snapshot["granted_tools"].append("ls")
    snapshot["tools"].append("ls")
    definition = {"description": "Old directory listing tool", "parameters": {"type": "object", "properties": {}}}
    snapshot["tool_definitions"]["ls"] = definition
    rt.store.set_snapshot(sid, snapshot)
    provider.replies = [[ToolCall("old-ls", "ls", '{}')], [Text("done")]]
    await client.post(f"/api/session/{sid}/prompt", json={"text": "list files"})
    await _wait_idle(rt, sid)
    messages = (await client.get(f"/api/session/{sid}/message")).json()
    assert any("is a directory" in p.get("output", "") for m in messages for p in m["parts"])
    assert rt.store.snapshot(sid)["tool_definitions"]["ls"] == definition
    await rt.shutdown()


async def test_token_is_required(setup):
    _, client, _, _ = setup
    response = await client.get("/api/info", headers={"authorization": "Bearer wrong"})
    assert response.status_code == 401


async def test_missing_agents_refuses_creation_with_install_diagnostic(setup, monkeypatch, tmp_path):
    from nexus import agents

    _, client, _, workspace = setup
    monkeypatch.setattr(agents, "BUILTIN_DIR", tmp_path / "missing-agents")
    response = await client.post("/api/session", json={"directory": str(workspace)})
    assert response.status_code == 400
    assert "no agent can run as a root session" in response.text
    assert "built-in agents folder is missing" in response.text


async def test_provider_usage_reads_saved_snapshot_and_refreshes_on_post(setup, monkeypatch):
    from nexus import provider_usage

    _, client, _, _ = setup
    calls = 0

    async def fetch():
        nonlocal calls
        calls += 1
        return {"fetched": calls, "providers": [{"id": "codex"}]}

    monkeypatch.setattr(provider_usage, "providers_usage", fetch)
    assert (await client.get("/api/usage")).json() == {"fetched": None, "providers": []}
    assert (await client.post("/api/usage")).json()["fetched"] == 1
    assert (await client.get("/api/usage")).json()["fetched"] == 1
    assert calls == 1


@pytest.fixture
def anonymous_app(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    store = Store(tmp_path / "anon.db")
    try:
        yield build_app(make_runtime(remembering(store, "scripted/m")), token="", url="http://test")
    finally:
        store.close()


async def test_an_anonymous_server_answers_without_a_token(anonymous_app):
    async with httpx.AsyncClient(transport=httpx.ASGITransport(app=anonymous_app), base_url="http://test") as client:
        assert (await client.get("/api/info")).status_code == 200
        # A supplied token is ignored rather than rejected.
        assert (await client.get("/api/info", headers={"authorization": "Bearer anything"})).status_code == 200


async def test_info_reports_the_api_contract_clients_check(setup):
    _, client, _, _ = setup
    info = (await client.get("/api/info")).json()
    assert info["name"] == "nexus" and info["api_version"] == {"major": 1, "minor": 8}
    assert info["version"] == version("nexus10")
    assert set(info) >= {"version", "pid", "home", "url", "log", "retention", "retention_status",
                         "retry", "idempotency"}
    # A daemon started from this checkout runs the code on disk.
    assert info["code_disk"] == info["code"] and info["stale"] is False
    assert info["retention"]["wire_success_seconds"] == 3600
    assert info["retention_status"]["storage"]["events"] >= 0


async def test_info_reports_code_changed_on_disk_as_stale(tmp_path, monkeypatch):
    from nexus import server as server_module

    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    fingerprint = ["a" * 16]
    monkeypatch.setattr(server_module, "source_fingerprint", lambda: fingerprint[0])
    store = Store(tmp_path / "stale.db")
    try:
        app = build_app(make_runtime(remembering(store, "scripted/m")), token="", url="http://test")
        async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test") as client:
            fresh = (await client.get("/api/info")).json()
            assert (fresh["code"], fresh["code_disk"], fresh["stale"]) == ("a" * 16, "a" * 16, False)
            fingerprint[0] = "b" * 16
            stale = (await client.get("/api/info")).json()
            assert (stale["code"], stale["code_disk"], stale["stale"]) == ("a" * 16, "b" * 16, True)
            fingerprint[0] = "a" * 16
            assert (await client.get("/api/info")).json()["stale"] is False
    finally:
        store.close()


async def test_restart_refuses_running_turns_then_forces_them(setup, monkeypatch):
    from nexus import daemon

    rt, client, _, workspace = setup
    spawned = []
    monkeypatch.setattr(daemon, "spawn_restart", lambda: spawned.append(True))
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    rt.store.start_turn(sid)

    refused = await client.post("/api/restart", json={})
    assert refused.status_code == 409
    assert refused.json()["code"] == "turns_running" and refused.json()["turns"] == 1
    assert spawned == []

    accepted = await client.post("/api/restart", json={"force": True})
    assert accepted.status_code == 202
    assert accepted.json() == {"restarting": True, "interrupted": 1}
    await asyncio.sleep(0.3)
    assert spawned == [True]


async def test_restart_with_no_turns_spawns_the_replacement(setup, monkeypatch):
    from nexus import daemon

    _, client, _, _ = setup
    spawned = []
    monkeypatch.setattr(daemon, "spawn_restart", lambda: spawned.append(True))
    accepted = await client.post("/api/restart")
    assert accepted.status_code == 202
    await asyncio.sleep(0.3)
    assert spawned == [True]


async def test_json_responses_are_gzipped_when_the_client_accepts_it(setup):
    _, client, _, _ = setup
    plain = await client.get("/api/info", headers={"accept-encoding": "identity"})
    assert plain.status_code == 200 and "content-encoding" not in plain.headers
    zipped = await client.get("/api/info", headers={"accept-encoding": "gzip"})
    assert zipped.status_code == 200 and zipped.headers["content-encoding"] == "gzip"
    plain_body, zipped_body = plain.json(), zipped.json()
    assert "disk" in plain_body
    plain_body.pop("disk"), zipped_body.pop("disk")  # free space and its reading time move between requests
    assert zipped_body == plain_body


async def test_projects_are_unique_by_path_and_own_sessions(setup):
    _, client, _, workspace = setup
    first = (await client.post("/api/project", json={"path": str(workspace)})).json()
    again = (await client.post("/api/project", json={"path": str(workspace / ".")})).json()
    assert first["id"] == again["id"] and first["name"] == "proj"
    session = (await client.post("/api/session", json={"project": first["id"]})).json()
    assert (session["directory"], session["agent"], session["model"], session["model_source"], session["status"], session["permission"]) == (
        str(workspace.resolve()), "build", "scripted/m", "session", "idle", "allow")
    listed = (await client.get("/api/session", params={"directory": str(workspace)})).json()
    assert [s["id"] for s in listed] == [session["id"]]
    assert (await client.post("/api/project", json={"path": str(workspace / "missing")})).status_code == 400
    assert (await client.get("/api/session/ses_nope")).status_code == 404


async def test_write_in_workspace_needs_no_permission_and_saves_messages(setup):
    rt, client, provider, workspace = setup
    provider.replies = [[ToolCall("c1", "write", '{"path": "x.txt", "content": "hi"}')], [Text("done")]]
    session = (await client.post("/api/session", json={"directory": str(workspace)})).json()
    events = []

    async def collect():
        async for event in rt.bus.subscribe():
            events.append(event)
            if event["type"] == "session.status" and event["data"]["status"] == "idle":
                return

    collector = asyncio.create_task(collect())
    await asyncio.sleep(0)
    assert (await client.post(f"/api/session/{session['id']}/prompt", json={"text": "make x.txt"})).status_code == 202
    await asyncio.wait_for(collector, 5)

    assert (workspace / "x.txt").read_text() == "hi"
    types = [e["type"] for e in events]
    assert types[:2] == ["session.updated", "session.status"]  # title from the first prompt, then busy
    # Inside the session directory, write (and edit) never asks for approval.
    assert "permission.asked" not in types and "tool_end" in types and types[-1] == "session.status"
    messages = (await client.get(f"/api/session/{session['id']}/message")).json()
    assert [m["role"] for m in messages] == ["user", "assistant", "tool", "assistant"]
    assert messages[1]["parts"][0] == {"type": "tool_call", "id": "c1", "name": "write", "arguments": '{"path": "x.txt", "content": "hi"}', "origin": None, "raw": None}
    assert (await client.get(f"/api/session/{session['id']}")).json()["title"] == "make x.txt"
    context = (await client.get(f"/api/session/{session['id']}/context")).json()
    assert (context["model"], context["messages"], context["tools"]) == ("m", 4, ["read", "grep", "glob", "bash", "bash_output", "bash_kill", "edit", "patch", "write", "web_search", "web_fetch", "firecrawl", "ask", "code", "browser_exec", "browser_screenshot", "session", "fork", "automation", "change_session_directory", "worktree", "message_session", "list_session", "inspect_session"])
    assert context["instructions"].startswith("You are an AI agent running in Nexus") and "# Environment" in context["instructions"]


async def test_interrupt_closes_a_waiting_tool_call(setup):
    rt, client, provider, workspace = setup
    provider.replies = [[ToolCall("c1", "bash", '{"command": "true"}')]]
    session = (await client.post("/api/session", json={"directory": str(workspace), "permission": "ask"})).json()
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})
    await until(lambda: rt.pending_approvals(session["id"]), 'rt.pending_approvals(session["id"])')
    assert (await client.post(f"/api/session/{session['id']}/prompt", json={"text": "again"})).status_code == 409
    assert (await client.post(f"/api/session/{session['id']}/interrupt")).status_code == 204
    await _wait_idle(rt, session["id"])
    messages = (await client.get(f"/api/session/{session['id']}/message")).json()
    assert [m["role"] for m in messages] == ["user", "assistant", "tool"]
    assert messages[2]["parts"][0]["is_error"] is True
    events = (await client.get(f"/api/session/{session['id']}/event")).json()["events"]
    replies = [e["data"] for e in events if e["type"] == "permission.replied"]
    assert len(replies) == 1 and replies[0]["outcome"] == "cancelled" and replies[0]["allow"] is False


async def test_unexpected_failure_closes_tool_calls_so_the_next_prompt_is_valid(setup, monkeypatch, caplog):
    """11-12: a turn died mid-tool (full disk), left two calls without results, and every later
    prompt was refused by the provider ("tool_use ids were found without tool_result blocks")."""
    rt, client, provider, workspace = setup
    provider.replies = [[ToolCall("c1", "bash", '{"command": "echo hi"}'), ToolCall("c2", "bash", '{"command": "true"}')],
                        [Text("back")]]
    real = rt.store.mark_tool_finished
    calls = {"n": 0}

    def flaky(*args, **kwargs):
        calls["n"] += 1
        if calls["n"] == 1:
            real(*args, **kwargs)
            raise OSError(28, "No space left on device")
        return real(*args, **kwargs)

    monkeypatch.setattr(rt.store, "mark_tool_finished", flaky)
    session = (await client.post("/api/session", json={"directory": str(workspace)})).json()
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})
    await _wait_idle(rt, session["id"])
    assert "stopped: disk full" in caplog.text and "No space left on device" in caplog.text

    messages = (await client.get(f"/api/session/{session['id']}/message")).json()
    assert [m["role"] for m in messages] == ["user", "assistant", "tool"]
    first, second = messages[2]["parts"]
    assert first["call_id"] == "c1" and "hi" in first["output"]  # the finished result is kept
    assert second["call_id"] == "c2" and second["is_error"] is True
    assert second["output"].startswith("Nexus failed during this turn (the disk was full)")
    turn = rt.store.turns_for_session(session["id"])[-1]
    assert turn["status"] == "failed" and turn["error"]["kind"] == "disk_full"
    assert turn["error"]["message"].startswith("The disk is full") and "Continue" in turn["error"]["message"]
    errors = [e["data"] for e in rt.store.events(session["id"]) if e["type"] == "session.error"]
    assert errors[-1]["kind"] == "disk_full"

    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "continue"})
    await _wait_idle(rt, session["id"])
    roles = [m["role"] for m in (await client.get(f"/api/session/{session['id']}/message")).json()]
    assert roles == ["user", "assistant", "tool", "user", "assistant"]


async def test_project_agent_sets_prompt_tools_model_and_effort(setup):
    _, client, _, workspace = setup
    (workspace / ".agents" / "agents").mkdir(parents=True)
    (workspace / ".agents" / "agents" / "review.md").write_text(
        "---\ndescription: Reviews code\nmodel: scripted/big\neffort: high\ntools: [read]\nsteps: 3\n---\nYou review code.\n")
    (workspace / ".agents" / "agents" / "broken.md").write_text("no frontmatter here")
    found = (await client.get("/api/agent", params={"directory": str(workspace)})).json()
    assert {a["name"]: a["source"] for a in found["agents"]} == {
        "build": "builtin", "orchestrate": "builtin", "quick": "builtin", "scout": "builtin", "review": "project"}
    assert found["problems"][0]["path"].endswith("broken.md") and "frontmatter" in found["problems"][0]["error"]

    session = (await client.post("/api/session", json={"directory": str(workspace), "agent": "review"})).json()
    assert (session["model"], session["model_source"], session["effort"], session["effort_source"]) == ("scripted/big", "agent", "high", "agent")
    context = (await client.get(f"/api/session/{session['id']}/context")).json()
    assert (context["model"], context["tools"], context["effort"]) == ("big", ["read", "change_session_directory", "worktree"], "high")
    instructions = context["instructions"]
    assert instructions.startswith("You review code.\n\n# Environment\n")
    assert "# Tools" not in instructions and "`bash`" not in instructions

    session = (await client.post(f"/api/session/{session['id']}/model", json={"model": "scripted/small"})).json()
    assert (session["model"], session["model_source"]) == ("scripted/small", "session")
    session = (await client.post(f"/api/session/{session['id']}/model", json={"model": ""})).json()
    assert session["model_source"] == "agent"
    assert (await client.post(f"/api/session/{session['id']}/agent", json={"agent": "nope"})).status_code == 400
    assert (await client.post("/api/session", json={"directory": str(workspace), "agent": "nope"})).status_code == 400


async def test_session_events_are_stored_and_paged(setup):
    rt, client, provider, workspace = setup
    provider.replies = [[Text("hi")]]
    session = (await client.post("/api/session", json={"directory": str(workspace)})).json()
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "hello"})
    await _wait_idle(rt, session["id"])
    await rt.attention.settle()
    page = (await client.get(f"/api/session/{session['id']}/event")).json()
    types = [e["type"] for e in page["events"] if e["type"] != "session.attention"]  # follows the turn
    assert types[0] == "session.created" and types[-1] == "session.status" and "part_done" in types and not page["more"]
    assert page["counts"]["message.added"] == 2
    first = (await client.get(f"/api/session/{session['id']}/event", params={"limit": 2})).json()
    rest = (await client.get(f"/api/session/{session['id']}/event", params={"after": first["events"][-1]["id"]})).json()
    assert first["more"] and [e["id"] for e in first["events"] + rest["events"]] == [e["id"] for e in page["events"]]
    only = (await client.get(f"/api/session/{session['id']}/event", params={"type": "done,usage"})).json()
    assert {e["type"] for e in only["events"]} == {"done"}
    await client.delete(f"/api/session/{session['id']}")
    assert rt.store.events(session["id"]) == []


async def test_inspector_page_is_static_and_locked_down(setup):
    _, client, _, _ = setup
    response = await client.get("/inspector", headers={"authorization": ""})
    assert response.status_code == 200 and "Session Inspector" in response.text
    assert TOKEN not in response.text
    assert "connect-src 'self'" in response.headers["content-security-policy"]
    # Questions are rendered from the stored events and the pending endpoint.
    assert "question.asked" in response.text and "question.replied" in response.text
    assert "/api/session/${id}/question" in response.text


async def test_code_nested_write_needs_no_approval_and_kernel_api(setup):
    rt, client, provider, workspace = setup
    code = 'await write(path="x.txt", content="hi")\nawait bash(command="sleep 0.5")\nx = 41\nx'
    provider.replies = [[ToolCall("code1", "code", json.dumps({"code": code}))], [Text("done")]]
    session = (await client.post("/api/session", json={"directory": str(workspace), "permission": "ask"})).json()
    sid = session["id"]
    await client.post(f"/api/session/{sid}/prompt", json={"text": "go"})
    pending = await until(lambda: rt.pending_approvals(sid), 'rt.pending_approvals(sid)')
    # The nested write needed no approval; the nested bash still asks.
    assert len(pending) == 1 and pending[0]["tool"] == "bash"
    assert (workspace / "x.txt").read_text() == "hi"
    kid = (await client.get("/api/kernel")).json()[0]["id"]
    assert (await client.delete(f"/api/kernel/{kid}")).status_code == 409
    await client.post(f"/api/session/{sid}/permission/{pending[0]['id']}", json={"reply": "allow"})
    await _wait_idle(rt, sid)
    events = (await client.get(f"/api/session/{sid}/event")).json()["events"]
    assert [e["data"]["tool"] for e in events if e["type"] == "permission.asked"] == ["bash"]
    calls = [e["data"] for e in events if e["type"] == "code.call"]
    write_call = next(call for call in calls if call["tool"] == "write")
    assert write_call["parent_call_id"] == "code1" and write_call["output"].startswith("created")
    details = (await client.get(f"/api/kernel/{kid}")).json()
    assert details["cell_count"] == 1 and details["variables"][0]["name"] == "x"
    summary = (await client.get("/api/kernel", params={"summary": "1"})).json()[0]
    assert summary["cell_count"] == 1 and "cells" not in summary
    await client.delete(f"/api/session/{sid}")
    assert (await client.get(f"/api/kernel/{kid}")).status_code == 200
    assert (await client.delete(f"/api/kernel/{kid}")).status_code == 204
    assert (await client.get(f"/api/kernel/{kid}")).status_code == 404
    await rt.shutdown()


async def test_code_child_is_private_and_can_share_a_kernel_explicitly(setup):
    rt, client, provider, workspace = setup
    parent = (await client.post("/api/session", json={"directory": str(workspace)})).json()
    provider.replies = [[ToolCall("c1", "code", '{"code": "x = 41"}')], [Text("ok")]]
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "set x"})
    await _wait_idle(rt, parent["id"])
    [parent_kernel] = (await client.get("/api/kernel")).json()
    child = (await client.post("/api/session", json={"parent": parent["id"], "agent": "build"})).json()
    provider.replies = [[ToolCall("c2", "code", '{"code": "x + 1"}')], [Text("42")]]
    await client.post(f"/api/session/{child['id']}/prompt", json={"text": "read x"})
    await _wait_idle(rt, child["id"])
    kernels = (await client.get("/api/kernel")).json()
    assert len(kernels) == 2
    own = next(k for k in kernels if k["created_by"] == child["id"])
    assert "NameError" in own["cells"][0]["error"]
    assert own["users"] == [child["id"]]
    provider.replies = [[ToolCall("c3", "code", json.dumps({"code": "x + 1", "kernel_id": parent_kernel["id"]}))],
                        [Text("42")]]
    await client.post(f"/api/session/{child['id']}/prompt", json={"text": "share explicitly"})
    await _wait_idle(rt, child["id"])
    kernel = (await client.get(f"/api/kernel/{parent_kernel['id']}")).json()
    assert kernel["cell_count"] == 2 and kernel["cells"][1]["value"] == "42"
    assert set(kernel["users"]) == {parent["id"], child["id"]}
    await rt.shutdown()


async def test_code_in_a_child_uses_the_child_approval_and_events(setup):
    rt, client, provider, workspace = setup
    parent = (await client.post("/api/session", json={"directory": str(workspace), "permission": "ask"})).json()
    child = (await client.post("/api/session", json={"parent": parent["id"], "agent": "build", "permission": "ask"})).json()
    provider.replies = [[ToolCall("cc1", "code", json.dumps({"code": 'await bash(command="printf kid > child.txt")'}))],
                        [Text("done")]]
    await client.post(f"/api/session/{child['id']}/prompt", json={"text": "go"})
    pending = await until(lambda: rt.pending_approvals(child["id"]), 'rt.pending_approvals(child["id"])')
    [request] = pending
    assert request["session_id"] == child["id"] and request["tool"] == "bash"
    assert request["call_id"] == "cc1:1:1"
    assert not rt.pending_approvals(parent["id"])
    await client.post(f"/api/session/{child['id']}/permission/{request['id']}", json={"reply": "allow"})
    await _wait_idle(rt, child["id"])
    assert (workspace / "child.txt").read_text() == "kid"
    events = (await client.get(f"/api/session/{child['id']}/event")).json()["events"]
    call = next(e["data"] for e in events if e["type"] == "code.call")
    cell = next(e["data"] for e in events if e["type"] == "code.cell")
    assert call["parent_call_id"] == "cc1" and cell["session_id"] == child["id"]
    [kernel] = (await client.get("/api/kernel")).json()
    assert kernel["users"] == [child["id"]] and kernel["created_by"] == child["id"]
    await rt.shutdown()


async def test_saved_tool_reference_stops_working_when_the_session_disables_it(setup):
    rt, client, provider, workspace = setup
    session = (await client.post("/api/session", json={"directory": str(workspace), "permission": "allow"})).json()
    sid = session["id"]
    provider.replies = [[ToolCall("s1", "code", '{"code": "saved = write"}')], [Text("ok")]]
    await client.post(f"/api/session/{sid}/prompt", json={"text": "save it"})
    await _wait_idle(rt, sid)
    await client.patch(f"/api/session/{sid}", json={"disabled_tools": ["write"]})
    provider.replies = [[ToolCall("s2", "code", json.dumps({
        "code": 'try:\n    await saved(path="forbidden", content="no")\nexcept RuntimeError as e:\n    print(e)'}))],
        [Text("done")]]
    await client.post(f"/api/session/{sid}/prompt", json={"text": "use it"})
    await _wait_idle(rt, sid)
    messages = (await client.get(f"/api/session/{sid}/message")).json()
    outputs = [p["output"] for m in messages for p in m["parts"] if p["type"] == "tool_result" and "kernel" in p["output"]]
    assert ("unavailable" in outputs[-1] or "not defined" in outputs[-1]) and "write" in outputs[-1]
    assert not (workspace / "forbidden").exists()
    await rt.shutdown()


async def test_disabled_tools_roundtrip_and_context(setup):
    rt, client, _, workspace = setup
    session = (await client.post('/api/session', json={
        'directory': str(workspace), 'disabled_tools': ['bash', 'write', 'bash']})).json()
    sid = session['id']
    assert session['disabled_tools'] == ['bash', 'write']
    assert session['tools'] == ['read', 'grep', 'glob', 'edit', 'patch', 'web_search', 'web_fetch', 'firecrawl', 'ask', 'code', 'browser_exec', 'browser_screenshot', 'session', 'fork', 'automation', 'change_session_directory', 'worktree', 'message_session', 'list_session', 'inspect_session']
    assert rt.store.session(sid).disabled() == {'bash', 'write'}
    context = (await client.get(f'/api/session/{sid}/context')).json()
    assert context['tools'] == session['tools']
    assert '`bash`' not in context['instructions'] and '`write`' not in context['instructions']
    patched = (await client.patch(f'/api/session/{sid}', json={'disabled_tools': []})).json()
    assert patched['disabled_tools'] == [] and 'bash' in patched['tools']
    assert (await client.get(f'/api/session/{sid}')).json()['tools'] == patched['tools']
    one_off = (await client.patch(f'/api/session/{sid}', json={'disabled_tools': ['bash_output']})).json()
    assert 'bash_output' not in one_off['tools'] and 'bash' in one_off['tools'] and 'bash_kill' in one_off['tools']
    await client.patch(f'/api/session/{sid}', json={'disabled_tools': []})
    for names in (['missing'], 'bash', [1]):
        for method, url in ((client.post, '/api/session'), (client.patch, f'/api/session/{sid}')):
            response = await method(url, json={'directory': str(workspace), 'disabled_tools': names})
            assert response.status_code == 400
            if names == ['missing']:
                assert 'known:' in response.json()['error']


async def test_disabled_tool_cannot_run_inside_code(setup):
    rt, client, provider, workspace = setup
    session = (await client.post('/api/session', json={
        'directory': str(workspace), 'permission': 'allow', 'disabled_tools': ['write']})).json()
    provider.replies = [[ToolCall('c1', 'code', json.dumps({'code': 'await write(path="forbidden", content="no")'}))],
                        [Text('done')]]
    try:
        await client.post(f"/api/session/{session['id']}/prompt", json={'text': 'go'})
        await _wait_idle(rt, session['id'])
        messages = (await client.get(f"/api/session/{session['id']}/message")).json()
        output = next(p['output'] for m in messages for p in m['parts'] if p['type'] == 'tool_result')
        assert 'write' in output and 'Error' in output
        assert not (workspace / 'forbidden').exists()
    finally:
        await rt.shutdown()


async def test_no_tools_and_disabled_direct_call(setup):
    rt, client, provider, workspace = setup
    probe = (await client.post('/api/session', json={'directory': str(workspace), 'agent': 'orchestrate'})).json()
    names = [t['name'] if isinstance(t, dict) else t for t in probe['tools']]
    session = (await client.post('/api/session', json={
        'directory': str(workspace), 'agent': 'orchestrate', 'disabled_tools': names})).json()
    sid = session['id']
    assert session['tools'] == []
    context = (await client.get(f'/api/session/{sid}/context')).json()
    assert context['tools'] == [] and 'No tools are available' in context['instructions']
    assert all(f'- `{name}`:' not in context['instructions'] for name in names)
    provider.replies = [[ToolCall('c1', 'bash', '{"command": "touch forbidden"}')], [Text('done')]]
    await client.post(f'/api/session/{sid}/prompt', json={'text': 'go'})
    await _wait_idle(rt, sid)
    messages = (await client.get(f'/api/session/{sid}/message')).json()
    result = next(p for m in messages for p in m['parts'] if p['type'] == 'tool_result')
    assert result['is_error'] and not (workspace / 'forbidden').exists()
    assert not rt.pending_approvals(sid)


async def test_background_bash_notice_output_api_and_session_delete(setup):
    rt, client, provider, workspace = setup
    session = (await client.post('/api/session', json={'directory': str(workspace), 'permission': 'allow'})).json()
    sid = session['id']
    provider.replies = [
        [ToolCall('b1', 'bash', json.dumps({'command': 'printf hello; sleep 0.3; printf world', 'background': True}))],
        [Text('started')],
        [Text('noticed')],
    ]
    await client.post(f'/api/session/{sid}/prompt', json={'text': 'start one'})
    await _wait_idle(rt, sid)
    [job] = (await client.get('/api/bash')).json()
    jid = job['id']
    async def finished():
        return (await client.get(f'/api/bash/{jid}')).json()['status'] != 'running'

    await until(finished, "the background job to finish")
    current = (await client.get(f'/api/bash/{jid}')).json()
    assert current['status'] == 'done' and current['output'] == 'helloworld'

    # The finish notice is context, and wakes an idle session.
    async def noticed():
        messages = (await client.get(f'/api/session/{sid}/message')).json()
        return any('→ Background Shell Done:' in (p.get('text') or '') for m in messages for p in m['parts'])

    await until(noticed, "the finish notice")
    await _wait_idle(rt, sid)
    messages = (await client.get(f'/api/session/{sid}/message')).json()
    notice = next(p['text'] for m in messages for p in m['parts'] if '→ Background Shell Done:' in (p.get('text') or ''))
    assert jid in notice and 'helloworld' in notice

    # bash_output is a task tool and reads the retained output.
    provider.replies = [[ToolCall('o1', 'bash_output', json.dumps({'job_id': jid}))], [Text('read')]]
    await client.post(f'/api/session/{sid}/prompt', json={'text': 'read it'})
    await _wait_idle(rt, sid)
    messages = (await client.get(f'/api/session/{sid}/message')).json()
    result = next(p['output'] for m in messages for p in m['parts'] if p['type'] == 'tool_result' and 'helloworld' in p['output'])
    assert jid in result and 'done' in result

    # Deleting the session stops its running job and removes the job record with the session.
    provider.replies = [[ToolCall('k1', 'bash', json.dumps({'command': 'sleep 5', 'background': True}))], [Text('started')]]
    await client.post(f'/api/session/{sid}/prompt', json={'text': 'start a long one'})
    await _wait_idle(rt, sid)
    [running] = [j for j in (await client.get('/api/bash')).json() if j['status'] == 'running']
    await client.delete(f'/api/session/{sid}')
    assert (await client.get(f"/api/bash/{running['id']}")).status_code == 404
    with pytest.raises(ProcessLookupError):
        os.kill(running['pid'], 0)
    await rt.shutdown()


async def test_bash_kill_tool_stops_a_job(setup):
    rt, client, provider, workspace = setup
    session = (await client.post('/api/session', json={'directory': str(workspace), 'permission': 'allow'})).json()
    sid = session['id']
    provider.replies = [[ToolCall('b1', 'bash', json.dumps({'command': 'sleep 5', 'background': True}))], [Text('started')]]
    await client.post(f'/api/session/{sid}/prompt', json={'text': 'start a long one'})
    await _wait_idle(rt, sid)
    [job] = [j for j in (await client.get('/api/bash')).json() if j['status'] == 'running']
    provider.replies = [[ToolCall('k1', 'bash_kill', json.dumps({'job_id': job['id']}))], [Text('killed')], [Text('noticed')]]
    await client.post(f'/api/session/{sid}/prompt', json={'text': 'stop it'})
    await _wait_idle(rt, sid)
    current = (await client.get(f"/api/bash/{job['id']}")).json()
    assert current['status'] == 'killed'
    async def killed_notice():
        messages = (await client.get(f'/api/session/{sid}/message')).json()
        return any('→ Background Shell Done:' in (p.get('text') or '') and 'killed' in (p.get('text') or '') for m in messages for p in m['parts'])

    await until(killed_notice, "the killed notice")
    await _wait_idle(rt, sid)
    messages = (await client.get(f'/api/session/{sid}/message')).json()
    outputs = [p['output'] for m in messages for p in m['parts'] if p['type'] == 'tool_result' and job['id'] in p['output']]
    assert 'killed' in outputs[-1]
    await rt.shutdown()


async def test_code_cell_can_start_and_read_a_background_job(setup):
    rt, client, provider, workspace = setup
    session = (await client.post('/api/session', json={'directory': str(workspace), 'permission': 'allow'})).json()
    sid = session['id']
    code = ('import asyncio\n'
            'started = await bash(command="printf out; sleep 0.2", background=True)\n'
            'job_id = started.split()[3]\n'
            'await asyncio.sleep(0.4)\n'
            'await bash_output(job_id=job_id)\n')
    provider.replies = [[ToolCall('j1', 'code', json.dumps({'code': code}))], [Text('done')], [Text('noticed')]]
    await client.post(f'/api/session/{sid}/prompt', json={'text': 'go'})
    await _wait_idle(rt, sid)
    messages = (await client.get(f'/api/session/{sid}/message')).json()
    result = next(p['output'] for m in messages for p in m['parts'] if p['type'] == 'tool_result' and 'job_' in p['output'])
    assert 'out' in result and 'done' in result
    [job] = (await client.get('/api/bash')).json()
    assert job['status'] == 'done' and job['session_id'] == sid
    await rt.shutdown()


async def test_bash_job_tools_never_ask(setup):
    rt, _, _, _ = setup
    for name in ("bash_output", "bash_kill"):
        assert await rt._approve("ses_missing", ToolCall("c", name, "{}"), {}) is True


def test_disabled_tools_persist_and_migrate(tmp_path):
    path = tmp_path / 'migration.db'
    store = Store(path)
    project, _ = store.project_for_path(str(tmp_path))
    session = store.create_session(project, title='Persist', agent='build', disabled_tools=['bash'])
    store.close()
    store = Store(path)
    assert store.session(session.id).disabled() == {'bash'}
    # Simulate the immediately preceding schema, preserving an existing session.
    store.db.execute('alter table session drop column disabled_tools')
    store.close()
    store = Store(path)
    assert store.session(session.id).disabled() == set()
    store.close()


async def test_project_file_browsing_confines_paths_and_rejects_binary(setup, tmp_path):
    _, client, _, workspace = setup
    (workspace / "hello.txt").write_text("hello", encoding="utf-8")
    (workspace / "binary").write_bytes(b"a\0b")
    (workspace / "escape").symlink_to(tmp_path, target_is_directory=True)
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    base = f"/api/project/{project['id']}"
    listing = (await client.get(base + "/files")).json()
    assert {e["name"]: e["kind"] for e in listing["entries"]}["escape"] == "symlink"
    file = (await client.get(base + "/file", params={"path": "hello.txt"})).json()
    assert file["content"] == "hello" and file["revision"].startswith("sha256:")
    other_workspace = tmp_path / "other"
    other_workspace.mkdir()
    other = (await client.post("/api/project", json={"path": str(other_workspace)})).json()
    other_session = (await client.post("/api/session", json={"project": other["id"]})).json()
    assert (await client.get(base + "/files", params={"session": other_session["id"]})).status_code == 400
    for path in ("../nexus.db", "escape/nexus.db", "/etc/passwd"):
        assert (await client.get(base + "/file", params={"path": path})).status_code == 400
    refused = await client.get(base + "/file", params={"path": "binary"})
    assert refused.status_code == 415 and refused.json()["code"] == "not_text"


async def test_project_file_open_hands_a_confined_regular_file_to_the_system(setup, monkeypatch):
    _, client, _, workspace = setup
    (workspace / "pic.png").write_bytes(b"\x89PNG\0")
    (workspace / "dir").mkdir()
    launched = []
    monkeypatch.setattr("nexus.files.subprocess.Popen", lambda args, **kw: launched.append(args))
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    url = f"/api/project/{project['id']}/file/open"
    done = await client.post(url, params={"path": "pic.png"})
    assert done.status_code == 200 and launched and launched[0][-1] == done.json()["opened"]
    assert done.json()["opened"].endswith("/pic.png")
    launched.clear()
    for path in ("../x", "/etc/passwd", "dir", "missing.bin"):
        assert (await client.post(url, params={"path": path})).status_code in (400, 404)
    assert not launched
    assert (await client.post(url, params={"path": "pic.png"}, headers={"x-forwarded-for": "1.2.3.4"})).status_code == 400


async def test_project_file_open_reveal_shows_files_folders_and_the_root(setup, monkeypatch):
    _, client, _, workspace = setup
    (workspace / "a.txt").write_text("x", encoding="utf-8")
    (workspace / "dir").mkdir()
    launched = []
    monkeypatch.setattr("nexus.files.subprocess.Popen", lambda args, **kw: launched.append(args))
    monkeypatch.setattr("nexus.files.sys.platform", "darwin")
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    url = f"/api/project/{project['id']}/file/open"
    root = str(workspace.resolve())
    done = await client.post(url, params={"path": "a.txt", "reveal": "1"})
    assert done.status_code == 200 and done.json() == {"revealed": root + "/a.txt"}
    assert launched.pop() == ["open", "-R", root + "/a.txt"]
    assert (await client.post(url, params={"path": "dir", "reveal": "1"})).status_code == 200
    assert launched.pop() == ["open", "-R", root + "/dir"]
    assert (await client.post(url, params={"path": "", "reveal": "1"})).json() == {"revealed": root}
    assert launched.pop() == ["open", root]
    monkeypatch.setattr("nexus.files.sys.platform", "linux")
    await client.post(url, params={"path": "a.txt", "reveal": "1"})
    assert launched.pop() == ["xdg-open", root]
    await client.post(url, params={"path": "dir", "reveal": "1"})
    assert launched.pop() == ["xdg-open", root + "/dir"]
    monkeypatch.setattr("nexus.files.sys.platform", "win32")
    await client.post(url, params={"path": "a.txt", "reveal": "1"})
    assert launched.pop() == ["explorer", f"/select,{root}/a.txt"]
    for path in ("../x", "/etc/passwd", "missing"):
        assert (await client.post(url, params={"path": path, "reveal": "1"})).status_code in (400, 404)
    assert not launched
    assert (await client.post(url, params={"reveal": "1"}, headers={"x-forwarded-for": "1.2.3.4"})).status_code == 400


async def test_project_listing_git_names_and_special_files(setup):
    _, client, _, workspace = setup
    process = await asyncio.create_subprocess_exec("git", "init", "-q", str(workspace))
    assert await process.wait() == 0
    (workspace / ".gitignore").write_text("ignored/\n", encoding="utf-8")
    (workspace / "ignored").mkdir()
    (workspace / "ignored" / "a").write_text("x", encoding="utf-8")
    (workspace / "nested").mkdir()
    (workspace / "nested" / "line\nname").write_text("x", encoding="utf-8")
    (workspace / "fifo").unlink(missing_ok=True)
    import os
    os.mkfifo(workspace / "fifo")
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    base = f"/api/project/{project['id']}"
    result = (await client.get(base + "/files")).json()
    entries = {entry["name"]: entry for entry in result["entries"]}
    assert entries["nested"]["git_status"] == "??"
    assert entries["ignored"]["ignored"] and entries[".git"]["ignored"]
    nested = (await client.get(base + "/files", params={"path": "nested"})).json()
    assert nested["entries"][0]["name"] == "line\nname"
    assert nested["entries"][0]["git_status"] == "??"
    from nexus.files import list_directory
    subroot = await list_directory(workspace / "nested", "")
    assert subroot["entries"][0]["git_status"] == "??"
    assert (await client.get(base + "/file", params={"path": "fifo"})).status_code == 400


async def _file_search(client, workspace, query=None, **params):
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    if query is not None:
        params["q"] = query
    return await client.get(f"/api/project/{project['id']}/files/search", params=params)


async def test_file_search_ranks_basename_prefix_then_substring_then_path(setup):
    _, client, _, workspace = setup
    for rel in ("configs/readme.md", "deep/a/b/xconfig.txt", "src/myconfig.py",
                "src/config_loader.py", "config.py"):
        (workspace / rel).parent.mkdir(parents=True, exist_ok=True)
        (workspace / rel).write_text("x", encoding="utf-8")
    response = await _file_search(client, workspace, "CONFIG")
    assert response.status_code == 200
    assert response.json() == {"query": "CONFIG", "paths": [
        "config.py", "src/config_loader.py", "src/myconfig.py",
        "deep/a/b/xconfig.txt", "configs/readme.md"]}


async def test_file_search_directories_have_slash_and_rank_ahead_of_files(setup):
    _, client, _, workspace = setup
    (workspace / "src").mkdir()
    (workspace / "src" / "a.py").write_text("x", encoding="utf-8")
    (workspace / "src.txt").write_text("x", encoding="utf-8")
    plain = (await _file_search(client, workspace, "src")).json()["paths"]
    assert plain == ["src.txt", "src/a.py"]
    with_dirs = (await _file_search(client, workspace, "src", directories="true")).json()
    assert with_dirs["paths"] == ["src/", "src.txt", "src/a.py"]


async def test_file_search_excludes_hidden_symlinked_and_ignored_entries(setup, tmp_path):
    _, client, _, workspace = setup
    process = await asyncio.create_subprocess_exec("git", "init", "-q", str(workspace))
    assert await process.wait() == 0
    (workspace / ".gitignore").write_text("ignored.log\nignored/\n", encoding="utf-8")
    (workspace / "visible.py").write_text("x", encoding="utf-8")
    (workspace / "new.py").write_text("x", encoding="utf-8")
    (workspace / ".hidden.py").write_text("x", encoding="utf-8")
    (workspace / ".dotdir").mkdir()
    (workspace / ".dotdir" / "x.py").write_text("x", encoding="utf-8")
    (workspace / "ignored.log").write_text("x", encoding="utf-8")
    (workspace / "ignored").mkdir()
    (workspace / "ignored" / "y.py").write_text("x", encoding="utf-8")
    (workspace / "link.py").symlink_to(workspace / "visible.py")
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "leak.py").write_text("x", encoding="utf-8")
    (workspace / "escape").symlink_to(outside, target_is_directory=True)
    response = await _file_search(client, workspace, "", directories="1")
    assert response.json()["paths"] == ["new.py", "visible.py"]
    assert (await _file_search(client, workspace, "leak")).json()["paths"] == []


async def test_file_search_session_root_is_relative_to_that_directory(setup):
    _, client, _, workspace = setup
    process = await asyncio.create_subprocess_exec("git", "init", "-q", str(workspace))
    assert await process.wait() == 0
    (workspace / ".gitignore").write_text("*.log\n", encoding="utf-8")
    (workspace / "top.py").write_text("x", encoding="utf-8")
    sub = workspace / "sub"
    sub.mkdir()
    (sub / "a.py").write_text("x", encoding="utf-8")
    (sub / "build.log").write_text("x", encoding="utf-8")
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    session = (await client.post("/api/session", json={"project": project["id"]})).json()
    moved = await client.post(f"/api/session/{session['id']}/directory", json={"directory": str(sub)})
    assert moved.status_code == 200, moved.text
    base = f"/api/project/{project['id']}/files/search"
    scoped = await client.get(base, params={"q": "", "session": session["id"]})
    assert scoped.json()["paths"] == ["a.py"]
    whole = await client.get(base, params={"q": "", "limit": 10})
    assert whole.json()["paths"] == ["top.py", "sub/a.py"]


async def test_file_search_limit_is_capped_and_zero_is_empty(setup):
    _, client, _, workspace = setup
    for index in range(120):
        (workspace / f"f{index:03}.txt").write_text("x", encoding="utf-8")
    assert len((await _file_search(client, workspace, "f", limit=1000)).json()["paths"]) == 100
    assert len((await _file_search(client, workspace, "f")).json()["paths"]) == 30
    assert (await _file_search(client, workspace, "f", limit=0)).json()["paths"] == []


async def test_file_search_rejects_invalid_queries_and_limits(setup):
    _, client, _, workspace = setup
    (workspace / "a.txt").write_text("x", encoding="utf-8")
    for query in ("/abs", "\\back", "../up", "a/../b", "bad\x00", "x" * 257):
        response = await _file_search(client, workspace, query)
        assert response.status_code == 400 and "error" in response.json(), query
    for limit in ("-1", "many", ""):
        response = await _file_search(client, workspace, "a", limit=limit)
        assert response.status_code == 400, limit


async def test_file_search_empty_query_lists_first_visible_paths(setup):
    _, client, _, workspace = setup
    (workspace / "b.txt").write_text("x", encoding="utf-8")
    (workspace / "a").mkdir()
    (workspace / "a" / "z.txt").write_text("x", encoding="utf-8")
    (workspace / "a.txt").write_text("x", encoding="utf-8")
    response = await _file_search(client, workspace)
    assert response.json() == {"query": "", "paths": ["a.txt", "b.txt", "a/z.txt"]}


async def test_session_git_status_and_diff(setup):
    _, client, _, workspace = setup
    for args in (("init", "-q"), ("config", "user.email", "test@example.org"),
                 ("config", "user.name", "Test")):
        process = await asyncio.create_subprocess_exec("git", *args, cwd=workspace)
        assert await process.wait() == 0
    (workspace / "a.txt").write_text("before\n", encoding="utf-8")
    for args in (("add", "a.txt"), ("commit", "-qm", "initial")):
        process = await asyncio.create_subprocess_exec("git", *args, cwd=workspace)
        assert await process.wait() == 0
    (workspace / "a.txt").write_text("after\n", encoding="utf-8")
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    session = (await client.post("/api/session", json={"project": project["id"]})).json()
    base = f"/api/session/{session['id']}/git"
    status = (await client.get(base)).json()
    assert status["changes"][0]["path"] == "a.txt"
    assert status["changes"][0]["added"] == 1 and status["changes"][0]["removed"] == 1
    diff = (await client.get(base + "/diff", params={"path": "a.txt"})).json()
    assert "+after" in diff["unstaged"] and diff["staged"] == ""
    assert (await client.get(base + "/diff", params={"path": "../a.txt"})).status_code == 400


async def test_default_permission_runs_bash_without_a_wait(setup):
    rt, client, provider, workspace = setup
    provider.replies = [[ToolCall("b1", "bash", '{"command": "printf allowed"}')], [Text("done")]]
    session = (await client.post('/api/session', json={'directory': str(workspace)})).json()
    await client.post(f"/api/session/{session['id']}/prompt", json={'text': 'go'})
    await _wait_idle(rt, session['id'])
    assert session['permission'] == 'allow'
    events = rt.store.events(session['id'])
    assert not any(e['type'] == 'permission.asked' for e in events)
    assert any(e['type'] == 'tool_end' and 'allowed' in e['data']['result']['output'] for e in events)


async def test_image_only_prompt_is_durable_and_replayed(setup):
    from test_images import URL

    rt, client, provider, workspace = setup
    provider.replies = [[Text('a gradient')]]
    session = (await client.post('/api/session', json={'directory': str(workspace)})).json()
    sid = session['id']
    invalid = await client.post(f'/api/session/{sid}/prompt', json={'images': [{'data_url': 'bad'}]})
    assert invalid.status_code == 400 and not rt.store.messages(sid)
    response = await client.post(f'/api/session/{sid}/prompt', json={'images': [{'name': 'shot.png', 'data_url': URL}]})
    assert response.status_code == 202
    await _wait_idle(rt, sid)
    messages = (await client.get(f'/api/session/{sid}/message')).json()
    assert messages[0]['parts'][1]['text'] == '[Image A]'
    image = messages[0]['parts'][2]  # stored by reference (API 1.7): the bytes are served once, on request
    assert image == {'type': 'image', 'name': 'shot.png', 'artifact': image['artifact'], 'mime': 'image/png'}
    served = await client.get(f"/api/artifact/{image['artifact']}")
    assert served.status_code == 200 and served.headers['content-type'] == 'image/png'
    assert served.content == base64.b64decode(URL.partition(',')[2])
    stored = rt.store.messages(sid)[0].message
    assert stored.parts[2].data_url is None
    assert rt.render_media(stored, 'm').parts[2].data_url == URL  # what the provider receives on replay
    assert (await client.get(f'/api/session/{sid}')).json()['title'] == 'Image'


async def test_image_labels_are_stored_in_attachment_order(setup):
    from test_images import URL

    rt, client, provider, workspace = setup
    provider.replies = [[Text('done')]]
    sid = (await client.post('/api/session', json={'directory': str(workspace)})).json()['id']
    result = await client.post(f'/api/session/{sid}/prompt', json={
        'text': 'Compare [Image A] and [Image B]',
        'images': [{'name': 'first.png', 'data_url': URL}, {'name': 'second.png', 'data_url': URL}],
    })
    assert result.status_code == 202
    await _wait_idle(rt, sid)
    parts = rt.store.messages(sid)[0].message.parts
    assert [(parts[1].text, parts[2].name), (parts[3].text, parts[4].name)] == [
        ('[Image A]', 'first.png'), ('[Image B]', 'second.png')]


async def _summary_events(client, session_id):
    events = (await client.get(f"/api/session/{session_id}/event", params={"type": "turn.summary"})).json()
    return [e["data"] for e in events["events"]]


async def test_turn_summaries_shape_order_and_errors(setup):
    rt, client, provider, workspace = setup
    provider.replies = [[ToolCall("c1", "read", '{"path": "."}')], [Text("done")], [Text("again")]]
    session = (await client.post("/api/session", json={"directory": str(workspace)})).json()
    sid = session["id"]
    await client.post(f"/api/session/{sid}/prompt", json={"text": "look"})
    await _wait_idle(rt, sid)
    await client.post(f"/api/session/{sid}/prompt", json={"text": "more"})
    await _wait_idle(rt, sid)

    page = (await client.get(f"/api/session/{sid}/turn")).json()
    assert set(page) == {"turns", "more_before", "more_after", "floor", "usage"}
    first, second = page["turns"]
    assert first["started"] <= second["started"]
    assert (first["status"], first["steps"], first["stop"], first["ended"], first["recovery"]) == (
        "completed", 2, "end_turn", {"stop": "end_turn", "steps": 2}, "none")
    assert first["start_seq"] == 0 and second["start_seq"] == 4
    assert [(r["step"], r["model"], r["stop"], r["usage"]) for r in first["requests"]] == [
        (1, "scripted/m", "tool_calls", None), (2, "scripted/m", "end_turn", None)]
    messages = (await client.get(f"/api/session/{sid}/message")).json()
    assert [r["message_id"] for r in first["requests"]] == [messages[1]["id"], messages[3]["id"]]
    assert first["requests"][0]["attempts"] == [{
        "n": 1, "status": "completed", "delay": None, "error": None, "usage": None,
        "started": first["requests"][0]["attempts"][0]["started"],
        "finished": first["requests"][0]["attempts"][0]["finished"]}]
    [tool] = first["tools"]
    assert (tool["call_id"], tool["name"], tool["state"], tool["is_error"]) == ("c1", "read", "inserted", False)
    assert "output" not in tool and "arguments" not in tool and first["requests"][0]["partial"] is None
    assert (page["more_before"], page["more_after"], page["floor"]) == (False, False, None)
    assert page["usage"] == {"since": None, "models": {}}

    older = (await client.get(f"/api/session/{sid}/turn", params={"before": second["id"]})).json()
    assert [t["id"] for t in older["turns"]] == [first["id"]] and older["more_after"]
    newer = (await client.get(f"/api/session/{sid}/turn", params={"after": first["id"], "limit": 1})).json()
    assert [t["id"] for t in newer["turns"]] == [second["id"]] and not newer["more_after"]
    one = (await client.get(f"/api/session/{sid}/turn", params={"limit": 1})).json()
    assert [t["id"] for t in one["turns"]] == [second["id"]] and one["more_before"]

    assert (await client.get("/api/session/ses_nope/turn")).status_code == 404
    for params in ({"after": "trn_nope"}, {"before": "trn_nope"}, {"limit": "x"}, {"limit": 0},
                   {"after": first["id"], "before": second["id"]}):
        assert (await client.get(f"/api/session/{sid}/turn", params=params)).status_code == 400
    other = (await client.post("/api/session", json={"directory": str(workspace)})).json()
    assert (await client.get(f"/api/session/{other['id']}/turn", params={"after": first["id"]})).status_code == 400


async def test_turn_summary_event_equals_the_turn_entry_for_every_close(setup):
    from nexus.llmhub.types import ProviderError

    rt, client, provider, workspace = setup
    session = (await client.post("/api/session", json={"directory": str(workspace), "permission": "ask"})).json()
    sid = session["id"]
    provider.replies = [[Text("hi")]]
    await client.post(f"/api/session/{sid}/prompt", json={"text": "one"})
    await _wait_idle(rt, sid)

    original = provider.stream

    async def failing(req):
        raise ProviderError("bad request", status=400, phase="response")
        yield  # pragma: no cover

    provider.stream = failing
    await client.post(f"/api/session/{sid}/prompt", json={"text": "two"})
    await _wait_idle(rt, sid)
    provider.stream = original

    provider.replies = [[ToolCall("c1", "bash", '{"command": "true"}')]]
    await client.post(f"/api/session/{sid}/prompt", json={"text": "three"})
    await until(lambda: rt.pending_approvals(sid), 'rt.pending_approvals(sid)')
    assert (await client.post(f"/api/session/{sid}/interrupt")).status_code == 204
    await _wait_idle(rt, sid)

    page = (await client.get(f"/api/session/{sid}/turn")).json()
    assert [t["status"] for t in page["turns"]] == ["completed", "failed", "interrupted"]
    assert await _summary_events(client, sid) == page["turns"]
    events = (await client.get(f"/api/session/{sid}/event")).json()["events"]
    order = [e["type"] for e in events if e["type"] in ("turn.summary", "session.status")
             and e["data"].get("status") != "busy"]
    assert order == ["turn.summary", "session.status"] * 3  # the summary comes before idle


async def test_context_budget_uses_latest_matching_model(setup, monkeypatch):
    from nexus.llmhub import catalog
    from nexus.llmhub.types import Usage

    rt, client, _, workspace = setup
    async def load():
        return {}, "test"
    monkeypatch.setattr(catalog, "load", load)
    monkeypatch.setattr(runtime_module, "split_ref", lambda ref: ("scripted", ref.partition("/")[2]))
    monkeypatch.setattr(catalog, "models_for", lambda data, provider: [type("Model", (), {"id": "m", "context": 1000})()])
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    endpoint = f"/api/session/{sid}/context"
    assert (await client.get(endpoint)).json()["exact"] is False
    turn = rt.store.start_turn(sid)
    request = rt.store.start_request(turn["id"], sid, 1, model="scripted/m")
    rt.store.record_usage(request["id"], None, Usage(input_tokens=123))
    assert {key: (await client.get(endpoint)).json()[key] for key in ("used", "window", "exact")} == {"used": 123, "window": 1000, "exact": True}
    rt.store.start_request(rt.store.start_turn(sid)["id"], sid, 1, model="scripted/m")  # a 429 reports no usage
    assert {key: (await client.get(endpoint)).json()[key] for key in ("used", "exact")} == {"used": 123, "exact": True}
    await client.patch(f"/api/session/{sid}", json={"model": "scripted/other"})
    result = (await client.get(endpoint)).json()
    assert result["exact"] is False and result["window"] is None


async def test_missing_pending_input_is_404(setup):
    _, client, _, workspace = setup
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    path = f"/api/session/{sid}/input/inp_missing"
    assert (await client.delete(path)).status_code == 404
    assert (await client.patch(path, json={"text": "new"})).status_code == 404
    assert (await client.post(path + "/move", json={"before": "inp_other"})).status_code == 404


async def _pending(rt, sid, after=None):
    return (await until(lambda: [a for a in rt.pending_approvals(sid) if a["id"] != after], "an approval to be asked"))[0]


async def test_allow_for_session_covers_the_same_command_only(setup):
    rt, client, provider, workspace = setup
    provider.replies = [[ToolCall("b1", "bash", json.dumps({"command": "echo one"}))],
                        [ToolCall("b2", "bash", json.dumps({"command": "echo one"})),
                         ToolCall("b3", "bash", json.dumps({"command": "echo two"}))], [Text("done")]]
    sid = (await client.post("/api/session", json={"directory": str(workspace), "permission": "ask"})).json()["id"]
    await client.post(f"/api/session/{sid}/prompt", json={"text": "go"})
    first = await _pending(rt, sid)
    assert first["grant"] == "bash: echo one"
    r = await client.post(f"/api/session/{sid}/permission/{first['id']}", json={"reply": "allow", "scope": "session"})
    assert r.status_code == 204
    second = await _pending(rt, sid, first["id"])  # `echo one` ran without asking again; only `echo two` asks
    assert second["args"]["command"] == "echo two"
    assert (await client.get(f"/api/session/{sid}/grant")).json() == {"grants": ["bash: echo one"]}
    await client.post(f"/api/session/{sid}/permission/{second['id']}", json={"reply": "allow"})
    await _wait_idle(rt, sid)
    events = (await client.get(f"/api/session/{sid}/event")).json()["events"]
    replied = [e["data"] for e in events if e["type"] == "permission.replied"]
    assert replied[0]["scope"] == "session" and "scope" not in replied[1]
    assert sum(e["type"] == "permission.asked" for e in events) == 2
    assert (await client.delete(f"/api/session/{sid}/grant")).status_code == 204
    assert (await client.get(f"/api/session/{sid}/grant")).json() == {"grants": []}


async def test_deny_with_a_note_reaches_the_model_and_bad_replies_are_refused(setup):
    rt, client, provider, workspace = setup
    provider.replies = [[ToolCall("b1", "bash", json.dumps({"command": "rm -rf build"}))], [Text("ok")]]
    sid = (await client.post("/api/session", json={"directory": str(workspace), "permission": "ask"})).json()["id"]
    await client.post(f"/api/session/{sid}/prompt", json={"text": "go"})
    ask = await _pending(rt, sid)
    url = f"/api/session/{sid}/permission/{ask['id']}"
    assert (await client.post(url, json={"reply": "deny", "scope": "session"})).status_code == 400
    assert (await client.post(url, json={"reply": "allow", "note": "hm"})).status_code == 400
    assert (await client.post(url, json={"reply": "deny", "note": "use make clean instead"})).status_code == 204
    await _wait_idle(rt, sid)
    result = next(p for m in rt.store.messages(sid) if m.message.role == "tool" for p in m.message.parts)
    assert result.is_error and "use make clean instead" in result.output
    assert rt.session_grants(sid) == []


async def test_switch_cost_warns_only_when_a_cache_would_be_lost(setup):
    rt, client, provider, workspace = setup
    provider.replies = [[Text("hi")]]
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]

    async def cost(**params):
        r = await client.get(f"/api/session/{sid}/switch-cost", params=params)
        assert r.status_code == 200, r.text
        return r.json()

    fresh = await cost(model="scripted/other")
    assert fresh["cache_lost"] is False and fresh["cached_tokens"] is None and fresh["reasons"]
    await client.post(f"/api/session/{sid}/prompt", json={"text": "hello"})
    await _wait_idle(rt, sid)
    with rt.store.db:
        rt.store.db.execute("update turn_request set input_tokens = 900, cached_input_tokens = 800 where session_id = ?", (sid,))
    warned = await cost(model="scripted/other")
    assert warned["cache_lost"] and warned["cached_tokens"] == 800 and "per model" in warned["reasons"][0]
    assert (await cost(model="scripted/m"))["cache_lost"] is False  # the same model keeps it
    assert (await cost())["reasons"] == []
    body = (await client.get("/api/agent")).json()
    agents = body["agents"] if isinstance(body, dict) else body
    other = next(a["name"] for a in agents if a["name"] != rt.session(sid).agent)
    assert (await cost(agent=other))["cache_lost"]


async def test_file_put_needs_the_revision_it_read_and_announces_the_change(setup):
    rt, client, _provider, workspace = setup
    (workspace / "a.txt").write_text("one\n")
    (workspace / "a.txt").chmod(0o755)
    (workspace / "sub").mkdir()
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    url = f"/api/project/{rt.session(sid).project_id}/file"
    read = (await client.get(url, params={"path": "a.txt"})).json()
    put = await client.put(url, params={"path": "a.txt", "session": sid},
                           json={"content": "two\n", "expected_revision": read["revision"]})
    assert put.status_code == 200, put.text
    assert (workspace / "a.txt").read_text() == "two\n" and (workspace / "a.txt").stat().st_mode & 0o777 == 0o755
    assert put.json()["revision"] == (await client.get(url, params={"path": "a.txt"})).json()["revision"]
    stale = await client.put(url, params={"path": "a.txt"}, json={"content": "three\n", "expected_revision": read["revision"]})
    assert stale.status_code == 409 and stale.json()["code"] == "stale_file"
    assert stale.json()["current_revision"] == put.json()["revision"] and (workspace / "a.txt").read_text() == "two\n"
    made = await client.put(url, params={"path": "sub/new.txt"}, json={"content": "hi", "expected_revision": "new"})
    assert made.status_code == 200 and (workspace / "sub" / "new.txt").read_text() == "hi"
    again = await client.put(url, params={"path": "sub/new.txt"}, json={"content": "x", "expected_revision": "new"})
    assert again.status_code == 409
    for path in ("../out.txt", "/etc/x", "missing/dir/f.txt"):
        r = await client.put(url, params={"path": path}, json={"content": "x", "expected_revision": "new"})
        assert r.status_code in (400, 404), (path, r.status_code)
    (workspace / "link").symlink_to(workspace.parent)
    r = await client.put(url, params={"path": "link/escape.txt"}, json={"content": "x", "expected_revision": "new"})
    assert r.status_code in (400, 404) and not (workspace.parent / "escape.txt").exists()
    assert (await client.put(url, params={"path": "a.txt"}, json={"content": "x"})).status_code == 400
    assert not [n.name for n in workspace.iterdir() if n.name.endswith(".tmp")]
    events = (await client.get(f"/api/session/{sid}/event")).json()["events"]
    assert not [e for e in events if e["type"] == "files.changed"]
    # Editor saves invalidate workspace views, never the model's session log.
    changed = list(rt.store.db.execute("select session_id, data from event where type = 'files.changed' order by id"))
    assert all(row["session_id"] is None for row in changed)
    payloads = [json.loads(row["data"]) for row in changed]
    assert [c["path"] for c in payloads] == ["a.txt", "sub/new.txt"]
    assert payloads[0]["revision"] == put.json()["revision"]


async def test_a_file_just_under_one_mib_saves_through_its_json_escape(setup):
    # A 1 MiB file of control characters is about 6 MiB as JSON: the save route
    # allows the envelope more room while the content limit stays at 1 MiB.
    rt, client, _provider, workspace = setup
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    url = f"/api/project/{rt.session(sid).project_id}/file"
    content = "\x01" * (1024 * 1024 - 1)
    put = await client.put(url, params={"path": "escaped.txt"}, json={"content": content, "expected_revision": "new"})
    assert put.status_code == 200, put.text
    assert (workspace / "escaped.txt").read_text() == content
    too_big = await client.put(url, params={"path": "big.txt"}, json={"content": "a" * (1024 * 1024 + 1), "expected_revision": "new"})
    assert too_big.status_code == 400


async def test_shell_command_and_output_join_context_without_a_turn(setup):
    rt, client, _provider, workspace = setup
    sid = (await client.post('/api/session', json={'directory': str(workspace)})).json()['id']
    reply = await client.post(f'/api/session/{sid}/shell', json={'command': 'echo hi; exit 3'})
    assert reply.json()['exit_code'] == 3
    assert sid not in rt.turns
    [message] = (await client.get(f'/api/session/{sid}/message')).json()
    text = json.dumps(message)
    assert '$ echo hi; exit 3' in text and 'hi' in text and 'exit code 3' in text
    assert (await client.post(f'/api/session/{sid}/shell', json={'command': ' '})).status_code >= 400


async def test_project_order_status_and_snapshot_share_one_saved_order(setup):
    _rt, client, _provider, workspace = setup
    made = []
    for name in ("one", "two", "three"):
        path = workspace.parent / name
        path.mkdir()
        made.append((await client.post("/api/project", json={"path": str(path)})).json())
    assert [p["position"] for p in made] == [0, 1, 2]
    ids = [p["id"] for p in made]
    # Move the third before the first, then the first to the end.
    moved = await client.post(f"/api/project/{ids[2]}/move", json={"before": ids[0]})
    assert moved.status_code == 200, moved.text
    assert [p["id"] for p in moved.json()["projects"]] == [ids[2], ids[0], ids[1]]
    assert [p["position"] for p in moved.json()["projects"]] == [0, 1, 2]
    end = await client.post(f"/api/project/{ids[2]}/move", json={"before": None})
    assert [p["id"] for p in end.json()["projects"]] == [ids[0], ids[1], ids[2]]
    listed = (await client.get("/api/project")).json()
    assert [p["id"] for p in listed] == [ids[0], ids[1], ids[2]]
    snapshot = (await client.get("/api/snapshot")).json()
    assert [p["id"] for p in snapshot["projects"]] == [ids[0], ids[1], ids[2]]
    # A single before/after key is required, and the neighbour must exist.
    assert (await client.post(f"/api/project/{ids[0]}/move", json={})).status_code == 400
    assert (await client.post(f"/api/project/{ids[0]}/move", json={"before": "prj_nope"})).status_code == 400
    # Status is stored, published on the project object, and validated.
    patched = await client.patch(f"/api/project/{ids[1]}", json={"status": "passive"})
    assert patched.status_code == 200 and patched.json()["status"] == "passive"
    assert patched.json()["name"] == "two" and patched.json()["revision"] == 2
    inactive = await client.patch(f"/api/project/{ids[2]}", json={"status": "inactive"})
    assert inactive.json()["status"] == "inactive"
    assert (await client.patch(f"/api/project/{ids[2]}", json={"status": "hidden"})).status_code == 400
    assert (await client.patch(f"/api/project/{ids[2]}", json={})).status_code == 400
    assert [p["status"] for p in (await client.get("/api/project")).json()] == ["current", "passive", "inactive"]


async def test_posting_an_inactive_project_path_restores_it_in_place(setup):
    rt, client, _provider, workspace = setup
    made = []
    for name in ("one", "two", "three"):
        path = workspace.parent / name
        path.mkdir()
        made.append((await client.post("/api/project", json={"path": str(path)})).json())
    target = made[1]
    session = (await client.post("/api/session", json={"project": target["id"]})).json()
    inactive = (await client.patch(f"/api/project/{target['id']}", json={"status": "inactive"})).json()
    assert inactive["status"] == "inactive" and inactive["revision"] > target["revision"]
    # The store's lookup alone leaves the row untouched.
    looked_up, created = rt.store.project_for_path(target["path"])
    assert not created and looked_up.status == "inactive" and looked_up.revision == inactive["revision"]
    head = rt.store.log_head()
    restored = await client.post("/api/project", json={"path": target["path"]})
    assert restored.status_code == 200, restored.text
    body = restored.json()
    assert (body["id"], body["status"], body["position"], body["name"]) == (
        target["id"], "current", target["position"], target["name"])
    assert body["revision"] == inactive["revision"] + 1
    assert [p["id"] for p in (await client.get("/api/project")).json()] == [p["id"] for p in made]
    assert [s["id"] for s in (await client.get(f"/api/session?project={target['id']}")).json()] == [session["id"]]
    events = rt.store.replay(head, rt.store.log_head(), 100)
    assert [(e["type"], e["data"]["id"], e["data"]["status"], e["data"]["revision"]) for e in events] == [
        ("project.updated", target["id"], "current", body["revision"])]
    assert events[0]["session_id"] is None


async def test_concurrent_posts_restore_an_inactive_project_once(setup):
    rt, client, _provider, workspace = setup
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    inactive = (await client.patch(f"/api/project/{project['id']}", json={"status": "inactive"})).json()
    head = rt.store.log_head()
    replies = await asyncio.gather(
        client.post("/api/project", json={"path": project["path"]}),
        client.post("/api/project", json={"path": project["path"]}),
    )
    assert [reply.status_code for reply in replies] == [200, 200]
    assert {(reply.json()["id"], reply.json()["status"]) for reply in replies} == {(project["id"], "current")}
    final = (await client.get(f"/api/project/{project['id']}")).json()
    assert (final["status"], final["position"], final["revision"]) == (
        "current", project["position"], inactive["revision"] + 1)
    events = rt.store.replay(head, rt.store.log_head(), 100)
    assert [event["type"] for event in events] == ["project.updated"]


async def test_posting_a_current_passive_or_restored_path_changes_nothing(setup):
    rt, client, _provider, workspace = setup
    projects = []
    for name, status in (("one", None), ("two", "passive"), ("three", "inactive")):
        path = workspace.parent / name
        path.mkdir()
        project = (await client.post("/api/project", json={"path": str(path)})).json()
        if status:
            project = (await client.patch(f"/api/project/{project['id']}", json={"status": status})).json()
        projects.append(project)
    head = rt.store.log_head()
    # Current and passive projects come back exactly as they were, with no event.
    for project in projects[:2]:
        assert (await client.post("/api/project", json={"path": project["path"]})).json() == project
    assert rt.store.replay(head, rt.store.log_head(), 100) == []
    # Restoring an inactive one happens once; repeating the POST is a no-op.
    first = await client.post("/api/project", json={"path": projects[2]["path"]})
    head = rt.store.log_head()
    assert (await client.post("/api/project", json={"path": projects[2]["path"]})).json() == first.json()
    assert first.json()["status"] == "current"
    assert rt.store.replay(head, rt.store.log_head(), 100) == []
    events = rt.store.replay(0, rt.store.log_head(), 1000)
    assert [(e["type"], e["data"]["status"]) for e in events if e["type"].startswith("project.")] == [
        ("project.created", "current"), ("project.created", "current"), ("project.updated", "passive"),
        ("project.created", "current"), ("project.updated", "inactive"), ("project.updated", "current")]


async def test_directory_lookups_do_not_restore_an_inactive_project(setup):
    rt, client, _provider, workspace = setup
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    inactive = (await client.patch(f"/api/project/{project['id']}", json={"status": "inactive"})).json()
    head = rt.store.log_head()
    assert (await client.get("/api/agent", params={"directory": str(workspace)})).status_code == 200
    assert (await client.get("/api/session", params={"directory": str(workspace)})).status_code == 200
    # The ordinary runtime path (no `restore`) and the lookups leave the row as it was.
    assert rt.open_project(str(workspace)).status == "inactive"
    assert (await client.get(f"/api/project/{project['id']}")).json() == inactive
    assert rt.store.replay(head, rt.store.log_head(), 100) == []


async def test_a_hidden_project_is_never_restored_by_a_path_post(setup):
    rt, client, _provider, workspace = setup
    manager_path = workspace.parent / "manager"
    manager_path.mkdir()
    manager, _ = rt.store.project_for_path(str(manager_path), "Manager", hidden=True)
    rt.store.update_project(manager.id, status="inactive")
    head = rt.store.log_head()
    reply = await client.post("/api/project", json={"path": str(manager_path)})
    assert reply.json()["id"] == manager.id and reply.json()["status"] == "inactive"
    assert rt.store.project(manager.id).status == "inactive"
    assert rt.store.replay(head, rt.store.log_head(), 100) == []


async def test_project_move_replay_does_not_overwrite_a_later_move(setup):
    rt, client, _provider, workspace = setup
    ids = []
    for name in ("one", "two", "three"):
        path = workspace.parent / name
        path.mkdir()
        ids.append((await client.post("/api/project", json={"path": str(path)})).json()["id"])
    path = f"/api/project/{ids[2]}/move"
    headers = {"Idempotency-Key": "project-move-replay"}
    head = rt.store.log_head()
    first = await client.post(path, json={"before": ids[0]}, headers=headers)
    assert [p["id"] for p in first.json()["projects"]] == [ids[2], ids[0], ids[1]]
    later = await client.post(f"/api/project/{ids[1]}/move", json={"before": ids[2]})
    assert [p["id"] for p in later.json()["projects"]] == [ids[1], ids[2], ids[0]]
    replay = await client.post(path, json={"before": ids[0]}, headers=headers)
    assert replay.json() == first.json()
    snapshot = (await client.get("/api/snapshot")).json()
    assert [p["id"] for p in snapshot["projects"]] == [ids[1], ids[2], ids[0]]
    events = rt.store.replay(head, rt.store.log_head(), 100)
    orders = [event["data"]["order"] for event in events if event["type"] == "project.reordered"]
    assert orders == [[ids[2], ids[0], ids[1]], [ids[1], ids[2], ids[0]]]


async def test_concurrent_project_moves_apply_to_current_order(setup):
    _rt, client, _provider, workspace = setup
    ids = []
    for name in ("one", "two", "three"):
        path = workspace.parent / name
        path.mkdir()
        ids.append((await client.post("/api/project", json={"path": str(path)})).json()["id"])
    first, second = await asyncio.gather(
        client.post(f"/api/project/{ids[2]}/move", json={"before": ids[0]}, headers={"Idempotency-Key": "move-a"}),
        client.post(f"/api/project/{ids[1]}/move", json={"before": ids[2]}, headers={"Idempotency-Key": "move-b"}),
    )
    assert first.status_code == second.status_code == 200
    final = [p["id"] for p in (await client.get("/api/project")).json()]
    # Either serialization is valid; both moves must take effect in that order.
    assert final in ([ids[1], ids[2], ids[0]], [ids[2], ids[0], ids[1]])
    assert final in ([p["id"] for p in first.json()["projects"]], [p["id"] for p in second.json()["projects"]])


async def test_project_order_survives_a_restart(setup):
    rt, client, _provider, workspace = setup
    first = (await client.post("/api/project", json={"path": str(workspace)})).json()
    other = workspace.parent / "other"
    other.mkdir()
    second = (await client.post("/api/project", json={"path": str(other)})).json()
    assert (await client.post(f"/api/project/{second['id']}/move", json={"before": first["id"]})).status_code == 200
    reopened = Store(rt.store.path)
    assert [p.id for p in reopened.projects()] == [second["id"], first["id"]]
    assert [p.position for p in reopened.projects()] == [0, 1]
    reopened.close()


async def test_remove_project_keeps_sessions_and_files_and_add_restores_them(setup):
    rt, client, _provider, workspace = setup
    (workspace / "keep.txt").write_text("precious")
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    pid = rt.session(sid).project_id
    other = workspace.parent / "other2"
    other.mkdir()
    await client.post("/api/project", json={"path": str(other)})
    removed = await client.post(f"/api/project/{pid}/remove")
    assert removed.status_code == 200, removed.text
    assert removed.json() == {"id": pid, "removed": True, "sessions_kept": 1}
    # Nothing is deleted: files, the session rows and the project row stay.
    assert (workspace / "keep.txt").read_text() == "precious"
    assert rt.store.session(sid) is not None and rt.store.project(pid) is not None
    # But the project and its sessions leave every list.
    assert pid not in [p["id"] for p in (await client.get("/api/project")).json()]
    snapshot = (await client.get("/api/snapshot")).json()
    assert pid not in [p["id"] for p in snapshot["projects"]] and sid not in [s["id"] for s in snapshot["sessions"]]
    assert sid not in [s["id"] for s in (await client.get("/api/session")).json()]
    # Removing twice is a 404 from the rail's point of view (hidden project)...
    again = await client.post(f"/api/project/{pid}/remove")
    assert again.status_code in (400, 404)
    # ...and adding the same path restores the project at the end, current, with its session.
    restored = (await client.post("/api/project", json={"path": str(workspace)})).json()
    assert restored["id"] == pid and restored["status"] == "current"
    assert [p["id"] for p in (await client.get("/api/project")).json()][-1] == pid
    assert sid in [s["id"] for s in (await client.get("/api/session")).json()]
    assert (workspace / "keep.txt").read_text() == "precious"


async def test_remove_project_refuses_while_a_session_is_running(setup):
    rt, client, _provider, workspace = setup
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    pid = rt.session(sid).project_id
    rt.turns[sid] = object()  # a running turn
    try:
        refused = await client.post(f"/api/project/{pid}/remove")
        assert refused.status_code == 409
    finally:
        del rt.turns[sid]
    assert pid in [p["id"] for p in (await client.get("/api/project")).json()]
    assert (await client.post(f"/api/project/{pid}/remove")).status_code == 200


async def test_removed_projects_stay_removed_after_a_restart(setup):
    rt, client, _provider, workspace = setup
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    pid = rt.session(sid).project_id
    await client.post(f"/api/project/{pid}/remove")
    reopened = Store(rt.store.path)
    assert pid not in [p.id for p in reopened.projects()]
    assert reopened.is_hidden(sid) and reopened.sessions() == []
    reopened.close()


def test_old_store_without_order_or_status_columns_migrates_in_creation_order(tmp_path):
    import sqlite3
    store = Store(tmp_path / "nexus.db")
    for name in ("a", "b", "c"):
        (tmp_path / name).mkdir()
        store.project_for_path(str(tmp_path / name))
    path = store.path
    store.close()
    db = sqlite3.connect(path)
    db.execute("alter table project drop column position")
    db.execute("alter table project drop column status")
    db.commit()
    db.close()
    migrated = Store(path)
    assert [p.name for p in migrated.projects()] == ["a", "b", "c"]
    assert [p.position for p in migrated.projects()] == [0, 1, 2]
    assert {p.status for p in migrated.projects()} == {"current"}
    migrated.close()


async def test_project_file_mutations_are_confined_and_replayed(setup):
    rt, client, _, workspace = setup
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    url = f"/api/project/{project['id']}/files"
    headers = {"Idempotency-Key": "file-create-test"}
    body = {"action": "create_file", "path": "new.txt"}
    subscription = rt.bus.open()
    assert (await client.post(url, json=body, headers=headers)).status_code == 200
    event = await subscription.get()
    subscription.close()
    assert event["type"] == "files.changed" and event["session_id"] is None
    assert event["data"]["path"] == "new.txt" and event["data"]["source"] == "user"
    replay = await client.post(url, json=body, headers=headers)
    assert replay.status_code == 200 and replay.headers["idempotent-replayed"] == "true"
    assert (await client.post(url, json={"action": "rename", "path": "new.txt", "to": "moved.txt"})).status_code == 200
    assert (await client.post(url, json={"action": "create_file", "path": "../escape"})).status_code == 400
    assert (await client.get(url, params={"path": "", "count": "true"})).json()["count"] == 1
    assert (await client.post(url, json={"action": "delete", "path": "moved.txt"})).status_code == 200
    assert not (workspace / "moved.txt").exists()


async def test_file_watch_lease_rejects_cross_project_session_and_releases(setup, tmp_path):
    _, client, _, workspace = setup
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    session = (await client.post("/api/session", json={"project": project["id"]})).json()
    other_path = tmp_path / "other-watch"
    other_path.mkdir()
    other = (await client.post("/api/project", json={"path": str(other_path)})).json()
    base = f"/api/project/{project['id']}/watch"
    try:
        leased = await client.post(base, json={"client_id": "watch-test"})
        assert leased.status_code == 200 and leased.json()["lease_seconds"] == 60
        assert (await client.post(base, json={"client_id": ""})).status_code == 400
        assert (await client.post(f"/api/project/{other['id']}/watch", params={"session": session["id"]},
                                  json={"client_id": "watch-test"})).status_code == 400
        assert (await client.post(base, json={"client_id": "watch-test", "action": "release"})).json()["status"] == "stopped"
    finally:
        await client._transport.app.state.file_watches.close()


@pytest.fixture
def project_git(setup, monkeypatch, tmp_path):
    from nexus import worktrees

    _, _, _, workspace = setup
    home = tmp_path / "git-home"
    home.mkdir()
    env = {**os.environ, "HOME": str(home), "GIT_CONFIG_GLOBAL": "/dev/null",
           "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0", "LC_ALL": "C",
           "GIT_OPTIONAL_LOCKS": "0"}
    for inherited in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_NAMESPACE"):
        env.pop(inherited, None)
    for key in ("HOME", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM", "GIT_TERMINAL_PROMPT",
                "LC_ALL", "GIT_OPTIONAL_LOCKS"):
        monkeypatch.setitem(worktrees.ENV, key, env[key])

    def git(*args):
        return subprocess.run(["git", *args], cwd=workspace, check=True, capture_output=True, text=True,
                              env=env)

    git("init", "-q")
    git("config", "user.name", "Tester")
    git("config", "user.email", "test@example.invalid")
    git("config", "commit.gpgsign", "false")
    remote = tmp_path / "remote.git"
    git("init", "--bare", "-q", str(remote))
    git("remote", "add", "origin", str(remote))
    (workspace / "file").write_text("before\n")
    git("add", "file")
    git("commit", "-qm", "initial")
    branch = subprocess.run(["git", "branch", "--show-current"], cwd=workspace, check=True,
                            capture_output=True, text=True, env=env).stdout.strip()
    git("push", "-qu", "origin", branch)
    return git


async def test_project_git_live_guard_and_keyed_action(setup, project_git):
    rt, client, _provider, workspace = setup
    async def git(*args):
        return (await asyncio.to_thread(project_git, *args)).stdout

    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    session = (await client.post("/api/session", json={"project": project["id"]})).json()
    base = f"/api/project/{project['id']}/git"
    (workspace / "file").write_text("after\n")
    assert (await client.get(base)).json()["changes"][0]["path"] == "file"
    diff = await client.get(base + "/diff", params={"path": "file"})
    assert diff.status_code == 200 and "+after" in diff.json()["unstaged"]
    assert (await client.get(base + "/diff", params={"path": "../outside"})).status_code == 400
    no_key = await client.post(base + "/action", json={"action": "stage", "paths": ["file"]})
    assert no_key.status_code == 400
    stage = await client.post(base + "/action", json={"action": "stage", "paths": ["file"]},
                              headers={"Idempotency-Key": "stage-day"})
    assert stage.status_code == 200 and stage.json()["changes"][0]["staged"]
    request = {"id": "per_git", "session_id": session["id"], "tool": "bash", "call_id": "c", "args": {}}
    rt.approvals["per_git"] = (session["id"], asyncio.get_running_loop().create_future(), request)
    live = (await client.get(base + "/live")).json()
    assert [s["id"] for s in live["working"]] == [session["id"]]
    commit = {"action": "commit", "value": "save", "confirmed_live": []}
    refused = await client.post(base + "/action", json=commit, headers={"Idempotency-Key": "refused-git"})
    assert refused.status_code == 409 and refused.json()["code"] == "worktree_live"
    assert (await git("log", "-1", "--format=%s")).strip() == "initial"
    commit["confirmed_live"] = [session["id"]]
    done = await client.post(base + "/action", json=commit, headers={"Idempotency-Key": "commit-git"})
    assert done.status_code == 200, done.text
    replay = await client.post(base + "/action", json=commit, headers={"Idempotency-Key": "commit-git"})
    assert replay.status_code == 200 and replay.headers["idempotent-replayed"] == "true"
    assert (await git("log", "-1", "--format=%s")).strip() == "save"
    await git("branch", "safe-delete")
    force = {"action": "branch_delete_force", "value": "safe-delete", "confirmed_live": [session["id"]]}
    rejected = await client.post(base + "/action", json=force, headers={"Idempotency-Key": "force-refused"})
    assert rejected.status_code == 400 and "force_confirmed" in rejected.text
    assert "safe-delete" in await git("branch", "--list")
    force["force_confirmed"] = True
    accepted = await client.post(base + "/action", json=force, headers={"Idempotency-Key": "force-approved"})
    assert accepted.status_code == 200
    assert "safe-delete" not in await git("branch", "--list")
    events = rt.store.replay(0, rt.store.log_head(), 1000)
    assert all(event["session_id"] is None for event in events if event["type"] == "git.changed")
    del rt.approvals["per_git"]


async def test_project_git_contract_routes_new_actions_patch_stash_and_output(setup, project_git):
    rt, client, _provider, workspace = setup

    async def git(*args):
        return (await asyncio.to_thread(project_git, *args)).stdout

    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    base = f"/api/project/{project['id']}/git"
    (workspace / "file").write_text("after\nmore\n")
    (workspace / "new.txt").write_text("new\n")
    status = (await client.get(base)).json()
    assert status["head"]["branch"] and status["head"]["detached"] is False
    assert status["head"]["sha"] == (await git("rev-parse", "HEAD")).strip()
    assert status["upstream"] and status["ahead"] == 0 and status["behind"] == 0
    assert status["operation"] is None and status["conflicts"] == [] and status["stash_count"] == 0
    changed = {item["path"]: item for item in status["changes"]}
    assert changed["file"]["staged_added"] == 0 and changed["file"]["unstaged_added"] == 2
    assert changed["file"]["unstaged_removed"] == 1
    diff = (await client.get(base + "/diff", params={"path": "file"})).json()
    assert diff["unstaged_id"].startswith("sha256:") and diff["staged_id"].startswith("sha256:")

    staged = await client.post(base + "/action", json={"action": "stage_all"},
                               headers={"Idempotency-Key": "stage-all"})
    assert staged.status_code == 200 and all(item["staged"] for item in staged.json()["status"]["changes"])
    unstaged = await client.post(base + "/action", json={"action": "unstage_all"},
                                 headers={"Idempotency-Key": "unstage-all"})
    assert unstaged.status_code == 200 and all(not item["staged"] for item in unstaged.json()["status"]["changes"])
    await client.post(base + "/action", json={"action": "stage_all"}, headers={"Idempotency-Key": "stage-all-2"})
    signed = await client.post(base + "/action", json={
        "action": "commit", "value": "signed save", "signoff": True, "confirmed_live": []},
        headers={"Idempotency-Key": "signoff-save"})
    assert signed.status_code == 200, signed.text
    assert "Signed-off-by: Tester <test@example.invalid>" in await git("log", "-1", "--format=%B")
    amended = await client.post(base + "/action", json={
        "action": "commit", "value": "", "amend": True, "confirmed_live": []},
        headers={"Idempotency-Key": "amend-empty"})
    assert amended.status_code == 200, amended.text
    assert (await git("log", "-1", "--format=%s")).strip() == "signed save"

    log = (await client.get(base + "/log", params={"limit": 1})).json()
    assert len(log["commits"]) == 1 and log["more"] is True
    sha = log["commits"][0]["sha"]
    assert {"sha", "parents", "author", "email", "time", "subject", "refs"} <= set(log["commits"][0])
    detail = (await client.get(base + "/commit", params={"sha": sha})).json()
    assert detail["commit"]["body"] and detail["files"] and detail["clipped"] is False
    commit_diff = (await client.get(base + "/commit/diff", params={"sha": sha, "path": "new.txt"})).json()
    assert commit_diff["path"] == "new.txt" and "+new" in commit_diff["diff"]
    blame = (await client.get(base + "/blame", params={"path": "new.txt"})).json()
    assert blame["revision"].startswith("sha256:") and blame["ranges"] and blame["clipped"] is False
    for bad in ("/commit?sha=-n", "/log?limit=501", "/blame?path=../escape",
                f"/commit/diff?sha={sha}&path=../escape"):
        assert (await client.get(base + bad)).status_code == 400

    (workspace / "file").write_text("after\nmore\npatched\n")
    section = (await client.get(base + "/diff", params={"path": "file"})).json()
    added = next(line for line in section["unstaged"].split("\n") if line == "+patched")
    line_index = section["unstaged"].split("\n").index(added)
    body = {"action": "patch", "path": "file", "area": "unstaged", "op": "stage",
            "diff_id": section["unstaged_id"], "lines": [line_index]}
    patched = await client.post(base + "/action", json=body, headers={"Idempotency-Key": "patch-stage"})
    assert patched.status_code == 200, patched.text
    replay = await client.post(base + "/action", json=body, headers={"Idempotency-Key": "patch-stage"})
    assert replay.status_code == 200 and replay.headers["idempotent-replayed"] == "true"
    assert (await git("show", ":file")) == "after\nmore\npatched\n"
    unstaged_section = (await client.get(base + "/diff", params={"path": "file"})).json()
    assert unstaged_section["unstaged"] == "" and unstaged_section["staged"]
    stale = await client.post(base + "/action", json={**body, "op": "stage"},
                              headers={"Idempotency-Key": "patch-stale"})
    assert stale.status_code == 409 and stale.json()["code"] == "stale_diff"

    (workspace / "file").write_text("after\nmore\npatched\nstash me\n")
    pushed = await client.post(base + "/action", json={
        "action": "stash_push", "message": "server stash", "include_untracked": True,
        "confirmed_live": []}, headers={"Idempotency-Key": "stash-push"})
    assert pushed.status_code == 200, pushed.text
    entries = (await client.get(base + "/stash")).json()["entries"]
    assert entries and entries[0]["message"] == "server stash"
    stash_sha = entries[0]["sha"]
    applied = await client.post(base + "/action", json={
        "action": "stash_apply", "sha": stash_sha, "confirmed_live": []},
        headers={"Idempotency-Key": "stash-apply"})
    assert applied.status_code == 200, applied.text
    dropped = await client.post(base + "/action", json={
        "action": "stash_drop", "sha": stash_sha, "confirmed_live": []},
        headers={"Idempotency-Key": "stash-drop"})
    assert dropped.status_code == 200, dropped.text
    stale_stash = await client.post(base + "/action", json={
        "action": "stash_drop", "sha": stash_sha, "confirmed_live": []},
        headers={"Idempotency-Key": "stash-drop-again"})
    assert stale_stash.status_code == 409 and stale_stash.json()["code"] == "stale_stash"

    output = (await client.get(base + "/output")).json()["entries"]
    assert output and {"time", "action", "command", "exit", "duration_ms", "output", "clipped"} <= set(output[-1])
    assert any(item["action"] == "patch" for item in output)
    assert any(item["action"] == "stash_push" for item in output)

    session = (await client.post("/api/session", json={"project": project["id"]})).json()
    request = {"id": "per_git_patch", "session_id": session["id"], "tool": "bash", "call_id": "c", "args": {}}
    rt.approvals["per_git_patch"] = (session["id"], asyncio.get_running_loop().create_future(), request)
    try:
        refused = await client.post(base + "/action", json={
            "action": "patch", "op": "discard", "path": "file", "area": "unstaged",
            "diff_id": "x", "lines": [0], "confirmed_live": []},
            headers={"Idempotency-Key": "patch-discard-refused"})
        assert refused.status_code == 409 and refused.json()["code"] == "worktree_live"
        refused_drop = await client.post(base + "/action", json={
            "action": "stash_drop", "sha": stash_sha, "confirmed_live": []},
            headers={"Idempotency-Key": "stash-drop-refused"})
        assert refused_drop.status_code == 409 and refused_drop.json()["code"] == "worktree_live"
    finally:
        del rt.approvals["per_git_patch"]
    no_key = await client.post(base + "/action", json={"action": "stage_all"})
    assert no_key.status_code == 400


async def test_project_git_resolve_route_and_commit_during_merge(setup, project_git):
    _rt, client, _provider, workspace = setup

    async def git(*args):
        return (await asyncio.to_thread(project_git, *args)).stdout

    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    base = f"/api/project/{project['id']}/git"
    branch = (await git("branch", "--show-current")).strip()
    (workspace / "conflict.txt").write_text("base\n")
    await git("add", "conflict.txt")
    await git("commit", "-qm", "conflict base")
    await git("checkout", "-qb", "side")
    (workspace / "conflict.txt").write_text("side\n")
    await git("commit", "-qam", "side")
    await git("checkout", "-q", branch)
    (workspace / "conflict.txt").write_text("main\n")
    await git("commit", "-qam", "main")
    merge = await asyncio.to_thread(
        subprocess.run, ["git", "merge", "side"], cwd=workspace, capture_output=True, text=True, check=False)
    assert merge.returncode != 0
    status = (await client.get(base)).json()
    assert status["operation"] == "merge" and status["conflicts"] == [{"path": "conflict.txt", "code": "UU"}]
    resolved = await client.post(base + "/action", json={
        "action": "resolve", "path": "conflict.txt", "keep": "theirs"},
        headers={"Idempotency-Key": "resolve-theirs"})
    assert resolved.status_code == 200, resolved.text
    assert resolved.json()["status"]["conflicts"] == []
    committed = await client.post(base + "/action", json={
        "action": "commit", "value": "merge resolved", "confirmed_live": []},
        headers={"Idempotency-Key": "merge-commit"})
    assert committed.status_code == 200, committed.text
    assert committed.json()["status"]["operation"] is None
    assert len((await git("rev-list", "--parents", "-n", "1", "HEAD")).split()) == 3


async def test_files_api_mutations_share_the_task_tool_file_lock(setup):
    rt, client, _, workspace = setup
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    base = f"/api/project/{project['id']}"
    for endpoint, payload, method in [
        ("/files", {"action": "create_file", "path": "created"}, client.post),
        ("/file?path=saved", {"content": "saved", "expected_revision": "new"}, client.put),
    ]:
        async with rt.file_lock:
            task = asyncio.create_task(method(base + endpoint, json=payload))
            await asyncio.sleep(0.02)
            assert not task.done()
        response = await asyncio.wait_for(task, timeout=3)
        assert response.status_code == 200, response.text
    assert (workspace / "created").is_file() and (workspace / "saved").read_text() == "saved"
