"""Wake-word listener lease and speech playback HTTP API (plan 83, Core side)."""

from __future__ import annotations

import asyncio
import time
from typing import Any

import httpx
import pytest

from nexus.server import build_app, make_runtime
from nexus.store import Store
from nexus.voice.speech import SpeechService
from nexus.wake import DETACH_GRACE_SECONDS, HEARTBEAT_SECONDS, LEASE_TTL_SECONDS

TOKEN = "wake-test-token"


class Clock:
    def __init__(self) -> None:
        self.mono = time.monotonic()

    def monotonic(self) -> float:
        return self.mono

    def advance(self, seconds: float) -> None:
        self.mono += seconds


class FakeStream:
    """Enough of `nexus.eventlog.Stream` for ClientViews; closing it runs detach listeners."""

    def __init__(self, stream_id: str) -> None:
        self.stream_id = stream_id
        self.listeners: list[Any] = []
        self.closed = False

    def add_close_listener(self, listener: Any) -> None:
        self.listeners.append(listener)

    def close(self) -> None:
        if self.closed:
            return
        self.closed = True
        for listener in list(self.listeners):
            listener(self)


@pytest.fixture
async def api(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    (tmp_path / "home").mkdir()
    async def no_warm(self, repo=None, voice=None):
        return None
    monkeypatch.setattr(SpeechService, "warm", no_warm)
    runtime = make_runtime(Store(tmp_path / "nexus.db"))
    app = build_app(runtime, token=TOKEN, url="http://test")
    async with app.router.lifespan_context(app), httpx.AsyncClient(
        transport=httpx.ASGITransport(app=app), base_url="http://test",
        headers={"authorization": f"Bearer {TOKEN}"},
    ) as client:
        yield runtime, app, client
    runtime.store.close()


async def open_stream(app: Any, client: httpx.AsyncClient, stream_id: str = "s1",
                      client_id: str = "tui") -> FakeStream:
    stream = FakeStream(stream_id)
    app.state.client_views.attach(stream)
    response = await client.post("/api/client/view",
                                 json={"stream_id": stream_id, "client_id": client_id})
    assert response.status_code == 200, response.text
    return stream


async def acquire(client: httpx.AsyncClient, stream_id: str = "s1",
                  client_id: str = "tui") -> str:
    response = await client.post("/api/wake/listener",
                                 json={"client_id": client_id, "stream_id": stream_id})
    assert response.status_code == 200, response.text
    body = response.json()
    assert body["lease_seconds"] == LEASE_TTL_SECONDS
    assert body["heartbeat_seconds"] == HEARTBEAT_SECONDS
    assert isinstance(body["token"], str) and len(body["token"]) >= 16
    return body["token"]


async def wait_event(subscription: Any, type_: str, *, timeout: float = 2.0) -> dict[str, Any]:
    async def seek() -> dict[str, Any]:
        while True:
            event = await subscription.get()
            if event is None:
                raise AssertionError("event stream ended")
            if event["type"] == type_:
                return event

    return await asyncio.wait_for(seek(), timeout)


@pytest.mark.asyncio
async def test_listener_acquire_get_and_event(api) -> None:
    runtime, app, client = api
    await open_stream(app, client, "s1", "tui")
    assert (await client.get("/api/wake/listener")).json() == {
        "holder_client_id": None, "since": None}
    subscription = runtime.bus.open()
    token = await acquire(client, "s1", "tui")
    event = await wait_event(subscription, "wake.listener")
    subscription.close()
    assert event["id"] is None and event["session_id"] is None
    assert event["data"]["holder_client_id"] == "tui"
    assert isinstance(event["data"]["since"], float)
    assert set(event["data"]) == {"holder_client_id", "since"}
    state = (await client.get("/api/wake/listener")).json()
    assert state == {"holder_client_id": "tui", "since": event["data"]["since"]}
    assert token not in str(state)


@pytest.mark.asyncio
async def test_latest_acquire_wins_and_first_holder_stops_listening(api) -> None:
    runtime, app, client = api
    await open_stream(app, client, "s1", "tui")
    await open_stream(app, client, "s2", "rune")
    subscription = runtime.bus.open()
    first_token = await acquire(client, "s1", "tui")
    first = await wait_event(subscription, "wake.listener")
    assert first["data"]["holder_client_id"] == "tui"
    second_token = await acquire(client, "s2", "rune")
    takeover = await wait_event(subscription, "wake.listener")
    subscription.close()
    assert takeover["data"]["holder_client_id"] == "rune"
    assert takeover["data"]["since"] >= first["data"]["since"]
    assert (await client.get("/api/wake/listener")).json()["holder_client_id"] == "rune"
    assert second_token != first_token
    old = await client.post("/api/wake", json={
        "token": first_token, "phrase": "nexus", "score": 0.9, "at": "t"})
    assert old.status_code == 409 and old.json()["code"] == "not_holder"
    assert first_token not in str(takeover)


@pytest.mark.asyncio
async def test_heartbeat_renews_lease_until_expiry(api) -> None:
    runtime, app, client = api
    await open_stream(app, client, "s1", "tui")
    clock = Clock()
    app.state.wake.monotonic = clock.monotonic
    token = await acquire(client, "s1", "tui")
    clock.advance(15)
    renewed = await client.post("/api/wake/listener/heartbeat", json={"token": token})
    assert renewed.status_code == 200
    assert renewed.json()["holder_client_id"] == "tui"
    clock.advance(10)
    assert (await client.get("/api/wake/listener")).json()["holder_client_id"] == "tui"
    clock.advance(11)
    subscription = runtime.bus.open()
    app.state.wake.sweep()
    event = await wait_event(subscription, "wake.listener")
    subscription.close()
    assert event["data"] == {"holder_client_id": None, "since": None}
    expired = await client.post("/api/wake/listener/heartbeat", json={"token": token})
    assert expired.status_code == 409 and expired.json()["code"] == "not_holder"


@pytest.mark.asyncio
async def test_release_is_idempotent_and_publishes(api) -> None:
    runtime, app, client = api
    await open_stream(app, client, "s1", "tui")
    token = await acquire(client, "s1", "tui")
    subscription = runtime.bus.open()
    released = await client.post("/api/wake/listener/release", json={"token": token})
    assert released.status_code == 204
    event = await wait_event(subscription, "wake.listener")
    assert event["data"] == {"holder_client_id": None, "since": None}
    again = await client.post("/api/wake/listener/release", json={"token": token})
    assert again.status_code == 204
    with pytest.raises(TimeoutError):
        await asyncio.wait_for(subscription.get(), 0.05)
    subscription.close()
    assert (await client.get("/api/wake/listener")).json() == {
        "holder_client_id": None, "since": None}


@pytest.mark.asyncio
async def test_lease_expiry_publishes_and_rejects_detection(api) -> None:
    runtime, app, client = api
    await open_stream(app, client, "s1", "tui")
    clock = Clock()
    app.state.wake.monotonic = clock.monotonic
    token = await acquire(client, "s1", "tui")
    subscription = runtime.bus.open()
    clock.advance(LEASE_TTL_SECONDS + 1)
    app.state.wake.sweep()
    event = await wait_event(subscription, "wake.listener")
    subscription.close()
    assert event["data"] == {"holder_client_id": None, "since": None}
    assert (await client.get("/api/wake/listener")).json() == {
        "holder_client_id": None, "since": None}
    late = await client.post("/api/wake", json={
        "token": token, "phrase": "nexus", "score": 0.5, "at": 1.0})
    assert late.status_code == 409 and late.json()["code"] == "not_holder"


@pytest.mark.asyncio
async def test_stream_detach_gets_grace_then_releases(api) -> None:
    runtime, app, client = api
    stream = await open_stream(app, client, "s1", "tui")
    clock = Clock()
    app.state.wake.monotonic = clock.monotonic
    await acquire(client, "s1", "tui")
    subscription = runtime.bus.open()
    stream.close()
    clock.advance(DETACH_GRACE_SECONDS - 1)
    app.state.wake.sweep()
    assert (await client.get("/api/wake/listener")).json()["holder_client_id"] == "tui"
    with pytest.raises(TimeoutError):
        await asyncio.wait_for(subscription.get(), 0.05)
    clock.advance(2)
    app.state.wake.sweep()
    event = await wait_event(subscription, "wake.listener")
    subscription.close()
    assert event["data"] == {"holder_client_id": None, "since": None}
    assert (await client.get("/api/wake/listener")).json() == {
        "holder_client_id": None, "since": None}


@pytest.mark.asyncio
async def test_detection_from_holder_publishes_exact_event(api) -> None:
    runtime, app, client = api
    await open_stream(app, client, "s1", "tui")
    token = await acquire(client, "s1", "tui")
    subscription = runtime.bus.open()
    response = await client.post("/api/wake", json={
        "token": token, "phrase": "hey_nexus", "score": 0.875, "at": "2026-12-16T10:00:00Z"})
    assert response.status_code == 202
    event = await wait_event(subscription, "wake.detected")
    subscription.close()
    assert event["id"] is None and event["session_id"] is None
    assert event["data"] == {
        "client_id": "tui", "phrase": "hey_nexus", "score": 0.875,
        "at": "2026-12-16T10:00:00Z"}
    assert event["type"] == "wake.detected"
    assert token not in str(event)


@pytest.mark.asyncio
async def test_detection_rejects_non_holder_and_bad_body(api) -> None:
    runtime, app, client = api
    await open_stream(app, client, "s1", "tui")
    await open_stream(app, client, "s2", "rune")
    token = await acquire(client, "s1", "tui")
    await acquire(client, "s2", "rune")
    subscription = runtime.bus.open()
    non_holder = await client.post("/api/wake", json={
        "token": token, "phrase": "nexus", "score": 0.5, "at": 2.0})
    assert non_holder.status_code == 409 and non_holder.json()["code"] == "not_holder"
    bogus = await client.post("/api/wake", json={
        "token": "x" * 43, "phrase": "nexus", "score": 0.5, "at": 2.0})
    assert bogus.status_code == 409
    valid = {"token": token, "phrase": "nexus", "score": 0.5, "at": 2.0}
    bad_bodies = [
        {key: value for key, value in valid.items() if key != "token"},
        {**valid, "token": 3},
        {**valid, "phrase": "wake_word"},
        {**valid, "phrase": None},
        {**valid, "score": 1.01},
        {**valid, "score": -0.01},
        {**valid, "score": True},
        {**valid, "score": "high"},
        {key: value for key, value in valid.items() if key != "at"},
        {**valid, "at": None},
    ]
    for body in bad_bodies:
        response = await client.post("/api/wake", json=body)
        assert response.status_code == 400, (body, response.text)
    assert (await client.post("/api/wake", content=b"not json")).status_code == 400
    with pytest.raises(TimeoutError):
        await asyncio.wait_for(subscription.get(), 0.05)
    subscription.close()


@pytest.mark.asyncio
async def test_playback_aggregates_two_clients_and_clears_on_detach(api) -> None:
    runtime, app, client = api
    tui = await open_stream(app, client, "s1", "tui")
    rune = await open_stream(app, client, "s2", "rune")
    assert (await client.get("/api/voice/playback")).json() == {
        "playing": False, "client_ids": []}
    subscription = runtime.bus.open()
    on = await client.post("/api/voice/playback", json={
        "client_id": "tui", "stream_id": "s1", "playing": True})
    assert on.status_code == 200 and on.json() == {"playing": True, "client_ids": ["tui"]}
    first_event = await wait_event(subscription, "voice.playback")
    assert first_event["id"] is None and first_event["session_id"] is None
    assert first_event["data"] == {"playing": True, "client_ids": ["tui"]}
    both = await client.post("/api/voice/playback", json={
        "client_id": "rune", "stream_id": "s2", "playing": True})
    assert both.json() == {"playing": True, "client_ids": ["rune", "tui"]}
    second_event = await wait_event(subscription, "voice.playback")
    assert second_event["data"] == {"playing": True, "client_ids": ["rune", "tui"]}
    tui.close()
    detach_event = await wait_event(subscription, "voice.playback")
    assert detach_event["data"] == {"playing": True, "client_ids": ["rune"]}
    assert (await client.get("/api/voice/playback")).json() == {
        "playing": True, "client_ids": ["rune"]}
    off = await client.post("/api/voice/playback", json={
        "client_id": "rune", "stream_id": "s2", "playing": False})
    assert off.json() == {"playing": False, "client_ids": []}
    clear_event = await wait_event(subscription, "voice.playback")
    assert clear_event["data"] == {"playing": False, "client_ids": []}
    rune.close()
    subscription.close()
    assert (await client.get("/api/voice/playback")).json() == {
        "playing": False, "client_ids": []}


@pytest.mark.asyncio
async def test_playback_detach_clears_single_client_and_validates_body(api) -> None:
    runtime, app, client = api
    stream = await open_stream(app, client, "s1", "tui")
    subscription = runtime.bus.open()
    assert (await client.post("/api/voice/playback", json={
        "client_id": "tui", "stream_id": "s1", "playing": True})).status_code == 200
    await wait_event(subscription, "voice.playback")
    stream.close()
    event = await wait_event(subscription, "voice.playback")
    subscription.close()
    assert event["data"] == {"playing": False, "client_ids": []}
    assert (await client.get("/api/voice/playback")).json() == {
        "playing": False, "client_ids": []}
    await open_stream(app, client, "s2", "rune")
    for body in (
        {"client_id": "rune", "stream_id": "s2", "playing": "yes"},
        {"client_id": "rune", "stream_id": "s2"},
        {"client_id": "tui", "stream_id": "s2", "playing": True},
        {"client_id": "rune", "stream_id": "missing", "playing": True},
    ):
        response = await client.post("/api/voice/playback", json=body)
        assert response.status_code in (400, 409), (body, response.text)
