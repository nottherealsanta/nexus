"""There is no default model: a new session starts with the user's last selection."""

import asyncio

import httpx
import pytest
from conftest import remembering

from nexus import runtime as runtime_module
from nexus.server import build_app, make_runtime
from nexus.store import Store


class Stub:
    name = "stub"


@pytest.fixture
def env(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (Stub(), ref.partition("/")[2]))
    workspace = tmp_path / "proj"
    workspace.mkdir()
    agents = workspace / ".agents" / "agents"
    agents.mkdir(parents=True)
    (agents / "free.md").write_text("---\ndescription: d\n---\nFree.\n")
    (agents / "pinned.md").write_text("---\ndescription: d\nmodel: scripted/pin\n---\nPinned.\n")

    def make(last=""):
        store = Store(tmp_path / "nexus.db")
        rt = make_runtime(remembering(store, last) if last else store)
        app = build_app(rt, token="t", url="http://test")
        client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                                   headers={"authorization": "Bearer t"})
        return rt, client

    async def start(last=""):
        return await asyncio.to_thread(make, last)

    return start, workspace


async def test_without_a_selection_a_session_has_no_model_and_cannot_run(env):
    make, workspace = env
    _, client = await make()
    session = (await client.post("/api/session", json={"directory": str(workspace)})).json()
    assert (session["model"], session["model_source"]) == ("", "none")
    assert (await client.get("/api/model/last")).json() == {"model": "", "source": "none"}
    reply = await client.post(f"/api/session/{session['id']}/prompt", json={"text": "hi"})
    assert reply.status_code == 400 and "no model selected" in reply.text


async def test_draft_context_without_model_plans_inventory_without_creating_session(env):
    make, workspace = env
    _, client = await make()
    reply = await client.post("/api/draft/context", json={"directory": str(workspace)})
    assert reply.status_code == 200, reply.text
    data = reply.json()
    assert not data["model"] and data["window"] is None
    assert isinstance(data["skills"], list) and isinstance(data["mcp"], list)
    assert (await client.get("/api/session")).json() == []


async def test_remember_selection_before_any_session(env):
    make, workspace = env
    _, client = await make()
    reply = await client.post("/api/model/last", json={"agent": "build", "model": "scripted/picked", "effort": "high"})
    assert reply.status_code == 200, reply.text
    assert (await client.get("/api/session")).json() == []
    _, restarted = await make()
    assert (await restarted.get("/api/model/last", params={"agent": "build"})).json()["model"] == "scripted/picked"
    session = (await restarted.post("/api/session", json={"directory": str(workspace)})).json()
    assert session["model"] == "scripted/picked" and session["effort"] == "high"


async def test_selection_is_remembered_globally_and_per_agent(env):
    make, workspace = env
    _, client = await make()
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()["id"]
    first = (await client.post("/api/session", json={"project": project, "model": "scripted/a"})).json()
    assert first["model"] == "scripted/a"
    plan = (await client.post("/api/session", json={"project": project, "agent": "orchestrate", "model": "scripted/b"})).json()
    assert plan["model"] == "scripted/b"
    # Another agent with no history of its own gets the last selection anywhere.
    scout = (await client.post("/api/session", json={"project": project, "agent": "free"})).json()
    assert (scout["model"], scout["model_source"]) == ("scripted/b", "session")
    # An agent used before gets what was last selected for it.
    build = (await client.post("/api/session", json={"project": project, "agent": "build"})).json()
    assert build["model"] == "scripted/a"
    got = (await client.get("/api/model/last", params={"project": project, "agent": "build"})).json()
    assert got == {"model": "scripted/a", "source": "agent"}
    assert (await client.get("/api/model/last", params={"project": project, "agent": "free"})).json() == {
        "model": "scripted/b", "source": "last"}
    # The memory is per agent, not per project: another project gets the same model for the same agent.
    other = (await client.post("/api/project", json={"path": str(workspace.parent)})).json()["id"]
    assert (await client.get("/api/model/last", params={"project": other, "agent": "build"})).json() == {
        "model": "scripted/a", "source": "agent"}
    assert (await client.post("/api/session", json={"project": other, "agent": "build"})).json()["model"] == "scripted/a"


async def test_model_switch_is_remembered_and_agent_switch_keeps_the_model(env):
    make, workspace = env
    _, client = await make()
    session = (await client.post("/api/session", json={"directory": str(workspace), "model": "scripted/a"})).json()
    session = (await client.post(f"/api/session/{session['id']}/model", json={"model": "scripted/c"})).json()
    assert (await client.get("/api/model/last")).json()["model"] == "scripted/c"
    session = (await client.post(f"/api/session/{session['id']}/agent", json={"agent": "orchestrate"})).json()
    assert (session["agent"], session["model"]) == ("orchestrate", "scripted/c")
    session = (await client.post(f"/api/session/{session['id']}/agent", json={"agent": "pinned"})).json()
    assert (session["model"], session["model_source"]) == ("scripted/c", "session")


async def test_agent_pin_applies_until_the_session_leaves_it(env):
    make, workspace = env
    _, client = await make("scripted/last")
    session = (await client.post("/api/session", json={"directory": str(workspace), "agent": "pinned"})).json()
    assert (session["model"], session["model_source"]) == ("scripted/pin", "agent")
    session = (await client.post(f"/api/session/{session['id']}/agent", json={"agent": "orchestrate"})).json()
    assert (session["model"], session["model_source"]) == ("scripted/pin", "session")
    # `""` goes back to the agent's own model, which only a pinning agent has.
    reply = await client.post(f"/api/session/{session['id']}/model", json={"model": ""})
    assert reply.status_code == 400


async def test_a_remembered_model_is_replaced_by_the_next_selection(env):
    make, workspace = env
    _, client = await make("scripted/last")
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()["id"]
    assert (await client.post("/api/session", json={"project": project})).json()["model"] == "scripted/last"
    await client.post("/api/session", json={"project": project, "model": "scripted/picked"})
    assert (await client.post("/api/session", json={"project": project})).json()["model"] == "scripted/picked"
    # The memory is on disk: a restarted daemon still has it.
    _, client2 = await make()
    assert (await client2.get("/api/model/last")).json()["model"] == "scripted/picked"


async def test_explicit_choice_for_configured_agent_survives_other_choices_and_restart(env):
    make, workspace = env
    _, client = await make("scripted/last")
    session = (await client.post("/api/session", json={"directory": str(workspace), "agent": "pinned"})).json()
    assert session["model"] == "scripted/pin"
    switched = await client.post(f"/api/session/{session['id']}/model", json={"model": "scripted/picked"})
    assert switched.status_code == 200
    await client.post("/api/session", json={"project": session["project_id"], "agent": "build", "model": "scripted/other"})

    _, restarted = await make()
    new = (await restarted.post("/api/session", json={"project": session["project_id"], "agent": "pinned"})).json()
    assert (new["model"], new["model_source"]) == ("scripted/picked", "session")
    assert (await restarted.get("/api/model/last")).json() == {"model": "scripted/other", "source": "last"}


async def test_changing_child_model_does_not_overwrite_root_model_memory(env):
    make, workspace = env
    _, client = await make()
    parent = (await client.post("/api/session", json={"directory": str(workspace), "model": "scripted/picked"})).json()
    child = (await client.post("/api/session", json={"parent": parent["id"], "agent": "build"})).json()
    for method, suffix in [("POST", "/model"), ("PATCH", "")]:
        changed = await client.request(method, f"/api/session/{child['id']}{suffix}", json={"model": "scripted/child"})
        assert changed.status_code == 200 and changed.json()["model"] == "scripted/child"
        assert (await client.get("/api/model/last", params={"agent": "build"})).json() == {
            "model": "scripted/picked", "source": "agent"}


async def test_subagent_inherits_the_parent_model(env):
    make, workspace = env
    rt, _ = await make()
    project = rt.open_project(str(workspace))
    parent = rt.create_session(project, title=None, model="scripted/a", permission=None)
    child = rt.create_session(project, title=None, model=None, permission=None, agent="scout", parent=parent)
    assert not child.model
    assert rt.session_json(child)["model"] == "scripted/a" and rt.session_json(child)["model_source"] == "parent"
    rt.update_session(parent.id, model="scripted/b")
    assert rt.session_json(child)["model"] == "scripted/b"
    assert rt.remembered_model("scout") == ("", "none")  # a subagent's model is never "selected"


async def test_effort_selection_is_remembered_for_new_root_sessions(env):
    make, workspace = env
    _, client = await make()
    first = (await client.post("/api/session", json={"directory": str(workspace), "effort": "high"})).json()
    project = first["project_id"]
    second = (await client.post("/api/session", json={"project": project})).json()
    assert second["effort"] == "high"
    await client.patch(f"/api/session/{second['id']}", json={"effort": "low"})
    _, restarted = await make()
    third = (await restarted.post("/api/session", json={"project": project})).json()
    assert third["effort"] == "low"
    child = (await restarted.post("/api/session", json={"parent": third["id"], "agent": "scout", "effort": "high"})).json()
    await restarted.patch(f"/api/session/{child['id']}", json={"effort": "medium"})
    assert (await restarted.post("/api/session", json={"project": project})).json()["effort"] == "low"
    await restarted.patch(f"/api/session/{third['id']}", json={"effort": ""})
    assert (await restarted.post("/api/session", json={"project": project})).json()["effort"] is None


async def test_effort_is_remembered_per_agent_across_projects(env):
    make, workspace = env
    _, client = await make()
    await client.post("/api/session", json={"directory": str(workspace), "agent": "build", "effort": "high"})
    await client.post("/api/session", json={"directory": str(workspace), "agent": "orchestrate", "effort": "low"})
    other = (await client.post("/api/project", json={"path": str(workspace.parent)})).json()["id"]
    assert (await client.post("/api/session", json={"project": other, "agent": "build"})).json()["effort"] == "high"
    assert (await client.post("/api/session", json={"project": other, "agent": "orchestrate"})).json()["effort"] == "low"


async def test_effort_is_remembered_per_model(env):
    make, workspace = env
    _, client = await make()
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()["id"]
    await client.post("/api/session", json={"project": project, "agent": "build", "model": "scripted/a", "effort": "medium"})
    await client.post("/api/session", json={"project": project, "agent": "orchestrate", "model": "scripted/b", "effort": "low"})
    build = (await client.post("/api/session", json={"project": project, "agent": "build"})).json()
    assert (build["model"], build["effort"]) == ("scripted/a", "medium")
    orchestrate = (await client.post("/api/session", json={"project": project, "agent": "orchestrate"})).json()
    assert (orchestrate["model"], orchestrate["effort"]) == ("scripted/b", "low")
    switched = (await client.post(f"/api/session/{build['id']}/model", json={"model": "scripted/b"})).json()
    assert switched["effort"] == "low"


async def test_the_last_selected_root_agent_is_remembered_for_the_draft(env):
    make, workspace = env
    _, client = await make()
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()["id"]
    assert (await client.get("/api/draft/agent", params={"project": project})).json() == {"agent": ""}
    session = (await client.post("/api/session", json={"project": project, "agent": "orchestrate", "model": "scripted/a"})).json()
    assert (await client.get("/api/draft/agent", params={"project": project})).json() == {"agent": "orchestrate"}
    await client.post(f"/api/session/{session['id']}/agent", json={"agent": "free"})
    assert (await client.get("/api/draft/agent", params={"project": project})).json() == {"agent": "free"}
    # A subagent's agent and an unknown agent are not the draft's.
    await client.post("/api/session", json={"parent": session["id"], "agent": "build"})
    assert (await client.get("/api/draft/agent", params={"project": project})).json() == {"agent": "free"}
    await client.post("/api/model/last", json={"agent": "build", "model": "scripted/b"})
    assert (await client.get("/api/draft/agent", params={"project": project})).json() == {"agent": "build"}
    _, restarted = await make()
    assert (await restarted.get("/api/draft/agent", params={"project": project})).json() == {"agent": "build"}
