import asyncio
import subprocess

import httpx
import pytest
from waiting import until

from nexus import runtime as runtime_module
from nexus.attention import Attention
from nexus.bus import Bus
from nexus.llmhub.types import Done, PartDone, Text, ToolCall
from nexus.runtime import Runtime
from nexus.server import build_app
from nexus.store import Store

TOKEN = "t0ken"


class Scripted:
    name = "scripted"

    def __init__(self):
        self.replies = []
        self.gate = None

    def body(self, req):
        return {"model": req.model, "messages": len(req.messages), "instructions": req.instructions,
                "tools": [t.name for t in req.tools]}

    async def stream(self, req):
        reply = self.replies.pop(0) if self.replies else [Text("done")]
        if self.gate is not None:
            await self.gate.wait()
        if isinstance(reply, Exception):
            raise reply
        for part in reply:
            yield PartDone(part)
        yield Done("tool_calls" if any(isinstance(p, ToolCall) for p in reply) else "end_turn")


@pytest.fixture
def env(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    provider = Scripted()
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    workspace = tmp_path / "proj"
    workspace.mkdir()
    store = Store(tmp_path / "nexus.db")
    rt = Runtime(store, Bus())
    rt.background_requests = False
    project, _ = store.project_for_path(str(workspace))
    app = build_app(rt, token=TOKEN, url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": f"Bearer {TOKEN}"})
    return rt, store, project, provider, client, tmp_path


def _new(store, project, title="s", **kw):
    return store.create_session(project, title=title, agent="build", model="scripted/m", **kw)


async def _run(rt, session, text="go"):
    rt.prompt(session.id, text)
    await until(lambda: not rt.turns)
    await rt.attention.settle_all()


def _state(rt, session):
    value = rt.attention.peek(session.id)
    return value and value["state"]


def _events(store, session):
    return [e["data"]["attention"] for e in store.events(session.id, limit=500) if e["type"] == "session.attention"]


async def test_finished_is_seen_by_every_client_and_survives_restart(env):
    rt, store, project, _, client, tmp = env
    session = _new(store, project)
    await _run(rt, session)
    assert _state(rt, session) == "finished"
    assert [v["state"] for v in _events(store, session)] == ["finished"]
    for _ in range(2):  # two clients read the same answer
        rows = (await client.get("/api/snapshot")).json()["sessions"]
        assert rows[0]["attention"]["state"] == "finished"
    assert (await client.get(f"/api/session/{session.id}")).json()["attention"]["session_id"] == session.id
    assert Runtime(Store(tmp / "nexus.db"), Bus()).attention.peek(session.id) == rt.attention.peek(session.id)

    assert (await client.post(f"/api/session/{session.id}/seen")).status_code == 204
    assert (await client.get("/api/attention")).json() == []
    assert _events(store, session)[-1] is None
    assert Runtime(Store(tmp / "nexus.db"), Bus()).attention.peek(session.id) is None


async def test_failed_but_not_after_a_user_interrupt_and_seen_all(env):
    rt, store, project, provider, client, _ = env
    failed, stopped, done = (_new(store, project, t) for t in ("failed", "stopped", "done"))
    provider.replies = [ValueError("boom")]
    await _run(rt, failed)
    provider.gate = asyncio.Event()
    rt.prompt(stopped.id, "go")
    await asyncio.sleep(0.05)
    await rt.interrupt(stopped.id)
    provider.gate, provider.replies = None, []
    await _run(rt, done)
    assert _state(rt, stopped) is None
    listed = (await client.get("/api/attention")).json()
    assert [(i["title"], i["attention"]["state"]) for i in listed] == [("failed", "failed"), ("done", "finished")]
    assert listed[0]["attention"]["reason"] == "boom"
    assert (await client.post("/api/attention/seen", json={"ids": [done.id]})).json() == {"seen": [done.id]}
    assert (await client.post("/api/attention/seen", json={})).json() == {"seen": [failed.id]}
    assert (await client.get("/api/attention")).json() == []


async def test_waiting_outranks_and_comes_from_a_sub_agent(env):
    rt, store, project, _, client, _ = env
    root = _new(store, project)
    child = _new(store, project, "child", parent=root)
    await _run(rt, root)
    future = asyncio.get_running_loop().create_future()
    rt.approvals["per_1"] = (child.id, future, {"id": "per_1", "tool": "bash"})
    rt.bus.publish("permission.asked", rt.approvals["per_1"][2], session_id=child.id)
    await rt.attention.settle()
    value = rt.attention.peek(root.id)
    assert (value["state"], value["session_id"], value["reason"]) == ("waiting", child.id, "approval: bash")
    assert rt.attention.peek(child.id) is None
    assert (await client.post("/api/attention/seen", json={})).json() == {"seen": []}
    assert "per_1" in rt.approvals and _state(rt, root) == "waiting"
    rt.approvals.clear()
    rt.bus.publish("permission.replied", {"id": "per_1"}, session_id=child.id)
    await rt.attention.settle()
    assert _state(rt, root) == "finished"
    rt._escalate(child, {"needed": "a key", "why": "no access"})
    await rt.attention.settle()
    assert _state(rt, root) == "waiting"
    future.cancel()


async def test_only_the_newest_continuation_carries_it(env):
    rt, store, project, *_ = env
    old = _new(store, project)
    carried = _new(store, project, "child", parent=old)
    await _run(rt, old)
    new = _new(store, project, "next", continued_from=old.id)
    with store.db:
        store.db.execute("update session set carried_to = ? where id = ?", (new.id, carried.id))
    rt.bus.publish("session.updated", {"id": new.id}, session_id=new.id)
    await rt.attention.settle()
    assert _state(rt, old) is None
    rt.questions["qst_1"] = type("Question", (), {"session_id": carried.id})()
    rt.bus.publish("question.asked", {}, session_id=carried.id)
    await rt.attention.settle()
    assert _state(rt, new) == "waiting" and _state(rt, old) is None
    rt.questions.clear()


async def test_automation_and_auto_archive(env):
    rt, store, project, *_ = env
    unseen = _new(store, project, "auto", launched_by="automation")
    seen = _new(store, project, "seen")
    await _run(rt, unseen)
    await _run(rt, seen)
    rt.mark_seen(seen.id)
    await rt.attention.settle()
    later = 10**10
    assert rt.archive_stale_sessions(older_than=1, now=later) == [seen.id]
    assert await rt.archive_stale_sessions_async(older_than=1, now=later) == []
    rt.archive_session(unseen.id, archived=True)  # by hand: still listed until seen
    await rt.attention.settle()
    assert _state(rt, unseen) == "finished"
    assert rt.manager.states([store.session(unseen.id)])[unseen.id] == "archived"
    rt.archive_session(unseen.id, archived=False)
    assert rt.manager.states([store.session(unseen.id)])[unseen.id] == "finished_unread"
    rt.mark_seen(unseen.id)
    await rt.attention.settle()
    assert rt.manager.states([store.session(unseen.id)])[unseen.id] == "idle"


async def test_upgrade_counts_existing_results_as_seen(env):
    rt, store, project, *_ = env
    session, failed = _new(store, project), _new(store, project, "failed")
    await _run(rt, session)
    store.finish_turn(store.start_turn(failed.id)["id"], "failed", error={"message": "boom"})
    with store.db:
        store.db.execute("drop table session_seen")
    rt.attention = Attention(rt)
    assert rt.attention.listing() == []
    await _run(rt, session)
    assert _state(rt, session) == "finished"


async def test_a_turn_recovered_after_the_upgrade_is_not_failed(env):
    _, store, project, *_, tmp = env
    cut = _new(store, project)
    store.start_turn(cut.id)  # running when the old Core died
    with store.db:
        store.db.execute("drop table session_seen")
    for _ in range(2):  # the first start after the upgrade, and a later restart
        other = Runtime(Store(tmp / "nexus.db"), Bus())
        other.recover()
        assert store.turns_for_session(cut.id)[-1]["status"] == "interrupted"
        assert other.attention.peek(cut.id) is None
        store.start_turn(cut.id)
    # A continuation that really fails is reported.
    store.finish_turn(store.turns_for_session(cut.id)[-1]["id"], "failed", error={"message": "boom"})
    assert Runtime(Store(tmp / "nexus.db"), Bus()).attention.peek(cut.id)["state"] == "failed"


def _git(cwd, *args):
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", *args], cwd=cwd, check=True,
                   capture_output=True)


async def test_review_of_a_linked_worktree(env):
    rt, store, project, *_, tmp = env
    repo, tree = tmp / "proj", tmp / "tree"
    _git(repo, "init", "-b", "main")
    _git(repo, "commit", "--allow-empty", "-m", "one")
    _git(repo, "worktree", "add", "-b", "feature", str(tree))
    session = _new(store, project, directory=str(tree))
    main = _new(store, project, "main")
    (tree / "a.txt").write_text("a")
    (repo / "b.txt").write_text("b")
    await _run(rt, session)
    await _run(rt, main)
    assert _state(rt, session) == "finished"  # unseen outranks review
    rt.mark_seen(session.id)
    await rt.attention.settle()
    rt.mark_seen(main.id)
    await rt.attention.settle()
    value = rt.attention.peek(session.id)
    assert (value["state"], value["reason"]) == ("review", "1 uncommitted change")
    assert _state(rt, main) is None
    assert Runtime(Store(tmp / "nexus.db"), Bus()).attention.peek(session.id) == value

    async def changed():
        rt.bus.publish("git.changed", {"workspace": str(tree)})
        await rt.attention.settle_all()

    _git(tree, "add", "a.txt")
    _git(tree, "commit", "-m", "two")
    await changed()
    assert rt.attention.peek(session.id)["reason"] == "1 commit ahead"
    rt.bus.publish("worktree.integrated", {"worktree": str(tree)})  # a squash leaves the branch ahead
    await rt.attention.settle_all()
    assert _state(rt, session) is None
    await changed()
    assert _state(rt, session) is None
    (tree / "c.txt").write_text("c")
    await changed()
    assert _state(rt, session) == "review"
    rt.archive_session(session.id, archived=True)
    await rt.attention.settle()
    assert _state(rt, session) is None
