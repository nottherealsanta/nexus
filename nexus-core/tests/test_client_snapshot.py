"""Consistent snapshot and reconnecting client stream (Step 11.5)."""
from __future__ import annotations

import asyncio

import httpx
import pytest
from conftest import remembering

from nexus import runtime as runtime_module
from nexus.client import Client
from nexus.llmhub.types import Done, PartDone, Text, ToolCall
from nexus.server import build_app, make_runtime
from nexus.store import Store

TOKEN = "t0ken"


class Scripted:
    name = "scripted"

    def __init__(self) -> None:
        self.replies = []
        self.requests = []
        self.entered = asyncio.Event()
        self.gate: asyncio.Event | None = None

    def body(self, req):
        return {"model": req.model, "messages": len(req.messages)}

    async def stream(self, req):
        self.requests.append(req)
        self.entered.set()
        gate, self.gate = self.gate, None
        if gate is not None:
            await gate.wait()
        for part in self.replies.pop(0):
            yield PartDone(part)
        yield Done("end_turn")


@pytest.fixture
def daemon(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    provider = Scripted()
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "scripted/m"))
    app = build_app(rt, token=TOKEN, url="http://test")
    transport = httpx.ASGITransport(app=app)
    http = httpx.AsyncClient(transport=transport, base_url="http://test",
                             headers={"authorization": f"Bearer {TOKEN}"})
    client = Client("http://test", TOKEN)
    client.http = http
    workspace = tmp_path / "proj"
    workspace.mkdir()
    return rt, client, provider, workspace


async def _idle(rt, session_id):
    for _ in range(300):
        if session_id not in rt.turns:
            return
        await asyncio.sleep(0.01)
    raise AssertionError("turn did not finish")


async def test_snapshot_has_a_watermark_state_and_a_bounded_session_view(daemon):
    rt, client, provider, workspace = daemon
    provider.replies = [[Text("one")], [Text("two")]]
    project = await client.call("POST", "/api/project", {"path": str(workspace)})
    session = await client.call("POST", "/api/session", {"project": project["id"]})
    await client.call("POST", f"/api/session/{session['id']}/prompt", {"text": "first"})
    await _idle(rt, session["id"])
    await client.call("POST", f"/api/session/{session['id']}/prompt", {"text": "second"})
    await _idle(rt, session["id"])
    await rt.attention.settle()  # session.attention follows the turn

    snapshot = await client.snapshot(session["id"], message_limit=2)
    assert snapshot["watermark"]["generation"] == rt.store.log_generation()
    assert snapshot["watermark"]["head"] == rt.store.log_head()
    assert snapshot["watermark"]["head_cursor"].endswith(f":{rt.store.log_head()}")
    assert [p["id"] for p in snapshot["projects"]] == [project["id"]]
    assert [s["id"] for s in snapshot["sessions"]] == [session["id"]]
    current = await client.call("GET", f"/api/session/{session['id']}")
    assert snapshot["sessions"][0]["revision"] == current["revision"]
    assert snapshot["running"] == [] and snapshot["approvals"] == [] and snapshot["questions"] == []
    selected = snapshot["selected"]
    assert selected["session_id"] == session["id"] and selected["messages_more"] is True
    assert len(selected["messages"]) == 2 and selected["messages"][-1]["role"] == "assistant"
    assert selected["messages"][-1]["parts"][0]["type"] == "text"


async def test_snapshot_reports_a_running_turn_and_a_pending_approval(daemon):
    rt, client, provider, workspace = daemon
    provider.replies = [[ToolCall("c1", "bash", '{"command": "true"}')], [Text("done")]]
    session = await client.call("POST", "/api/session", {"directory": str(workspace), "permission": "ask"})
    await client.call("POST", f"/api/session/{session['id']}/prompt", {"text": "go"})
    for _ in range(200):
        if rt.pending_approvals(session["id"]):
            break
        await asyncio.sleep(0.01)
    snapshot = await client.snapshot(session["id"])
    assert [turn["session_id"] for turn in snapshot["running"]] == [session["id"]]
    assert [a["session_id"] for a in snapshot["approvals"]] == [session["id"]]
    await client.call("POST", f"/api/session/{session['id']}/interrupt")
    await _idle(rt, session["id"])


class FakeClient(Client):
    """Scripted event streams; the watch logic is tested without an HTTP socket."""

    def __init__(self, streams, snapshot_state):
        super().__init__("http://fake", "t")
        self.streams = list(streams)
        self.state = snapshot_state
        self.snapshot_calls = 0
        self.cursors = []

    async def events(self, session_id=None, *, cursor=None):
        self.cursors.append(cursor)
        item = self.streams.pop(0)
        if isinstance(item, Exception):
            raise item
        for event in item:
            yield event

    async def snapshot(self, session_id=None, **kwargs):
        self.snapshot_calls += 1
        return self.state


def _state(generation, head):
    return {"watermark": {"generation": generation, "head": head, "floor": 0,
                          "head_cursor": f"{generation}:{head}"}, "running": [], "sessions": []}


async def test_watch_reconnects_deduplicates_and_advances_after_consumption():
    generation = "log_test"
    streams = [
        [{"type": "server.connected", "head": 10, "resumed_from": 5},
         {"type": "probe", "id": 6, "cursor": f"{generation}:6"},
         {"type": "probe", "id": 7, "cursor": f"{generation}:7"}],
        [{"type": "server.connected", "head": 12, "resumed_from": 7},
         {"type": "probe", "id": 7, "cursor": f"{generation}:7"},  # overlap: skipped
         {"type": "probe", "id": 8, "cursor": f"{generation}:8"}],
    ]
    client = FakeClient(streams, _state(generation, 8))
    events = client.watch("ses", cursor=f"{generation}:5", backoff=(0, 0))
    got = []
    async for event in events:
        got.append(event)
        if event.get("id") == 8:
            break
    await events.aclose()
    assert [e.get("id") for e in got if e["type"] == "probe"] == [6, 7, 8]
    assert client.cursors == [f"{generation}:5", f"{generation}:7"]
    assert client.snapshot_calls == 0  # an ordinary reconnect is not a resync


async def test_watch_resync_fetches_one_snapshot_then_resumes_at_its_head():
    from nexus.client import ResyncRequired

    generation = "log_new"
    client = FakeClient(
        [ResyncRequired(409, "gone", code="cursor_generation"), [{"type": "server.connected"}]],
        _state(generation, 20))
    seen = []
    events = client.watch("ses", cursor="log_old:1", backoff=(0,))
    first = await anext(events)
    assert first["type"] == "client.resync" and first["data"]["reason"] == "cursor_generation"
    second = await anext(events)
    assert second["type"] == "server.connected"
    await events.aclose()
    assert client.snapshot_calls == 1
    assert client.cursors[1] == f"{generation}:20"
    assert seen == []


async def test_watch_resyncs_when_the_selected_session_was_deleted(daemon):
    _, client, provider, workspace = daemon
    session = await client.call("POST", "/api/session", {"directory": str(workspace)})
    await client.call("DELETE", f"/api/session/{session['id']}")
    events = client.watch(session["id"], cursor="log_other:1")
    first = await asyncio.wait_for(anext(events), 3)
    assert first["type"] == "client.resync"
    assert first["data"]["snapshot"]["deleted_session"] == session["id"]
    assert first["data"]["snapshot"]["selected"] is None
    await events.aclose()
    assert provider.requests == []


async def test_watch_resyncs_from_a_snapshot_on_a_foreign_cursor(daemon):
    rt, client, provider, workspace = daemon
    session = await client.call("POST", "/api/session", {"directory": str(workspace)})
    resynced = []

    async def on_resync(state):
        resynced.append(state["watermark"])

    events = client.watch(session["id"], cursor="log_other:1", on_resync=on_resync)
    first = await asyncio.wait_for(anext(events), 3)
    assert first["type"] == "client.resync"
    assert first["data"]["reason"] == "cursor_generation"
    assert first["data"]["snapshot"]["watermark"]["head"] == rt.store.log_head()
    assert resynced and resynced[0]["generation"] == rt.store.log_generation()
    await events.aclose()
    assert provider.requests == []  # resyncing never submits a prompt


async def test_watch_resyncs_on_overflow_instead_of_skipping_lost_events():
    client = FakeClient([[{"type": "server.connected", "head": 2, "head_cursor": "log_test:2"},
                          {"type": "bus.overflow", "id": None}],
                         [{"type": "server.connected"}]], _state("log_test", 20))
    events = client.watch(cursor="log_test:2", backoff=(0,))
    assert (await anext(events))["type"] == "server.connected"
    resync = await anext(events)
    assert resync["type"] == "client.resync" and resync["data"]["reason"] == "bus.overflow"
    assert client.snapshot_calls == 1
    assert (await anext(events))["type"] == "server.connected"
    assert client.cursors == ["log_test:2", "log_test:20"]
    await events.aclose()


async def test_disconnect_before_first_event_resumes_from_connection_head():
    client = FakeClient([[{"type": "server.connected", "head": 10, "head_cursor": "log_test:10"}],
                         [{"type": "server.connected", "head": 11, "resumed_from": 10},
                          {"type": "probe", "id": 11, "cursor": "log_test:11"}]], _state("log_test", 11))
    events = client.watch(backoff=(0,))
    for _ in range(3):
        event = await anext(events)
    assert event["id"] == 11
    assert client.cursors == [None, "log_test:10"]
    await events.aclose()


async def test_repeated_empty_streams_exhaust_backoff():
    from nexus.client import ApiError
    client = FakeClient([[{"type": "server.connected", "head": 0}]] * 3, _state("log_test", 0))
    events = client.watch(backoff=(0, 0))
    with pytest.raises(ApiError, match="ended repeatedly"):
        async for _ in events:
            pass
    await events.aclose()


async def test_local_client_refreshes_rotated_token_without_resending_a_mutation(monkeypatch):
    from nexus import daemon as discovery
    from nexus.client import ApiError
    client = FakeClient([ApiError(401, "old token"),
                         [{"type": "server.connected", "head": 10}]], _state("log_test", 10))
    client._local_discovery = True
    monkeypatch.setattr(discovery, "discover", lambda: {"url": "http://fake", "token": "new-token"})
    events = client.watch(cursor="log_test:5", backoff=(0,))
    assert (await anext(events))["type"] == "server.connected"
    assert client.http.headers["authorization"] == "Bearer new-token"
    assert client.cursors == ["log_test:5", "log_test:5"]
    await events.aclose()
    await client.close()


async def test_cli_resync_ignores_waits_and_running_turns_outside_its_tree(monkeypatch):
    import io

    from nexus import cli
    state = _state("log_test", 20)
    state.update({"sessions": [{"id": "ses", "parent_id": None}, {"id": "other", "parent_id": None}],
                  "running": [{"session_id": "other"}],
                  "approvals": [{"id": "wrong", "session_id": "other"}], "questions": []})
    class Watching:
        async def watch(self, session_id):
            yield {"type": "server.connected"}
            yield {"type": "client.resync", "data": {"reason": "history_unavailable", "snapshot": state}}
            raise AssertionError("CLI should have ended its completed tree")
    async def start():
        return {"turn_id": "turn"}
    async def wrong(*args):
        raise AssertionError("must not ask another tree's question")
    monkeypatch.setattr(cli, "_ask", wrong)
    await cli._stream_turn(Watching(), "ses", cli.Renderer(wire=False, wire_file=None, out=io.StringIO()),
                           start, label="prompt")


async def test_last_user_message_at_tracks_user_messages_and_ignores_notices_and_assistant(daemon):
    import sqlite3

    from nexus.llmhub.types import Message

    rt, client, provider, workspace = daemon
    project = await client.call("POST", "/api/project", {"path": str(workspace)})
    first = await client.call("POST", "/api/session", {"project": project["id"], "title": "First"})
    assert first["last_user_message_at"] is None
    assert (await client.snapshot())["sessions"][0]["last_user_message_at"] is None

    # A structured notice (non-null notices) must not set last_user_message_at.
    notice = rt.store.append_message(
        first["id"],
        Message("user", (Text("Sub agent ses_child finished."),)),
        notices=({"kind": "subagent", "state": "finished", "session_id": "ses_child"},),
    )
    assert notice.notices
    snap_after_notice = await client.snapshot()
    assert snap_after_notice["sessions"][0]["last_user_message_at"] is None
    assert (await client.call("GET", f"/api/session/{first['id']}"))["last_user_message_at"] is None

    # A user prompt sets last_user_message_at; the subsequent assistant reply must not advance it.
    provider.replies = [[Text("assistant reply")]]
    await client.call("POST", f"/api/session/{first['id']}/prompt", {"text": "hello"})
    await _idle(rt, first["id"])
    msgs = rt.store.messages(first["id"])
    user_msg = next(m for m in msgs if m.message.role == "user" and not m.notices)
    assistant_msg = next(m for m in msgs if m.message.role == "assistant")
    assert assistant_msg.created >= user_msg.created

    after_turn_snap = await client.snapshot()
    snap_row = next(s for s in after_turn_snap["sessions"] if s["id"] == first["id"])
    assert snap_row["last_user_message_at"] == pytest.approx(user_msg.created)
    fetched = await client.call("GET", f"/api/session/{first['id']}")
    assert fetched["last_user_message_at"] == pytest.approx(user_msg.created)

    # Session rename / metadata update updates `updated` without altering `last_user_message_at`.
    patched = await client.call("PATCH", f"/api/session/{first['id']}", {"title": "Renamed"})
    assert patched["last_user_message_at"] == pytest.approx(user_msg.created)
    assert patched["updated"] >= user_msg.created

    # Another session created later has a newer `updated`, while API list ordering stays `updated desc`
    # and both carry their own `last_user_message_at`.
    second = await client.call("POST", "/api/session", {"project": project["id"], "title": "Second"})
    assert second["last_user_message_at"] is None
    listed = await client.call("GET", "/api/session")
    assert [s["id"] for s in listed] == [second["id"], first["id"]]
    assert [s["last_user_message_at"] for s in listed] == [None, pytest.approx(user_msg.created)]

    # Verify the partial index exists and is used by SQLite's query planner without manual migration.
    plan = rt.store.db.execute(
        "explain query plan select s.id, (select max(m.created) from message m"
        " where m.session_id = s.id and m.role = 'user' and m.notices is null)"
        " from session s"
    ).fetchall()
    assert any("message_user_created" in row["detail"] for row in plan)

    # Historical DB without `message_user_created` gains the index on Store open and reads historical rows.
    hist_path = workspace.parent / "historical.db"
    hist = Store(hist_path)
    hist_proj, _ = hist.project_for_path(str(workspace))
    hist_ses = hist.create_session(hist_proj, title="Historical", agent="build")
    u = hist.append_message(hist_ses.id, Message("user", (Text("old prompt"),)))
    hist.append_message(hist_ses.id, Message("assistant", (Text("old reply"),)))
    hist.close()

    raw = sqlite3.connect(hist_path)
    raw.execute("drop index if exists message_user_created")
    raw.commit()
    raw.close()

    reopened = Store(hist_path)
    assert reopened.session(hist_ses.id).last_user_message_at == pytest.approx(u.created)
    reopened_snap = reopened.state_snapshot()
    assert reopened_snap["sessions"][0]["last_user_message_at"] == pytest.approx(u.created)
    reopened.close()


async def test_run_started_at_tracks_prompt_turns_not_steers_notices_or_metadata(daemon):
    rt, client, provider, workspace = daemon
    project = await client.call("POST", "/api/project", {"path": str(workspace)})
    session = await client.call("POST", "/api/session", {"project": project["id"], "title": "Timed"})
    sid = session["id"]
    assert session["run_started_at"] is None
    snap_row = lambda snap: next(s for s in snap["sessions"] if s["id"] == sid)
    assert snap_row(await client.snapshot())["run_started_at"] is None
    assert (await client.call("GET", f"/api/session/{sid}"))["run_started_at"] is None

    # A notice-started turn is not a prompt: there is still no run start.
    provider.replies = [[Text("noted")]]
    rt._notify(sid, "notice only", notices=({"kind": "test"},))
    await _idle(rt, sid)
    assert (await client.call("GET", f"/api/session/{sid}"))["run_started_at"] is None

    # A prompt starts a run, present in the session, the snapshot and a live session.updated event.
    gate = asyncio.Event()
    provider.gate = gate
    provider.replies = [[Text("first")]]
    await client.call("POST", f"/api/session/{sid}/prompt", {"text": "start"})
    await asyncio.wait_for(provider.entered.wait(), 3)
    turn_one = rt.store.turns_for_session(sid)[-1]
    running = await client.call("GET", f"/api/session/{sid}")
    assert running["run_started_at"] == pytest.approx(turn_one["started"])
    assert snap_row(await client.snapshot())["run_started_at"] == pytest.approx(turn_one["started"])
    events = (await client.call("GET", f"/api/session/{sid}/event", params={"limit": 5000}))["events"]
    live = [e["data"] for e in events if e["type"] == "session.updated" and e.get("session_id") == sid
            and e["data"].get("run_started_at") is not None]
    assert live and live[-1]["run_started_at"] == pytest.approx(turn_one["started"])

    # Steering into the running turn does not restart the displayed run.
    steered = await client.call("POST", f"/api/session/{sid}/prompt", {"text": "steer", "mode": "steer"})
    assert steered["mode"] == "steer"
    assert (await client.call("GET", f"/api/session/{sid}"))["run_started_at"] == pytest.approx(turn_one["started"])
    assert snap_row(await client.snapshot())["run_started_at"] == pytest.approx(turn_one["started"])
    gate.set()
    await _idle(rt, sid)
    assert (await client.call("GET", f"/api/session/{sid}"))["run_started_at"] == pytest.approx(turn_one["started"])

    # A follow-up after the run restarts it.
    provider.replies = [[Text("second")]]
    await client.call("POST", f"/api/session/{sid}/prompt", {"text": "follow up"})
    await _idle(rt, sid)
    turn_two = rt.store.turns_for_session(sid)[-1]
    assert turn_two["id"] != turn_one["id"]
    assert turn_two["started"] > turn_one["started"]
    after = await client.call("GET", f"/api/session/{sid}")
    assert after["run_started_at"] == pytest.approx(turn_two["started"])
    assert snap_row(await client.snapshot())["run_started_at"] == pytest.approx(turn_two["started"])
    assert after["last_user_message_at"] is not None

    # A child's notice waking the session does not reset the run; a rename does not either.
    provider.replies = [[Text("resumed")]]
    rt._notify(sid, "child finished", notices=({"kind": "subagent", "state": "finished", "session_id": "ses_child"},))
    await _idle(rt, sid)
    assert len(rt.store.turns_for_session(sid)) == 4
    patched = await client.call("PATCH", f"/api/session/{sid}", {"title": "Renamed"})
    assert patched["run_started_at"] == pytest.approx(turn_two["started"])
    assert snap_row(await client.snapshot())["run_started_at"] == pytest.approx(turn_two["started"])
