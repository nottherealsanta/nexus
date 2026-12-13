"""Scheduled sends: API validation, atomic firing, late delivery, cancellation and crash recovery."""
import asyncio
from datetime import UTC, datetime

import httpx
import pytest
from conftest import remembering

from nexus import runtime as runtime_module
from nexus.llmhub.types import Done, PartDone, Text
from nexus.runtime import Conflict
from nexus.scheduled_sends.service import ScheduledSendService
from nexus.scheduled_sends.store import ScheduledSendStore
from nexus.server import build_app, make_runtime
from nexus.store import Store


class Scripted:
    name = "scripted"

    def __init__(self):
        self.requests = []

    def body(self, req):
        return {"instructions": req.instructions}

    async def stream(self, req):
        self.requests.append(req)
        yield PartDone(Text("done"))
        yield Done("end_turn")


class Clock:
    def __init__(self, now):
        self.now = now

    def __call__(self):
        return self.now


@pytest.fixture
async def env(tmp_path, monkeypatch):
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    provider = Scripted()
    def provider_for(ref):
        if ref.startswith("nope/"):
            raise ValueError(f"unknown provider {ref.partition('/')[0]}")
        return provider, ref.partition("/")[2]

    monkeypatch.setattr(runtime_module, "provider_for", provider_for)
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/m"))
    rt.scheduled_sends.provider_for = provider_for
    clock = Clock(1_000_000.0)
    rt.scheduled_sends.clock = clock
    app = build_app(rt, token="t", url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": "Bearer t"})
    repo = tmp_path / "repo"
    repo.mkdir()
    project = rt.open_project(str(repo))
    yield rt, client, provider, project, repo, clock
    await rt.scheduled_sends.stop()
    await rt.automations.stop()
    await rt.shutdown()


async def settle(rt):
    for _ in range(1000):
        if not rt.turns:
            return
        await asyncio.sleep(0.01)
    raise AssertionError("still running")


def at(clock, seconds=60):
    return datetime.fromtimestamp(clock.now + seconds, UTC).isoformat()


async def test_create_list_and_cancel_publish_events(env):
    rt, client, _provider, project, _repo, clock = env
    events = []
    publish = rt.bus.publish
    rt.bus.publish = lambda kind, data=None, *a, **k: (events.append((kind, data)), publish(kind, data, *a, **k))[1]

    response = await client.post("/api/scheduled-sends", json={
        "project": project.id, "model": "scripted/m", "text": "hello later", "deliver_at": at(clock)})
    assert response.status_code == 201
    record = response.json()["scheduled_send"]
    assert record["id"].startswith("ss_") and record["state"] == "pending"
    assert record["project_name"] == project.name
    assert record["project"] == project.id and record["worktree"] is False and record["session_id"] is None
    assert record["late"] is False and record["error"] is None
    assert record["deliver_at"].endswith("Z") and record["created_at"].endswith("Z")
    assert events[-1][0] == "scheduled_send.updated" and events[-1][1]["scheduled_send"]["id"] == record["id"]

    listing = (await client.get("/api/scheduled-sends")).json()["scheduled_sends"]
    assert [item["id"] for item in listing] == [record["id"]]
    assert (await client.get("/api/scheduled-sends", params={"all": "1"})).json()["scheduled_sends"]

    cancelled = await client.delete(f"/api/scheduled-sends/{record['id']}")
    assert cancelled.status_code == 200
    assert cancelled.json()["scheduled_send"]["state"] == "cancelled"
    assert (await client.get("/api/scheduled-sends")).json()["scheduled_sends"] == []
    finished = (await client.get("/api/scheduled-sends", params={"all": "1"})).json()["scheduled_sends"]
    assert [item["state"] for item in finished] == ["cancelled"]
    assert (await client.delete(f"/api/scheduled-sends/{record['id']}")).status_code == 409
    assert (await client.delete("/api/scheduled-sends/ss_nope")).status_code == 404


async def test_validation_errors(env):
    _rt, client, _provider, project, _repo, clock = env
    good = {"project": project.id, "text": "hi", "deliver_at": at(clock)}
    for body, status in [
        ({**good, "text": ""}, 400),
        ({**good, "text": "   "}, 400),
        ({**good, "deliver_at": "not a time"}, 400),
        ({**good, "deliver_at": datetime.fromtimestamp(clock.now, UTC).replace(tzinfo=None).isoformat()}, 400),
        ({**good, "deliver_at": at(clock, -61)}, 400),
        ({**good, "project": "prj_nope"}, 400),
        ({**good, "agent": "nope"}, 400),
        ({**good, "model": "nope/nope"}, 400),
        ({**good, "worktree": "yes"}, 400),
        ({"text": "hi", "deliver_at": at(clock)}, 400),
    ]:
        response = await client.post("/api/scheduled-sends", json=body)
        assert response.status_code == status, (body, response.text)


async def test_due_send_creates_a_session_with_the_requested_fields_and_first_prompt(env):
    rt, _client, _provider, project, _repo, clock = env
    record = rt.scheduled_sends.create(
        project=project.id, agent="build", model="scripted/m", effort="high", worktree=False,
        text="the scheduled message", deliver_at=at(clock, 30))

    assert await rt.scheduled_sends.tick() == []
    clock.now += 31
    fired = await rt.scheduled_sends.tick()
    await settle(rt)

    assert len(fired) == 1
    assert fired[0]["state"] == "sent" and fired[0]["session_id"] and fired[0]["sent_at"]
    session = rt.session(fired[0]["session_id"])
    assert session.project_id == project.id
    assert session.agent == "build" and session.model == "scripted/m" and session.effort == "high"
    assert session.launched_by == "scheduled"
    messages = rt.store.messages(session.id)
    assert messages[0].origin == "scheduled"
    assert messages[0].message.parts[0].text == "the scheduled message"
    assert rt.scheduled_sends.store.get(record["id"])["late"] is False


async def test_a_send_after_downtime_is_late_and_a_reopened_store_still_fires_once(env, tmp_path):
    rt, _client, provider, project, _repo, clock = env
    rt.scheduled_sends.create(project=project.id, model="scripted/m", text="late hello", deliver_at=at(clock, 10))
    path = rt.scheduled_sends.store.path
    rt.scheduled_sends.store.close()

    later = Clock(clock.now + 3600)
    recreated = ScheduledSendService(rt, store=ScheduledSendStore(path), clock=later)
    recreated.provider_for = lambda ref: (provider, ref.partition("/")[2])
    fired = await recreated.tick(now=later.now)
    await settle(rt)
    assert len(fired) == 1 and fired[0]["state"] == "sent"
    assert fired[0]["late"] is True
    assert await recreated.tick(now=later.now) == []
    recreated.store.close()


async def test_tick_twice_and_send_now_never_fire_twice(env):
    rt, _client, _provider, project, _repo, clock = env
    rt.scheduled_sends.create(project=project.id, model="scripted/m", text="once", deliver_at=at(clock, 10))
    clock.now += 11
    first = await rt.scheduled_sends.tick()
    await settle(rt)
    assert len(first) == 1 and first[0]["state"] == "sent"
    assert await rt.scheduled_sends.tick() == []
    with pytest.raises(Conflict, match="pending"):
        await rt.scheduled_sends.send_now(first[0]["id"])

    again = rt.scheduled_sends.create(project=project.id, model="scripted/m", text="now", deliver_at=at(clock, 5000))
    sent = await rt.scheduled_sends.send_now(again["id"])
    await settle(rt)
    assert sent["state"] == "sent" and sent["session_id"]
    assert await rt.scheduled_sends.tick() == []


async def test_cancel_after_sent_is_a_conflict_over_http(env):
    rt, client, _provider, project, _repo, clock = env
    record = rt.scheduled_sends.create(project=project.id, model="scripted/m", text="gone", deliver_at=at(clock))
    response = await client.post(f"/api/scheduled-sends/{record['id']}/send-now")
    assert response.status_code == 200
    sent = response.json()["scheduled_send"]
    assert sent["state"] == "sent" and sent["session_id"]
    await settle(rt)
    response = await client.delete(f"/api/scheduled-sends/{sent['id']}")
    assert response.status_code == 409
    assert (await client.post("/api/scheduled-sends/ss_nope/send-now")).status_code == 404


async def test_failure_sets_failed_and_publishes(env):
    rt, _client, _provider, project, _repo, clock = env
    record = rt.scheduled_sends.create(project=project.id, model="scripted/m", text="broken", deliver_at=at(clock, 0))

    async def fail(*_args, **_kwargs):
        raise RuntimeError("session creation failed")

    rt.create_session_ready = fail
    events = []
    publish = rt.bus.publish
    rt.bus.publish = lambda kind, data=None, *a, **k: (events.append((kind, data)), publish(kind, data, *a, **k))[1]
    fired = await rt.scheduled_sends.tick()
    assert len(fired) == 1
    failed = rt.scheduled_sends.store.get(record["id"])
    assert failed["state"] == "failed" and "session creation failed" in failed["error"]
    assert any(kind == "scheduled_send.updated" and data["scheduled_send"]["state"] == "failed"
               for kind, data in events)


async def test_an_interrupted_firing_is_failed_on_start_and_never_refired(env):
    rt, _client, _provider, project, _repo, clock = env
    record = rt.scheduled_sends.create(project=project.id, model="scripted/m", text="crash", deliver_at=at(clock, -30))
    claimed = rt.scheduled_sends.store.claim(record["id"], clock.now)
    assert claimed is not None
    rt.scheduled_sends.store.db.execute(
        "update scheduled_send set firing_at = ? where id = ?", (clock.now - 200, record["id"]))
    rt.scheduled_sends.store.db.commit()

    rt.scheduled_sends.start()
    await rt.scheduled_sends.stop()
    failed = rt.scheduled_sends.store.get(record["id"])
    assert failed["state"] == "failed" and failed["error"] == "interrupted"
    assert await rt.scheduled_sends.tick() == []


async def test_a_tick_after_a_quick_restart_fails_a_stuck_firing_but_never_an_in_flight_one(env):
    rt, _client, _provider, project, _repo, clock = env
    record = rt.scheduled_sends.create(project=project.id, model="scripted/m", text="stuck", deliver_at=at(clock, 3600))
    assert rt.scheduled_sends.store.claim(record["id"], clock.now) is not None

    clock.now += 60
    assert await rt.scheduled_sends.tick() == []
    assert rt.scheduled_sends.store.get(record["id"])["state"] == "firing"

    rt.scheduled_sends._inflight.add(record["id"])
    clock.now += 61
    assert await rt.scheduled_sends.tick() == []
    assert rt.scheduled_sends.store.get(record["id"])["state"] == "firing"

    rt.scheduled_sends._inflight.discard(record["id"])
    assert await rt.scheduled_sends.tick() == []
    failed = rt.scheduled_sends.store.get(record["id"])
    assert failed["state"] == "failed" and failed["error"] == "interrupted"
    assert await rt.scheduled_sends.tick() == []


async def test_create_from_directory_and_defaults_are_recorded(env, tmp_path):
    rt, _client, _provider, _project, _repo, clock = env
    other = tmp_path / "other"
    other.mkdir()
    payload = {"directory": str(other), "text": "via directory", "deliver_at": at(clock)}
    # Call the service directly so the test can assert directory-only resolution.
    record = rt.scheduled_sends.create(directory=str(other), model="scripted/m", text=payload["text"],
                                          deliver_at=payload["deliver_at"])
    assert record["directory"] == str(other)
    assert rt.project(record["project"]).path == str(other.resolve())
    assert record["agent"] is None and record["model"] == "scripted/m" and record["effort"] is None

def capture(rt):
    events = []
    publish = rt.bus.publish
    rt.bus.publish = lambda kind, data=None, *a, **k: (events.append((kind, data)), publish(kind, data, *a, **k))[1]
    return events


async def test_post_without_a_model_is_a_400(env):
    _rt, client, _provider, project, _repo, clock = env
    for extra in ({}, {"model": None}, {"model": ""}):
        response = await client.post("/api/scheduled-sends", json={
            "project": project.id, "text": "x", "deliver_at": at(clock)} | extra)
        assert response.status_code == 400
        assert "choose a model first" in response.text


async def test_project_missing_at_fire_time_fails_without_a_session(env):
    rt, client, _provider, project, _repo, clock = env
    record = rt.scheduled_sends.create(project=project.id, model="scripted/m", text="hi", deliver_at=at(clock, 0))
    rt.scheduled_sends.store.db.execute("update scheduled_send set project = 'prj_gone' where id = ?", (record["id"],))
    rt.scheduled_sends.store.db.commit()
    before = len(rt.store.sessions())
    events = capture(rt)
    await rt.scheduled_sends.tick()
    failed = rt.scheduled_sends.store.get(record["id"])
    assert failed["state"] == "failed" and failed["error"] == "project no longer exists"
    assert len(rt.store.sessions()) == before
    assert any(k == "scheduled_send.updated" and d["scheduled_send"]["state"] == "failed" for k, d in events)
    listing = (await client.get("/api/scheduled-sends")).json()["scheduled_sends"]
    assert [item["id"] for item in listing] == [record["id"]] and listing[0]["dismissed"] is False


async def test_invalid_model_or_agent_at_fire_time_fails_without_a_session(env):
    rt, client, _provider, project, _repo, clock = env
    for fields, text in (({"agent": "ghost"}, "agent ghost"), ({"model": "scripted/m"}, "model nope/x")):
        record = rt.scheduled_sends.create(project=project.id, model="scripted/m", text="hi", deliver_at=at(clock, 0))
        column, value = ("agent", "ghost") if "agent" in fields else ("model", "nope/x")
        rt.scheduled_sends.store.db.execute(f"update scheduled_send set {column} = ? where id = ?",
                                            (value, record["id"]))
        rt.scheduled_sends.store.db.commit()
        before = len(rt.store.sessions())
        await rt.scheduled_sends.tick()
        failed = rt.scheduled_sends.store.get(record["id"])
        assert failed["state"] == "failed" and text in failed["error"] and "no longer valid" in failed["error"]
        assert len(rt.store.sessions()) == before
    listing = (await client.get("/api/scheduled-sends")).json()["scheduled_sends"]
    assert len(listing) == 2


async def test_a_refused_prompt_deletes_the_session_and_fails_the_record(env):
    rt, _client, _provider, project, _repo, clock = env
    record = rt.scheduled_sends.create(project=project.id, model="scripted/m", text="hi", deliver_at=at(clock, 0))
    before = len(rt.store.sessions())

    def refuse(*_args, **_kwargs):
        raise Conflict("turn refused")

    rt.prompt = refuse
    events = capture(rt)
    await rt.scheduled_sends.tick()
    failed = rt.scheduled_sends.store.get(record["id"])
    assert failed["state"] == "failed" and failed["error"] == "turn refused"
    assert len(rt.store.sessions()) == before
    assert any("deleted" in k for k, _d in events)


async def test_dismissing_a_failed_send_hides_it_from_the_default_list(env):
    rt, client, _provider, project, _repo, clock = env
    record = rt.scheduled_sends.create(project=project.id, model="scripted/m", text="hi", deliver_at=at(clock, 0))
    rt.scheduled_sends.store.db.execute("update scheduled_send set project = 'prj_gone' where id = ?", (record["id"],))
    rt.scheduled_sends.store.db.commit()
    await rt.scheduled_sends.tick()
    clock.now += 30 * 24 * 3600  # failed records stay of any age
    assert len((await client.get("/api/scheduled-sends")).json()["scheduled_sends"]) == 1
    events = capture(rt)
    response = await client.delete(f"/api/scheduled-sends/{record['id']}")
    assert response.status_code == 200 and response.json()["scheduled_send"]["dismissed"] is True
    assert events[-1][0] == "scheduled_send.updated" and events[-1][1]["scheduled_send"]["dismissed"] is True
    assert (await client.get("/api/scheduled-sends")).json()["scheduled_sends"] == []
    assert (await client.delete(f"/api/scheduled-sends/{record['id']}")).status_code == 409


async def test_dismissed_shows_with_all_and_sent_cannot_be_deleted(env):
    rt, client, _provider, project, _repo, clock = env
    failed = rt.scheduled_sends.create(project=project.id, model="scripted/m", text="a", deliver_at=at(clock, 0))
    rt.scheduled_sends.store.db.execute("update scheduled_send set project = 'prj_gone' where id = ?", (failed["id"],))
    rt.scheduled_sends.store.db.commit()
    sent = rt.scheduled_sends.create(project=project.id, model="scripted/m", text="b", deliver_at=at(clock, 0))
    await rt.scheduled_sends.tick()
    await settle(rt)
    assert rt.scheduled_sends.store.get(sent["id"])["state"] == "sent"
    assert (await client.delete(f"/api/scheduled-sends/{failed['id']}")).status_code == 200
    assert (await client.delete(f"/api/scheduled-sends/{sent['id']}")).status_code == 409
    everything = (await client.get("/api/scheduled-sends", params={"all": "1"})).json()["scheduled_sends"]
    assert {item["id"] for item in everything} == {failed["id"], sent["id"]}


async def test_an_interrupted_record_shows_in_the_default_list_and_old_dbs_migrate(env, tmp_path):
    rt, client, _provider, project, _repo, clock = env
    record = rt.scheduled_sends.create(project=project.id, model="scripted/m", text="c", deliver_at=at(clock, -30))
    rt.scheduled_sends.store.claim(record["id"], clock.now - 500)
    rt.scheduled_sends.start()
    await rt.scheduled_sends.stop()
    listing = (await client.get("/api/scheduled-sends")).json()["scheduled_sends"]
    assert [(i["id"], i["error"], i["dismissed"]) for i in listing] == [(record["id"], "interrupted", False)]

    import sqlite3
    old = tmp_path / "old.db"
    db = sqlite3.connect(old)
    db.executescript("create table scheduled_send (id text primary key, project text not null, directory text, "
                     "agent text, model text, effort text, worktree integer not null default 0, text text not null, "
                     "deliver_at real not null, created_at real not null, state text not null, firing_at real, "
                     "session_id text, sent_at real, late integer not null default 0, error text);"
                     "insert into scheduled_send (id, project, text, deliver_at, created_at, state, error) "
                     "values ('ss_old', 'p', 't', 1, 1, 'failed', 'x')")
    db.commit()
    db.close()
    store = ScheduledSendStore(old)
    assert store.get("ss_old")["dismissed"] is False and store.get("ss_old")["project_name"] is None
    assert store.dismiss("ss_old")["dismissed"] is True
    store.close()
