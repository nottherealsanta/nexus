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
