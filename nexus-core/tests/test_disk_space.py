"""Disk space: monitoring thresholds and events, refusal below critical, disk_full turn errors."""
import sqlite3

import httpx
import pytest
from waiting import until

from nexus import diskspace
from nexus.llmhub.types import Done, PartDone, Text
from nexus.server import build_app, make_runtime

TOKEN = "t0ken"


class Scripted:
    name = "scripted"

    def __init__(self, replies):
        self.replies = list(replies)

    def body(self, req):
        return {"model": req.model}

    async def stream(self, req):
        for part in self.replies.pop(0):
            yield PartDone(part)
        yield Done("end_turn")


@pytest.fixture
def setup(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    diskspace.reset_for_tests()
    provider = Scripted([])
    from nexus import runtime as runtime_module

    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    from nexus.store import Store

    store = Store(tmp_path / "nexus.db")
    store.set_preference("model.last", "scripted/m")
    rt = make_runtime(store)
    app = build_app(rt, token=TOKEN, url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": f"Bearer {TOKEN}"})
    workspace = tmp_path / "proj"
    workspace.mkdir()
    yield rt, client, provider, workspace
    diskspace.reset_for_tests()


def reading(free: int) -> dict:
    return {"free_bytes": free, "path": "/scratch", "warning_bytes": 10 * 1024**3,
            "critical_bytes": 2 * 1024**3, "volumes": [{"name": "home", "path": "/scratch", "free_bytes": free,
                                                        "total_bytes": free * 2}], "checked_at": 1.0}


async def test_monitor_thresholds_hysteresis_and_one_event_per_change(monkeypatch):
    diskspace.reset_for_tests()
    events: list[tuple[str, dict]] = []
    folders = [{"path": "/home/u/.cargo/build/nexus-abc", "bytes": 123}]

    def measure(_paths=None):
        return READINGS.pop(0)

    def scan():
        return folders

    monkeypatch.setattr(diskspace, "measure", measure)
    monkeypatch.setattr(diskspace, "scan_build_folders", scan)
    GIB = 1024**3
    READINGS = [reading(20 * GIB), reading(9 * GIB), reading(9 * GIB), reading(GIB), reading(GIB + 1),
                reading(3 * GIB), reading(int(10.2 * GIB)), reading(11 * GIB)]
    publish = lambda kind, data, **kw: events.append((kind, data, kw))
    states = []
    for _ in range(8):
        states.append((await diskspace.refresh(publish))["state"])
    assert states == ["ok", "warning", "warning", "critical", "critical", "warning", "warning", "ok"]
    assert [kind for kind, _, _ in events] == ["disk.space"] * 4
    assert [data["state"] for _, data, _ in events] == ["warning", "critical", "warning", "ok"]
    assert [data["previous_state"] for _, data, _ in events] == ["ok", "warning", "critical", "warning"]
    assert events[0][1]["build_folders"] == folders
    assert events[1][1]["build_folders"] == folders
    assert "build_folders" not in events[3][1]
    assert all(kw == {} for _, _, kw in events)  # global: no session
    assert events[1][1]["message"].startswith("The disk is nearly full:")
    assert diskspace.critical() is False


async def test_info_and_doctor_expose_disk_and_build_folders_on_request(setup, monkeypatch):
    _, client, _, _ = setup
    body = (await client.get("/api/info")).json()
    assert set(body["disk"]) >= {"state", "free_bytes", "volumes", "message"}
    assert "build_folders" not in body["disk"]
    folders = [{"path": "/home/u/.cargo/build/nexus-abc", "bytes": 42}]
    monkeypatch.setattr(diskspace, "scan_build_folders", lambda limit=5: folders)
    asked = (await client.get("/api/info?disk_folders=1")).json()
    assert asked["disk"]["build_folders"] == folders
    from nexus import doctor

    monkeypatch.setattr(diskspace, "measure", lambda paths=None: reading(1024**3))
    row = doctor.check_disk()
    assert row["status"] == "fail" and "1.0 GB free" in row["detail"]
    assert "/home/u/.cargo/build/nexus-abc (42 B)" in row["detail"]


async def test_below_critical_refuses_new_turns_and_automations(setup):
    rt, client, provider, workspace = setup
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    diskspace.set_for_tests(reading(1024**3))
    assert diskspace.critical()
    refused = await client.post(f"/api/session/{sid}/prompt", json={"text": "hello"})
    assert refused.status_code == 409
    message = refused.json()["error"]
    assert "1.0 GB free" in message and "disk is nearly full" in message
    assert not rt.store.messages(sid)
    with pytest.raises(RuntimeError, match="1.0 GB free"):
        await rt.automations.run_now("auto_missing")
    from nexus.automations import service as service_module

    monkeypatch = pytest.MonkeyPatch()
    try:
        monkeypatch.setattr(service_module, "configured", lambda: {"enabled": True})
        monkeypatch.setattr(rt.automations, "reload", lambda: None)

        async def no_limits():
            return None

        monkeypatch.setattr(rt.automations, "check_limits", no_limits)
        assert await rt.automations.tick() == []
    finally:
        monkeypatch.undo()
    diskspace.set_for_tests(reading(50 * 1024**3))
    provider.replies = [[Text("done")]]
    accepted = await client.post(f"/api/session/{sid}/prompt", json={"text": "hello"})
    assert accepted.status_code == 202
    await until(lambda: sid not in rt.turns, "refused turn to finish after recovery")
    await rt.shutdown()


async def test_disk_full_write_ends_disk_full_and_continue_works(setup, monkeypatch):
    rt, client, provider, workspace = setup
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    real_append = rt.store.append_event
    failures = {"left": 1}

    def failing_append(event):
        if failures["left"] > 0 and event["type"] == "step_start":
            failures["left"] -= 1
            raise sqlite3.OperationalError("unable to open database file")
        return real_append(event)

    monkeypatch.setattr(rt.store, "append_event", failing_append)
    provider.replies = [[Text("first answer")]]
    assert (await client.post(f"/api/session/{sid}/prompt", json={"text": "keep me"})).status_code == 202
    await until(lambda: sid not in rt.turns, "disk-full turn to finish")
    errors = [event["data"] for event in rt.store.events(sid) if event["type"] == "session.error"]
    assert errors and errors[-1]["kind"] == "disk_full"
    assert "disk is full" in errors[-1]["message"] and "Continue" in errors[-1]["message"]
    turn = rt.store.turns_for_session(sid)[-1]
    assert turn["status"] == "failed" and turn["error"]["kind"] == "disk_full"
    messages = rt.store.messages(sid)
    assert [m.message.parts[0].text for m in messages] == ["keep me"]
    assert [m.seq for m in messages] == sorted({m.seq for m in messages})

    provider.replies = [[Text("continued")]]
    continued = await client.post(f"/api/session/{sid}/continue")
    assert continued.status_code == 202, continued.text
    await until(lambda: sid not in rt.turns, "continued turn to finish")
    after = rt.store.messages(sid)
    assert [m.message.parts[0].text for m in after] == ["keep me", "continued"]
    assert after[0].seq < after[1].seq
    await rt.shutdown()


async def test_writer_keeps_temp_store_in_memory(tmp_path):
    from nexus.store import Store

    store = Store(tmp_path / "nexus.db")
    assert store.db.execute("pragma temp_store").fetchone()[0] == 2
    store.close()


async def test_disk_full_before_prompt_save_keeps_acceptance_for_continue(setup, monkeypatch):
    rt, client, provider, workspace = setup
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    real_append = rt.store.append_message
    failures = {"left": 2}  # the turn's own prompt and the handler's immediate retry both fail

    def failing_append(*args, **kwargs):
        if failures["left"] > 0:
            failures["left"] -= 1
            raise sqlite3.OperationalError("database or disk is full")
        return real_append(*args, **kwargs)

    monkeypatch.setattr(rt.store, "append_message", failing_append)
    provider.replies = [[Text("never")]]
    assert (await client.post(f"/api/session/{sid}/prompt", json={"text": "keep me"})).status_code == 202
    await until(lambda: sid not in rt.turns, "prompt-loss turn to finish")
    errors = [event["data"] for event in rt.store.events(sid) if event["type"] == "session.error"]
    assert errors and errors[-1]["kind"] == "disk_full"
    assert rt.store.messages(sid) == []
    assert sid in rt._disk_full_prompts
    provider.replies = [[Text("continued")]]
    monkeypatch.setattr(rt.store, "append_message", real_append)
    continued = await client.post(f"/api/session/{sid}/continue")
    assert continued.status_code == 202, continued.text
    await until(lambda: sid not in rt.turns, "continued turn to finish")
    after = rt.store.messages(sid)
    assert [m.message.parts[0].text for m in after] == ["keep me", "continued"]
    assert [m.seq for m in after] == sorted({m.seq for m in after})
    await rt.shutdown()


async def test_disk_full_when_finishing_also_fails_continue_settles_the_turn(setup, monkeypatch):
    rt, client, provider, workspace = setup
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    real_append = rt.store.append_event
    real_finish = rt.store.finish_turn
    state = {"write": 1, "finish": 2}

    def failing_append(event):
        if state["write"] > 0 and event["type"] == "step_start":
            state["write"] -= 1
            raise sqlite3.OperationalError("database or disk is full")
        return real_append(event)

    def failing_finish(*args, **kwargs):
        if state["finish"] > 0:
            state["finish"] -= 1
            raise sqlite3.OperationalError("database or disk is full")
        return real_finish(*args, **kwargs)

    monkeypatch.setattr(rt.store, "append_event", failing_append)
    monkeypatch.setattr(rt.store, "finish_turn", failing_finish)
    provider.replies = [[Text("never")]]
    assert (await client.post(f"/api/session/{sid}/prompt", json={"text": "keep me"})).status_code == 202
    await until(lambda: sid not in rt.turns, "unclosed disk-full turn to stop")
    turn = rt.store.turns_for_session(sid)[-1]
    assert turn["status"] == "running"  # its closing write failed too
    assert len(rt._disk_full_turns) == 1
    monkeypatch.setattr(rt.store, "finish_turn", real_finish)
    provider.replies = [[Text("continued")]]
    continued = await client.post(f"/api/session/{sid}/continue")
    assert continued.status_code == 202, continued.text
    await until(lambda: sid not in rt.turns, "continued turn to finish")
    assert [m.message.parts[0].text for m in rt.store.messages(sid)] == ["keep me", "continued"]
    await rt.shutdown()
