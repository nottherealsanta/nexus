"""Response speed metrics: exact tokens/sec, retry reset, live estimates and persistence."""
from __future__ import annotations

import asyncio

import httpx
import pytest
from conftest import remembering

from nexus import runtime as runtime_module
from nexus.codec import to_json
from nexus.live import RequestSpeed, SpeedMeter
from nexus.llmhub.types import Done, PartDone, ProviderError, Text, TextDelta, Usage
from nexus.retry import RetryPolicy
from nexus.server import build_app, make_runtime
from nexus.store import Store

TOKEN = "t0ken"


class Clock:
    def __init__(self, now: float = 100.0) -> None:
        self.now = now

    def __call__(self) -> float:
        return self.now

    def set(self, now: float) -> None:
        self.now = now


class Events:
    name = "scripted"

    def __init__(self) -> None:
        self.replies: list[list] = []

    def body(self, req):
        return {"model": req.model}

    async def stream(self, req):
        for item in self.replies.pop(0):
            if isinstance(item, Exception):
                raise item
            if callable(item):
                item()
            else:
                yield item


@pytest.fixture
def daemon(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    provider = Events()
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/m"))
    rt.retry_policy = RetryPolicy(max_attempts=3, base_delay=0.0, max_wait=0.0, max_elapsed=1.0)
    app = build_app(rt, token=TOKEN, url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": f"Bearer {TOKEN}"})
    workspace = tmp_path / "proj"
    workspace.mkdir()
    yield rt, client, provider, workspace
    rt.store.close()


async def _idle(rt, session_id):
    for _ in range(300):
        if session_id not in rt.turns:
            return
        await asyncio.sleep(0.01)
    raise AssertionError("turn did not finish")


async def _run(rt, client, provider, workspace, events):
    provider.replies = [events]
    session = (await client.post("/api/session", json={"directory": str(workspace)})).json()
    sub = rt.bus.open()
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})
    await _idle(rt, session["id"])
    live = []
    while not sub._queue.empty():
        event = sub._queue.get_nowait()
        if event is not None and event["type"] == "request_speed":
            live.append(event)
    sub.close()
    turn = rt.store.turns_for_session(session["id"])[-1]
    return session, turn, rt.store.requests_for_turn(turn["id"]), live


def test_speed_meter_exact_throttle_reset_and_nulls():
    clock = Clock()
    meter = SpeedMeter(clock)

    assert meter.exact(10, clock()) is None  # no first delta
    assert meter.delta(4) is None  # first delta starts the window, no live emit yet
    clock.set(100.5)
    assert meter.delta(4) is None
    clock.set(101.0)
    assert meter.delta(4) == 101.0
    assert meter.estimate(101.0) == pytest.approx(3.0)  # 12 chars / 4 / 1 s
    clock.set(101.5)
    assert meter.delta(4) is None  # throttled to at most once per second
    clock.set(102.0)
    assert meter.delta(4) == 102.0
    clock.set(104.0)
    assert meter.exact(16, 104.0) == pytest.approx(4.0)
    assert meter.exact(None, 104.0) is None

    meter.reset()
    clock.set(300.0)
    assert meter.delta(4) is None
    clock.set(300.04)
    assert meter.exact(16, 300.04) is None  # window under 0.05 s

    meter.reset()
    assert meter.first_output_at is None
    clock.set(200.0)
    assert meter.delta(8) is None
    clock.set(202.0)
    assert meter.exact(10, 202.0) == pytest.approx(5.0)  # reset discarded the old window
    assert to_json(RequestSpeed("req_1", 5.0, False)) == {
        "type": "request_speed", "request_id": "req_1", "tokens_per_sec": 5.0, "estimated": False}


async def test_runtime_persists_exact_tps_into_request_and_turn_summary(daemon, monkeypatch):
    rt, client, provider, workspace = daemon
    clock = Clock()
    monkeypatch.setattr(runtime_module, "WALL_CLOCK", clock)
    events = [TextDelta("hi"), lambda: clock.set(104.0), PartDone(Text("hi")), Usage(10, 0, 8, 0),
              Done("end_turn")]
    session, turn, [request], live = await _run(rt, client, provider, workspace, events)

    assert request["first_output_at"] == 100.0
    assert request["output_tps"] == pytest.approx(2.0)
    summary = rt.store.turn_summary(turn["id"])
    assert summary["requests"][0]["first_output_at"] == 100.0
    assert summary["requests"][0]["output_tps"] == pytest.approx(2.0)
    page = rt.store.turn_summaries(session["id"])
    assert page["turns"][-1]["requests"][0]["output_tps"] == pytest.approx(2.0)
    [final] = [event for event in live if event["data"]["estimated"] is False]
    assert final["id"] is None
    assert final["data"] == {"type": "request_speed", "request_id": request["id"],
                             "tokens_per_sec": pytest.approx(2.0), "estimated": False}


async def test_runtime_live_speed_events_are_throttled_and_final_is_exact(daemon, monkeypatch):
    rt, client, provider, workspace = daemon
    clock = Clock()
    monkeypatch.setattr(runtime_module, "WALL_CLOCK", clock)
    events = [
        TextDelta("aaaa"), lambda: clock.set(100.5), TextDelta("bbbb"),
        lambda: clock.set(101.0), TextDelta("cccc"),
        lambda: clock.set(101.5), TextDelta("dddd"),
        lambda: clock.set(102.0), TextDelta("eeee"),
        lambda: clock.set(103.0), TextDelta("ffff"),
        lambda: clock.set(104.0), PartDone(Text("aaaabbbbccccddddeeeeffff")),
        Usage(10, 0, 16, 0), Done("end_turn"),
    ]
    _, _, [request], live = await _run(rt, client, provider, workspace, events)
    speeds = [event["data"] for event in live]
    estimated = [speed for speed in speeds if speed["estimated"]]
    assert [(speed["tokens_per_sec"]) for speed in estimated] == [
        pytest.approx(3.0), pytest.approx(2.5), pytest.approx(2.0)]
    assert all(speed["request_id"] == request["id"] for speed in speeds)
    assert speeds[-1] == {"type": "request_speed", "request_id": request["id"],
                          "tokens_per_sec": pytest.approx(4.0), "estimated": False}
    assert request["output_tps"] == pytest.approx(4.0)


async def test_runtime_missing_usage_and_retry_reset(daemon, monkeypatch):
    rt, client, provider, workspace = daemon
    clock = Clock()
    monkeypatch.setattr(runtime_module, "WALL_CLOCK", clock)
    events = [TextDelta("hi"), lambda: clock.set(102.0), PartDone(Text("hi")), Done("end_turn")]
    _, _, [request], live = await _run(rt, client, provider, workspace, events)
    assert request["first_output_at"] == 100.0
    assert request["output_tps"] is None
    assert live[-1]["data"] == {"type": "request_speed", "request_id": request["id"],
                                "tokens_per_sec": None, "estimated": False}

    # A retry starts a fresh window; only the successful attempt's delta-to-Done counts.
    provider.replies = [
        [ProviderError("busy", status=503, phase="response")],
        [lambda: clock.set(200.0), TextDelta("ok"), lambda: clock.set(204.0), PartDone(Text("ok")),
         Usage(10, 0, 10, 0), Done("end_turn")],
    ]
    session = (await client.post("/api/session", json={"directory": str(workspace)})).json()
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})
    await _idle(rt, session["id"])
    turn = rt.store.turns_for_session(session["id"])[-1]
    [retried] = rt.store.requests_for_turn(turn["id"])
    assert retried["first_output_at"] == 200.0
    assert retried["output_tps"] == pytest.approx(2.5)
