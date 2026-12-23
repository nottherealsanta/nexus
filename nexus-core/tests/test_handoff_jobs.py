"""A background shell that outlives a handoff tells the continuation, never the session that handed off.

Waking the old session starts a second copy of the task beside the continuation, in the same folder.
"""
import asyncio
import time

import pytest
from test_children import DeltaScripted, Scripted, UsageScripted, _call, _idle, _start_parent, env  # noqa: F401
from waiting import until

from nexus import runtime as runtime_module
from nexus.bash_jobs import Job
from nexus.llmhub.types import ProviderError, Text


def _job(rt, session, job_id="job_x", *, started=None):
    job = Job(job_id, session.id, rt._root(session).id, "cargo test", session.directory, None, started or time.time())
    rt.jobs.items[job.id] = job
    return job


def _finish(job):
    job.finished, job.exit_code = time.time(), 0


def _notices(rt, session_id):
    return [p.text for m in rt.store.messages(session_id) for p in m.message.parts
            if isinstance(p, Text) and "Background Shell Done" in p.text]


def _turns(rt, session_id):
    return len(rt.store.turns_for_session(session_id))


def _continuations(rt, session_id):
    return [r["id"] for r in rt.store.db.execute("select id from session where continued_from = ?", (session_id,))]


class GatedSummary(UsageScripted):
    """Holds the second request, the handoff summary, until `summary` opens."""

    summary: asyncio.Event

    async def stream(self, req):
        if len(self.requests) == 1:
            self.gate = self.summary
        async for event in super().stream(req):
            yield event


async def _handed_off_child(rt, client, providers, workspace, monkeypatch, *, extra=()):
    monkeypatch.setattr(runtime_module.Runtime, "background_requests", True)
    providers["parent"] = Scripted([[_call("c1", agent="helper", prompt="work", wait=False, title="Worker")],
                                    [Text("started")], [Text("noted")], [Text("noted")], [Text("noted")]])
    providers["child"] = GatedSummary(
        [[Text("first answer")], [Text("## Goal\nContinue the work")], [Text("continued answer")], *extra],
        usages=[350000, 5, 5, 5, 5])
    providers["child"].summary = asyncio.Event()
    parent = await _start_parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    return parent


async def test_a_job_finishing_after_a_child_handoff_wakes_only_the_continuation(env, monkeypatch):  # noqa: F811
    rt, client, providers, workspace = env
    parent = await _handed_off_child(rt, client, providers, workspace, monkeypatch, extra=[[Text("saw the job")]])
    providers["child"].summary.set()
    await _idle(rt)
    children = rt.store.children(parent["id"])
    old = next(c for c in children if c.continued_from is None)
    new = next(c for c in children if c.continued_from == old.id)
    job = _job(rt, old, started=old.created)
    turns = _turns(rt, old.id)

    _finish(job)
    await rt._job_finished(job)
    await _idle(rt)

    assert _notices(rt, old.id) == [] and _turns(rt, old.id) == turns, "the old session stays asleep"
    [notice] = _notices(rt, new.id)
    assert job.id in notice
    assert _continuations(rt, old.id) == [new.id], "no second copy of the task"


async def test_a_notice_and_a_message_arriving_during_a_child_handoff_move_to_the_continuation(env, monkeypatch):  # noqa: F811
    rt, client, providers, workspace = env
    parent = await _handed_off_child(rt, client, providers, workspace, monkeypatch,
                                     extra=[[Text("read both")], [Text("read the message")]])
    await until(lambda: any(s in rt.handoffs for s in rt.turns), "the child handoff to start")
    [old] = rt.store.children(parent["id"])
    job = _job(rt, old, started=old.created)
    _finish(job)
    await rt._job_finished(job)
    rt.prompt(old.id, "one more thing", mode="queue")
    providers["child"].summary.set()
    await _idle(rt)

    [new_id] = _continuations(rt, old.id)
    assert _notices(rt, old.id) == [] and len(_notices(rt, new_id)) == 1
    texts = {sid: [p.text for m in rt.store.messages(sid) for p in m.message.parts if isinstance(p, Text)]
             for sid in (old.id, new_id)}
    assert "one more thing" not in texts[old.id] and texts[new_id].count("one more thing") == 1
    assert rt.inputs.list(old.id) == [] and rt.inputs.list(new_id) == []


@pytest.mark.parametrize("succeeds", [True, False])
async def test_a_job_finishing_during_a_root_handoff_is_delivered_once_when_it_settles(env, succeeds):  # noqa: F811
    rt, client, providers, workspace = env
    providers["parent"] = DeltaScripted([[Text("hello")]])
    session = await _start_parent(client, workspace)
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})
    await _idle(rt)
    old = rt.store.session(session["id"])
    job = _job(rt, old)
    gate = asyncio.Event()
    providers["parent"].gate = gate
    providers["parent"].replies = [[Text("## Goal\nX")], [Text("continued")], [Text("saw it")], [Text("spare")]]
    if not succeeds:
        async def broken(request):
            providers["parent"].requests.append(request)
            await gate.wait()
            providers["parent"].stream = original
            raise ProviderError("no summary")
            yield  # pragma: no cover - makes this an async generator
        original = providers["parent"].stream
        providers["parent"].stream = broken
        providers["parent"].replies = [[Text("saw it")], [Text("spare")]]
    before = len(providers["parent"].requests)
    task = asyncio.ensure_future(client.post(f"/api/session/{old.id}/handoff"))
    await until(lambda: len(providers["parent"].requests) > before, "the handoff request to start")

    _finish(job)
    await rt._job_finished(job)
    assert _notices(rt, old.id) == [], "nothing is delivered while the handoff runs"
    gate.set()
    response = await task
    await _idle(rt)

    target = response.json()["session"]["id"] if succeeds else old.id
    assert (response.status_code == 201) is succeeds, response.text
    assert len(_notices(rt, target)) == 1
    if succeeds:
        assert _notices(rt, old.id) == [] and _continuations(rt, old.id) == [target]
    assert rt.deferred_jobs == {}


async def test_the_continuation_can_use_old_jobs_and_an_old_session_keeps_its_own_new_ones(env):  # noqa: F811
    rt, client, providers, workspace = env
    providers["parent"] = DeltaScripted([[Text("hello")], [Text("## Goal\nX")], [Text("continued")], [Text("own job")]])
    session = await _start_parent(client, workspace)
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})
    await _idle(rt)
    old = rt.store.session(session["id"])
    inherited = _job(rt, old, "job_inherited")
    new_id = (await client.post(f"/api/session/{old.id}/handoff")).json()["session"]["id"]
    await _idle(rt)

    assert rt._job_root(inherited.id, new_id) == old.id
    assert rt.jobs.get(inherited.id, root=rt._job_root(inherited.id, new_id)) is inherited
    other = await _start_parent(client, workspace)
    assert rt._job_root(inherited.id, other["id"]) == other["id"], "an unrelated session gets no access"

    # The user went back to the old session and started this one there.
    own = _job(rt, old, "job_own", started=rt.store.session(new_id).created + 1)
    _finish(own)
    await rt._job_finished(own)
    await _idle(rt)
    assert len(_notices(rt, old.id)) == 1 and _notices(rt, new_id) == []
