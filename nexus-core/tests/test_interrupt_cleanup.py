"""A second cancellation during a turn's cleanup must not leave the session busy (plan 25, 22.11)."""

# ruff: noqa: F811
from __future__ import annotations

import asyncio
from unittest.mock import AsyncMock

import pytest
from test_inputs_integration import (  # noqa: F401  (inputs_runtime and setup_inputs are fixtures)
    _inputs,
    _session,
    _user_texts,
    _wait_until,
    inputs_runtime,
    setup_inputs,
)


class _Gate:
    """Hold the first call of one await until `release` is set."""

    def __init__(self) -> None:
        self.entered = asyncio.Event()
        self.release = asyncio.Event()

    def wrap(self, real):
        async def held(*args, **kwargs):
            if not self.entered.is_set():
                self.entered.set()
                await self.release.wait()
            return await real(*args, **kwargs)

        return held


class _Stream:
    def __init__(self, stream, gate: _Gate) -> None:
        self.stream = stream
        self.aclose = gate.wrap(stream.aclose)

    def __aiter__(self):
        return self

    async def __anext__(self):
        return await anext(self.stream)


def _install(point: str, runtime, monkeypatch) -> _Gate:
    gate = _Gate()
    if point == "settle":
        monkeypatch.setattr(runtime._store.w, "save_assistant_message",
                            gate.wrap(runtime._store.w.save_assistant_message), raising=False)
    elif point == "aclose":
        build = runtime._agent

        def agent(*args, **kwargs):
            built = build(*args, **kwargs)
            turn = built.turn
            built.turn = lambda *a, **k: _Stream(turn(*a, **k), gate)
            return built

        monkeypatch.setattr(runtime, "_agent", agent)
    else:
        owner, name = (runtime.browser, "turn_ended") if point == "browser" else (runtime, point)
        monkeypatch.setattr(owner, name, gate.wrap(getattr(owner, name)))
    return gate


def _arm(point: str, runtime, session_id: str) -> None:
    """Give the two optional cleanup waits something to do."""
    if point == "_cache_waiting":
        runtime.warmers[session_id] = AsyncMock()
    elif point == "_deliver":
        runtime.notify[session_id] = "ses_gone"


def _record(runtime, monkeypatch) -> list[tuple[str, dict, str | None]]:
    events = []
    publish, apublish = runtime.bus.publish, runtime.bus.apublish

    def record(kind, data, **kwargs):
        events.append((kind, data, kwargs.get("session_id")))
        return publish(kind, data, **kwargs)

    async def arecord(kind, data, **kwargs):
        events.append((kind, data, kwargs.get("session_id")))
        return await apublish(kind, data, **kwargs)

    monkeypatch.setattr(runtime.bus, "publish", record)
    monkeypatch.setattr(runtime.bus, "apublish", arecord)
    return events


def _assert_closed_once(events, session_id: str, turn_id: str) -> None:
    mine = [(kind, data) for kind, data, sid in events if sid == session_id]
    assert [d["status"] for k, d in mine if k == "session.status" and d.get("turn_id") == turn_id
            and d["status"] != "busy"] == ["idle"]
    assert [k for k, _ in mine].count("turn.summary") == 1


async def _next_prompt_runs(runtime, client, provider, session_id: str) -> None:
    before = len(provider.requests)
    sent = await client.post(f"/api/session/{session_id}/prompt", json={"text": "after"})
    assert sent.status_code == 202, sent.text
    await _wait_until(lambda: session_id not in runtime.turns and len(provider.requests) > before, "next prompt did not run")
    assert "after" in _user_texts(provider.requests[before])


@pytest.mark.parametrize("point", ["settle", "aclose", "publish_turn_summary", "browser", "_cache_waiting", "_deliver"])
async def test_second_interrupt_during_cleanup(setup_inputs, monkeypatch, point):
    runtime, client, provider, workspace = setup_inputs
    session_id = await _session(client, workspace)
    events = _record(runtime, monkeypatch)
    gate = _install(point, runtime, monkeypatch)
    _arm(point, runtime, session_id)
    provider.pause_before_done = point != "settle"
    sent = await client.post(f"/api/session/{session_id}/prompt", json={"text": "long"})
    turn_id, task = sent.json()["turn_id"], runtime.turns[session_id]
    await asyncio.wait_for((gate if point == "settle" else provider).entered.wait(), 3)
    queued = await client.post(f"/api/session/{session_id}/prompt", json={"text": "later", "mode": "queue"})
    assert queued.status_code == 202

    first = asyncio.ensure_future(runtime.interrupt(session_id))
    await asyncio.wait_for(gate.entered.wait(), 3)
    # What concurrent interrupts do, also after the turn has left `runtime.turns`.
    for _ in range(2):
        await asyncio.sleep(0.02)
        task.cancel()
    await asyncio.sleep(0.02)
    gate.release.set()

    await asyncio.wait_for(first, 3)
    await asyncio.wait_for(asyncio.wait({task}), 3)
    assert session_id not in runtime.turns
    _assert_closed_once(events, session_id, turn_id)
    state = await _inputs(client, session_id)
    assert state["held"] is True and len(state["inputs"]) == 1
    provider.open_gate()
    await _next_prompt_runs(runtime, client, provider, session_id)


@pytest.mark.parametrize("point", ["publish_turn_summary", "browser", "_auto_handoff", "_cache_waiting", "_deliver"])
async def test_interrupts_during_a_completed_turns_cleanup(setup_inputs, monkeypatch, point):
    runtime, client, provider, workspace = setup_inputs
    session_id = await _session(client, workspace)
    if point == "_auto_handoff":  # only a named child hands off inside its turn
        parent_id = await _session(client, workspace)
        with runtime.store.db:
            runtime.store.db.execute("update session set parent_id = ? where id = ?", (parent_id, session_id))
        runtime.background_requests = True
        monkeypatch.setattr(runtime, "_model_ref", lambda _: "other/model")
    _arm(point, runtime, session_id)
    events = _record(runtime, monkeypatch)
    gate = _install(point, runtime, monkeypatch)
    sent = await client.post(f"/api/session/{session_id}/prompt", json={"text": "short"})
    assert sent.status_code == 202, sent.text
    turn_id, task = sent.json()["turn_id"], runtime.turns[session_id]
    await asyncio.wait_for(gate.entered.wait(), 3)

    for _ in range(2):
        task.cancel()
        await asyncio.sleep(0.02)
    gate.release.set()

    await asyncio.wait_for(asyncio.wait({task}), 3)
    assert session_id not in runtime.turns
    _assert_closed_once(events, session_id, turn_id)
    runtime.background_requests = False
    await _next_prompt_runs(runtime, client, provider, session_id)


async def test_cancelling_the_interrupter_is_not_swallowed(setup_inputs, monkeypatch):
    runtime, client, provider, workspace = setup_inputs
    session_id = await _session(client, workspace)
    gate = _install("browser", runtime, monkeypatch)
    provider.pause_before_done = True
    await client.post(f"/api/session/{session_id}/prompt", json={"text": "long"})
    await asyncio.wait_for(provider.entered.wait(), 3)
    interrupter = asyncio.ensure_future(runtime.interrupt(session_id))
    await asyncio.wait_for(gate.entered.wait(), 3)
    interrupter.cancel()
    await asyncio.sleep(0.02)
    gate.release.set()
    with pytest.raises(asyncio.CancelledError):
        await asyncio.wait_for(interrupter, 3)
    await _wait_until(lambda: session_id not in runtime.turns, "session stayed busy")
