"""The `automation` control tool, its forced approvals, the folder write rule and the HTTP API (plan 56)."""
import asyncio
import json

import httpx
import pytest
from conftest import remembering

from nexus import runtime as runtime_module
from nexus.automations import files
from nexus.llmhub.types import Done, PartDone, Text, ToolCall
from nexus.server import build_app, make_runtime
from nexus.store import Store

FILE = "---\ndescription: Say hello\nevery: 1h\n---\nSay hello.\n"


class Scripted:
    name = "scripted"

    def __init__(self):
        self.replies = []
        self.requests = []

    def body(self, req):
        return {"instructions": req.instructions}

    async def stream(self, req):
        self.requests.append(req)
        parts = self.replies.pop(0) if self.replies else [Text("ok")]
        for part in parts:
            yield PartDone(part)
        yield Done("tool_calls" if any(isinstance(p, ToolCall) for p in parts) else "end_turn")


@pytest.fixture
async def env(tmp_path, monkeypatch):
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    provider = Scripted()
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/m"))
    app = build_app(rt, token="t", url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": "Bearer t"})
    workspace = tmp_path / "proj"
    workspace.mkdir()
    yield rt, client, provider, workspace, home
    await rt.automations.stop()
    await rt.shutdown()


def call(action, **args):
    return [ToolCall(f"c-{action}", "automation", json.dumps({"action": action, **args}))]


async def _run(rt, client, provider, sid, replies, *, answer=None, scope="once"):
    """Run one turn; `answer` replies allow (True) or deny (False) to every approval and records what was asked."""
    provider.replies = replies
    asked = []
    await client.post(f"/api/session/{sid}/prompt", json={"text": "go"})
    for _ in range(1000):
        if not rt.turns:
            break
        for approval_id, (_sid, _future, request) in list(rt.approvals.items()):
            if answer is None:
                raise AssertionError(f"unexpected approval: {request}")
            asked.append(request)
            await client.post(f"/api/session/{sid}/permission/{approval_id}",
                              json={"reply": "allow" if answer else "deny", "scope": scope})
        await asyncio.sleep(0.01)
    tools = [m for m in (await client.get(f"/api/session/{sid}/message")).json() if m["role"] == "tool"]
    return [json.dumps(m) for m in tools], asked


async def test_build_has_the_tool_and_every_write_asks_even_in_an_allow_session(env):
    rt, client, provider, workspace, _home = env
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    assert rt.session(sid).permission == "allow"
    session = rt.session(sid)
    assert "automation" in rt.effective_tool_names(rt.snapshot_for(session), session)
    assert "automation" in rt.snapshot_for(session)["tool_definitions"]
    project_id = rt.session(sid).project_id

    results, asked = await _run(rt, client, provider, sid, [call("list"), [Text("ok")]])
    assert "No automations" in results[-1] and asked == []

    results, asked = await _run(rt, client, provider, sid, [call("create", name="hello", content=FILE), [Text("ok")]],
                                answer=False)
    assert len(asked) == 1 and asked[0]["args"]["content"] == FILE and "declined" in results[-1]
    assert not (files.project_dir(workspace) / "hello.md").exists()

    # Allowed for the whole session: the next write still asks.
    results, asked = await _run(rt, client, provider, sid, [call("create", name="hello", content=FILE), [Text("ok")]],
                                answer=True, scope="session")
    assert len(asked) == 1 and f"Created {project_id}:hello" in results[-1]
    assert (files.project_dir(workspace) / "hello.md").read_text() == FILE
    results, asked = await _run(rt, client, provider, sid, [call("update", name="hello", content=FILE.replace("1h", "2h")),
                                                            [Text("ok")]], answer=True, scope="session")
    assert len(asked) == 1 and "every 2h" in results[-1]

    # Reading, pausing and deleting do not ask.
    results, asked = await _run(rt, client, provider, sid, [call("get", name="hello"), call("pause", name="hello"),
                                                            [Text("ok")]])
    assert asked == [] and "Say hello." in results[-2] and "paused" in results[-1]
    results, asked = await _run(rt, client, provider, sid, [call("resume", name="hello"), [Text("ok")]], answer=True)
    assert len(asked) == 1 and "next " in results[-1]

    # A bad file is refused before anyone is asked to approve it.
    results, asked = await _run(rt, client, provider, sid, [call("update", name="hello", content="nope"), [Text("ok")]])
    assert asked == [] and "automation not updated: missing frontmatter" in results[-1]

    results, asked = await _run(rt, client, provider, sid, [call("delete", name="hello"), [Text("ok")]])
    assert asked == [] and "Deleted" in results[-1] and not (files.project_dir(workspace) / "hello.md").exists()


async def test_writing_into_an_automations_folder_with_a_file_tool_asks(env):
    rt, client, provider, workspace, home = env
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    write = [ToolCall("w", "write", json.dumps({"path": ".nexus/automations/x.md", "content": FILE}))]
    _, asked = await _run(rt, client, provider, sid, [write, [Text("ok")]], answer=False)
    assert len(asked) == 1 and asked[0]["tool"] == "write" and not (workspace / ".nexus/automations/x.md").exists()
    elsewhere = [ToolCall("w2", "write", json.dumps({"path": "notes.md", "content": "hi"}))]
    _, asked = await _run(rt, client, provider, sid, [elsewhere, [Text("ok")]])
    assert asked == [] and (workspace / "notes.md").read_text() == "hi"
    global_write = [ToolCall("w3", "write", json.dumps({"path": str(home / "automations" / "g.md"), "content": FILE}))]
    _results, asked = await _run(rt, client, provider, sid, [global_write, [Text("ok")]], answer=False)
    assert len(asked) == 1


async def test_http_api_lists_creates_runs_and_deletes(env):
    rt, client, _provider, workspace, _home = env
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    pid = project["id"]
    created = await client.post("/api/automation", json={"scope": "project", "project": pid, "name": "hello",
                                                         "content": FILE})
    assert created.status_code == 201 and created.json()["id"] == f"{pid}:hello"
    again = await client.post("/api/automation", json={"scope": "project", "project": pid, "name": "hello", "content": FILE})
    assert again.status_code == 409
    bad = await client.post("/api/automation", json={"scope": "project", "project": pid, "name": "bad", "content": "x"})
    assert bad.status_code == 400
    listing = (await client.get(f"/api/automation?project={pid}")).json()["automations"]
    assert [a["id"] for a in listing] == [f"{pid}:hello"] and listing[0]["schedule"] == "every 1h"
    assert (await client.get("/api/automation/nope:x")).status_code == 404
    run = (await client.post(f"/api/automation/{pid}:hello/run")).json()
    assert run["status"] == "started" and len(run["sessions"]) == 1
    sid = run["sessions"][0]
    for _ in range(500):
        if not rt.turns:
            break
        await asyncio.sleep(0.01)
    session = (await client.get(f"/api/session/{sid}")).json()
    assert session["launched_by"] == "automation" and session["automation"]["id"] == f"{pid}:hello"
    messages = (await client.get(f"/api/session/{sid}/message")).json()
    assert messages[0]["origin"] == "automation"
    detail = (await client.get(f"/api/automation/{pid}:hello")).json()
    assert detail["firings"][0]["sessions"] == [sid] and detail["content"] == FILE
    paused = (await client.post(f"/api/automation/{pid}:hello/pause")).json()
    assert paused["paused"] is True and paused["active"] is False
    updated = await client.put(f"/api/automation/{pid}:hello", json={"content": FILE.replace("1h", "3h")})
    assert updated.json()["schedule"] == "every 3h"
    assert (await client.delete(f"/api/automation/{pid}:hello")).status_code == 200
    assert (await client.get(f"/api/automation/{pid}:hello")).status_code == 404


# -- runs: no `automation` tool; `notify` and Nexus's failure notices ---------------------------------------------

def _events(rt, kind):
    seen = []
    publish = rt.bus.publish

    def record(event_type, data, **kw):
        if event_type == kind:
            seen.append(data)
        return publish(event_type, data, **kw)

    rt.bus.publish = record
    return seen


async def _project(client, workspace, name, content):
    pid = (await client.post("/api/project", json={"path": str(workspace)})).json()["id"]
    created = await client.post("/api/automation", json={"scope": "project", "project": pid, "name": name,
                                                         "content": content})
    assert created.status_code == 201, created.text
    return pid


async def _quiet(rt):
    for _ in range(1000):
        if not rt.turns:
            return
        await asyncio.sleep(0.01)
    raise AssertionError("still running")


async def test_a_run_has_notify_but_never_the_automation_tool(env):
    rt, client, provider, workspace, _home = env
    notified = _events(rt, "automation.notified")
    pid = await _project(client, workspace, "hello", FILE)
    provider.replies = [
        [ToolCall("n1", "notify", json.dumps({"message": "Two tickets need you.", "level": "warning"}))],
        [ToolCall("a1", "automation", json.dumps({"action": "list"}))],
        [Text("done")],
    ]
    run = (await client.post(f"/api/automation/{pid}:hello/run")).json()
    sid = run["sessions"][0]
    await _quiet(rt)
    tools = rt.effective_tool_names(rt.snapshot_for(rt.session(sid)), rt.session(sid))
    assert "notify" in tools and "automation" not in tools
    offered = [t.name for t in provider.requests[0].tools]
    assert "notify" in offered and "automation" not in offered
    assert [(n["title"], n["message"], n["level"], n["source"], n["session"]) for n in notified] == [
        ("hello", "Two tickets need you.", "warning", "agent", sid)]
    results = [m for m in (await client.get(f"/api/session/{sid}/message")).json() if m["role"] == "tool"]
    assert "Notified the user." in json.dumps(results[0])
    assert "unknown tool" in json.dumps(results[1]).lower() or "not available" in json.dumps(results[1]).lower()
    firing = (await client.get(f"/api/automation/{pid}:hello")).json()["firings"][0]
    assert firing["data"]["notifications"][0]["message"] == "Two tickets need you."
    # The user's own sessions keep the tool; a session from the API is never a run.
    mine = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    assert "notify" not in rt.effective_tool_names(rt.snapshot_for(rt.session(mine)), rt.session(mine))
    assert "automation" in rt.effective_tool_names(rt.snapshot_for(rt.session(mine)), rt.session(mine))


async def test_notify_off_removes_the_tool_and_a_run_is_capped(env):
    rt, client, provider, workspace, _home = env
    pid = await _project(client, workspace, "silent", FILE.replace("every: 1h", "every: 1h\nnotify: off"))
    run = (await client.post(f"/api/automation/{pid}:silent/run")).json()
    await _quiet(rt)
    session = rt.session(run["sessions"][0])
    assert "notify" not in rt.effective_tool_names(rt.snapshot_for(session), session)

    await client.post("/api/automation", json={"scope": "project", "project": pid, "name": "chatty", "content": FILE})
    provider.replies = [[ToolCall(f"n{i}", "notify", json.dumps({"message": f"note {i}"}))] for i in range(6)] + [
        [Text("done")]]
    sid = (await client.post(f"/api/automation/{pid}:chatty/run")).json()["sessions"][0]
    await _quiet(rt)
    results = [json.dumps(m) for m in (await client.get(f"/api/session/{sid}/message")).json() if m["role"] == "tool"]
    assert sum("Notified the user." in r for r in results) == 5 and "already sent 5 notifications" in results[5]


async def test_notify_failures_reports_a_failed_check_and_a_failed_run(env):
    rt, client, _provider, workspace, _home = env
    notified = _events(rt, "automation.notified")
    broken = FILE.replace("every: 1h", "every: 1h\nnotify: failures\ncondition:\n  mcp: nope/tool\n  match: \"$\"")
    pid = await _project(client, workspace, "down", broken)
    failed = (await client.post(f"/api/automation/{pid}:down/run")).json()
    assert failed["status"] == "error"
    assert [(n["title"], n["source"], n["session"]) for n in notified] == [("down: check failed", "nexus", None)]
    assert "no MCP server named 'nope'" in notified[0]["message"]

    await client.post("/api/automation", json={"scope": "project", "project": pid, "name": "crash",
                                               "content": FILE.replace("every: 1h", "every: 1h\nnotify: failures")})
    sid = (await client.post(f"/api/automation/{pid}:crash/run")).json()["sessions"][0]
    await _quiet(rt)
    rt._fail(sid, {"message": "provider exploded", "kind": "provider"})
    rt._fail(sid, {"message": "stopped", "kind": "interrupted"})  # the user's stop is not a failure
    assert [(n["title"], n["session"], n["message"]) for n in notified[1:]] == [
        ("crash: run failed", sid, "provider exploded")]
    # The default (agent) sends no failure notice of its own.
    await client.post("/api/automation", json={"scope": "project", "project": pid, "name": "plain", "content": FILE})
    plain = (await client.post(f"/api/automation/{pid}:plain/run")).json()["sessions"][0]
    await _quiet(rt)
    rt._fail(plain, {"message": "boom", "kind": "provider"})
    assert len(notified) == 2
