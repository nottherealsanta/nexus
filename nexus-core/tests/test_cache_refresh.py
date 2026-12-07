import asyncio
import json
from collections import deque

import httpx
import pytest
from conftest import remembering
from waiting import until

from nexus import runtime as runtime_module
from nexus.cache_warmer import CacheWarmer
from nexus.config import ConfigFile
from nexus.llmhub.anthropic import AnthropicProvider
from nexus.llmhub.types import Done, PartDone, Text, ToolCall
from nexus.server import build_app, make_runtime
from nexus.store import Store

TOKEN = "t0ken"


class Auth:
    async def headers(self):
        return {"authorization": "Bearer test"}


class Clock:
    def __init__(self):
        self.now = 0.0
        self.waiters = []

    async def sleep(self, delay):
        future = asyncio.get_running_loop().create_future()
        self.waiters.append((self.now + delay, future))
        await future

    def pending(self):
        return [deadline for deadline, future in self.waiters if not future.done()]

    async def advance(self, seconds):
        self.now += seconds
        for deadline, future in self.waiters:
            if deadline <= self.now and not future.done():
                future.set_result(None)
        await asyncio.sleep(0)
        await asyncio.sleep(0)

    async def tick(self, seconds):
        """Advance only once a warmer is asleep, so its next deadline is current."""
        await until(self.pending, "a warmer to sleep")
        await self.advance(seconds)


def _sse(events):
    return "".join(f"event: {name}\ndata: {json.dumps(data)}\n\n" for name, data in events)


def _text_reply(text):
    return _sse([
        ("message_start", {"type": "message_start", "message": {"id": "msg", "content": [], "usage": {"input_tokens": 5}}}),
        ("content_block_start", {"type": "content_block_start", "index": 0,
                                 "content_block": {"type": "text", "text": ""}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
                                 "delta": {"type": "text_delta", "text": text}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                           "usage": {"output_tokens": 1}}),
        ("message_stop", {"type": "message_stop"}),
    ])


def _tool_reply(name, args):
    return _sse([
        ("message_start", {"type": "message_start", "message": {"id": "msg", "content": [], "usage": {"input_tokens": 5}}}),
        ("content_block_start", {"type": "content_block_start", "index": 0,
                                 "content_block": {"type": "tool_use", "id": "c1", "name": name, "input": {}}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
                                 "delta": {"type": "input_json_delta", "partial_json": json.dumps(args)}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "tool_use"},
                           "usage": {"output_tokens": 1}}),
        ("message_stop", {"type": "message_stop"}),
    ])


def _prewarm_reply(hit):
    return {"type": "message", "id": "msg_warm", "content": [], "stop_reason": "max_tokens",
            "usage": {"input_tokens": 5,
                      "cache_read_input_tokens": 50 if hit else 0,
                      "cache_creation_input_tokens": 0 if hit else 50,
                      "output_tokens": 0}}


class FakeAnthropic:
    """An Anthropic provider over a mock transport, scripting real replies and recording refreshes."""

    def __init__(self, script, *, hits=None, gate=None):
        self.script = list(script)
        self.hits = deque(hits or [])
        self.gate = gate
        self.calls = []
        self.call_headers = []
        self.refreshes = []
        self.refresh_headers = []
        self.refresh_started = asyncio.Event()
        self.refresh_cancelled = asyncio.Event()
        self.client = httpx.AsyncClient(transport=httpx.MockTransport(self.handle))
        self.provider = AnthropicProvider(Auth(), client=self.client)

    async def handle(self, request):
        body = json.loads(request.content)
        if not body.get("stream"):
            self.refreshes.append(body)
            self.refresh_headers.append(dict(request.headers))
            if self.gate is not None:
                self.refresh_started.set()
                try:
                    await self.gate.wait()
                finally:
                    self.refresh_cancelled.set()
            return httpx.Response(200, json=_prewarm_reply(self.hits.popleft() if self.hits else True))
        self.calls.append(body)
        self.call_headers.append(dict(request.headers))
        while True:
            action = self.script.pop(0)
            if action[0] == "gate":
                await action[1].wait()
                continue
            break
        if action[0] == "tool":
            text = _tool_reply(action[1], action[2])
        else:
            text = _text_reply(action[1])
        return httpx.Response(200, text=text, headers={"content-type": "text/event-stream"})


class Scripted:
    name = "scripted"

    def __init__(self, replies):
        self.replies = list(replies)
        self.requests = []

    def body(self, request):
        return {}

    async def stream(self, request):
        self.requests.append(request)
        parts = self.replies.pop(0)
        for part in parts:
            yield PartDone(part)
        yield Done("tool_calls" if any(isinstance(part, ToolCall) for part in parts) else "end_turn")


@pytest.fixture
def env(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    workspace = tmp_path / "proj"
    (workspace / ".agents" / "agents").mkdir(parents=True)
    (workspace / ".agents" / "agents" / "helper.md").write_text(
        "---\ndescription: Helps\nmodel: claude/child\n---\nYou help.\n")
    providers = {}
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (providers[ref.partition("/")[2]], ref.partition("/")[2]))
    monkeypatch.setattr(runtime_module, "connected", lambda: ["claude"])
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "claude/parent"))
    clock = Clock()
    rt.cache_warmer_factory = lambda: CacheWarmer(clock=lambda: clock.now, sleep=clock.sleep, long_delay=10)
    app = build_app(rt, token=TOKEN, url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": f"Bearer {TOKEN}"})
    return rt, client, providers, workspace, clock


async def _session(client, workspace, agent="orchestrate"):
    response = await client.post("/api/session", json={"directory": str(workspace), "agent": agent})
    assert response.status_code == 200, response.text
    return response.json()


async def _idle(rt):
    await until(lambda: not rt.turns, "every turn to finish")


async def _tool_started(rt, session_id, count=1):
    await until(lambda: len([event for event in rt.store.events(session_id, limit=5000)
                             if event["type"] == "tool_start"]) >= count, "the tool to start")


def _slow_bash(flag):
    return {"command": f"while [ ! -e {flag} ]; do sleep 0.01; done"}


def _wire_refresh_events(rt, session_id):
    return [event for event in rt.store.events(session_id, limit=5000)
            if event["type"].startswith("wire_") and event["data"].get("cache_refresh")]


@pytest.mark.asyncio
async def test_refresh_body_matches_the_real_request_and_repeats(env):
    rt, client, providers, workspace, clock = env
    flag = workspace / "go"
    parent = FakeAnthropic([("tool", "bash", _slow_bash(flag)), ("text", "done")])
    providers["parent"] = parent.provider
    session = await _session(client, workspace)
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})
    await _tool_started(rt, session["id"])

    await clock.tick(10)
    await until(lambda: len(parent.refreshes) == 1, "the first refresh")
    await clock.tick(10)
    await until(lambda: len(parent.refreshes) == 2, "the repeated refresh")

    expected = {**parent.calls[0], "max_tokens": 0, "stream": False}
    assert parent.refreshes == [expected, expected]
    header_diff = {key: value for key, value in parent.call_headers[0].items()
                   if parent.refresh_headers[0].get(key) != value}
    assert set(header_diff) <= {"accept", "content-length"}

    flag.write_text("")
    await _idle(rt)
    assert len(parent.calls) == 2
    messages = (await client.get(f"/api/session/{session['id']}/message")).json()
    assert [message["role"] for message in messages] == ["user", "assistant", "tool", "assistant"]
    assistants = [message["parts"][0] for message in messages if message["role"] == "assistant"]
    assert assistants[0]["type"] == "tool_call" and assistants[1]["text"] == "done"
    events = rt.store.events(session["id"], limit=5000)
    assert len(rt.store.turns_for_session(session["id"])) == 1
    assert [event["type"] for event in events].count("step_start") == 2
    assert [event["type"] for event in events].count("message.added") == 4

    await until(lambda: rt.store.session_usage(session["id"])["models"]["claude/parent"]["requests"] == 4,
                "the session usage ledger")
    usage = rt.store.session_usage(session["id"])["models"]["claude/parent"]
    assert usage["cached"] == 100  # two refreshes at 50 cached tokens each
    assert len(_wire_refresh_events(rt, session["id"])) == 6  # request, response and event per refresh
    assert not [event for event in rt.store.events(session["id"], limit=5000)
                if event["type"] == "usage" and event["data"].get("cache_refresh")]


@pytest.mark.asyncio
async def test_a_new_real_request_cancels_an_inflight_refresh_and_rearms(env):
    rt, client, providers, workspace, clock = env
    first, second = workspace / "first", workspace / "second"
    gate = asyncio.Event()
    parent = FakeAnthropic([("tool", "bash", _slow_bash(first)),
                            ("tool", "bash", _slow_bash(second)),
                            ("text", "done")], gate=gate)
    providers["parent"] = parent.provider
    session = await _session(client, workspace)
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})
    await _tool_started(rt, session["id"])

    await clock.tick(10)
    await parent.refresh_started.wait()
    first.write_text("")
    await parent.refresh_cancelled.wait()
    await _tool_started(rt, session["id"], count=2)

    await clock.tick(10)
    await until(lambda: len(parent.refreshes) == 2, "the re-armed refresh")
    assert parent.refreshes[-1] == {**parent.calls[1], "max_tokens": 0, "stream": False}
    assert parent.calls[1] != parent.calls[0]

    second.write_text("")
    await _idle(rt)


@pytest.mark.asyncio
async def test_an_idle_parent_warms_while_a_wait_false_child_runs(env):
    rt, client, providers, workspace, clock = env
    child_gate = asyncio.Event()
    parent = FakeAnthropic([("tool", "session", {"agent": "helper", "prompt": "look", "wait": False}),
                            ("text", "waiting")])
    child = FakeAnthropic([("gate", child_gate), ("text", "found it")])
    providers["parent"], providers["child"] = parent.provider, child.provider
    session = await _session(client, workspace)
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})

    await until(lambda: session["id"] not in rt.turns and rt.turns, "the parent turn to end under a child")
    assert session["id"] in rt.notify.values()
    await clock.tick(10)
    await until(lambda: len(parent.refreshes) == 1, "the idle parent's refresh")
    await clock.tick(10)
    await until(lambda: len(parent.refreshes) == 2, "the idle parent's repeated refresh")

    child_gate.set()
    await _idle(rt)
    count = len(parent.refreshes)
    await clock.advance(50)
    await asyncio.sleep(0.02)
    assert len(parent.refreshes) == count


@pytest.mark.asyncio
async def test_interrupt_stops_refreshes(env):
    rt, client, providers, workspace, clock = env
    flag = workspace / "go"
    parent = FakeAnthropic([("tool", "bash", _slow_bash(flag)), ("text", "done")])
    providers["parent"] = parent.provider
    session = await _session(client, workspace)
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})
    await _tool_started(rt, session["id"])
    await clock.tick(10)
    await until(lambda: len(parent.refreshes) == 1, "the first refresh")

    await client.post(f"/api/session/{session['id']}/interrupt")
    await _idle(rt)
    count = len(parent.refreshes)
    await clock.advance(100)
    await asyncio.sleep(0.02)
    assert len(parent.refreshes) == count


@pytest.mark.asyncio
async def test_a_cache_miss_stops_further_refreshes(env):
    rt, client, providers, workspace, clock = env
    flag = workspace / "go"
    parent = FakeAnthropic([("tool", "bash", _slow_bash(flag)), ("text", "done")], hits=[False])
    providers["parent"] = parent.provider
    session = await _session(client, workspace)
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})
    await _tool_started(rt, session["id"])
    await clock.tick(10)
    await until(lambda: len(parent.refreshes) == 1, "the missed refresh")
    await clock.advance(100)
    await asyncio.sleep(0.02)
    assert len(parent.refreshes) == 1

    flag.write_text("")
    await _idle(rt)
    await until(lambda: rt.store.session_usage(session["id"])["models"]["claude/parent"]["requests"] == 3,
                "the miss in the ledger")


@pytest.mark.asyncio
async def test_the_setting_off_disables_warming(env):
    rt, client, providers, workspace, clock = env
    config = ConfigFile()
    config.patch(config.read()["revision"], {"sessions.keep_cache_warm": False}, [])
    flag = workspace / "go"
    parent = FakeAnthropic([("tool", "bash", _slow_bash(flag)), ("text", "done")])
    providers["parent"] = parent.provider
    session = await _session(client, workspace)
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})
    await _tool_started(rt, session["id"])
    await clock.advance(100)
    await asyncio.sleep(0.02)
    assert parent.refreshes == []
    flag.write_text("")
    await _idle(rt)


@pytest.mark.asyncio
async def test_a_non_anthropic_provider_never_warms(env):
    rt, client, providers, workspace, clock = env
    flag = workspace / "go"
    parent = Scripted([[ToolCall("c1", "bash", json.dumps(_slow_bash(flag)))], [Text("done")]])
    providers["parent"] = parent
    session = await _session(client, workspace)
    await client.post(f"/api/session/{session['id']}/prompt", json={"text": "go"})
    await _tool_started(rt, session["id"])
    await clock.advance(100)
    await asyncio.sleep(0.02)
    assert session["id"] not in rt.warmers
    flag.write_text("")
    await _idle(rt)
    assert len(parent.requests) == 2
