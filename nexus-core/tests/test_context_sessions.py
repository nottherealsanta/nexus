"""Handoff, automatic titles and /btw (PLAN K1-K3), offline with a scripted provider."""
import asyncio

import httpx
import pytest
from conftest import remembering

from nexus import oneshot
from nexus import runtime as runtime_module
from nexus.llmhub.types import Done, Message, PartDone, ProviderError, Text, TextDelta, ToolCall, ToolResult, Usage
from nexus.runtime import Runtime
from nexus.server import build_app, make_runtime
from nexus.store import Store

TOKEN = "t0ken"


def _last_user(req) -> str:
    return "".join(p.text for p in req.messages[-1].parts if isinstance(p, Text))


class Fake:
    name = "fake"

    def __init__(self):
        self.requests = []
        self.input_tokens = 10
        self.after_handoff: int | None = None
        self.handoff_reply = "## Goal\nFix login\n## Next steps\nRun the tests"

    def body(self, req):
        return {"model": req.model, "messages": len(req.messages), "tools": [t.name for t in req.tools]}

    async def stream(self, req):
        self.requests.append(req)
        last = _last_user(req)
        if last.startswith("Write a title"):
            reply = '"Fix The Login Bug."'
        elif "handoff now" in last or "Write that handoff" in last:
            reply = self.handoff_reply
            self.after_handoff = 40  # the summary is short: the new session starts under the threshold
        elif "side question" in last:
            reply = "It is blue."
        else:
            reply = "done"
        yield TextDelta(reply)
        yield PartDone(Text(reply))
        if self.after_handoff is not None and not reply.startswith("## Goal"):
            self.input_tokens = self.after_handoff
        yield Usage(input_tokens=self.input_tokens, output_tokens=5)
        yield Done("end_turn")


@pytest.fixture
def context_runtime(tmp_path, monkeypatch):
    # Synchronous, so opening, migrating and closing SQLite and building the app run outside the event loop.
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    workspace = tmp_path / "proj"
    workspace.mkdir()
    provider = Fake()
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "fake/m"))
    app = build_app(rt, token=TOKEN, url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": f"Bearer {TOKEN}"})
    try:
        yield rt, client, provider, workspace
    finally:
        rt.store.close()


@pytest.fixture
async def env(context_runtime):
    rt, client, _, _ = context_runtime
    yield context_runtime
    await client.aclose()
    await rt.shutdown()


async def _session(client, workspace):
    response = await client.post("/api/session", json={"directory": str(workspace)})
    assert response.status_code == 200, response.text
    return response.json()["id"]


async def _turn(rt, client, sid, text="please fix the login bug"):
    assert (await client.post(f"/api/session/{sid}/prompt", json={"text": text})).status_code == 202
    for _ in range(500):
        if sid not in rt.turns:
            return
        await asyncio.sleep(0.01)
    raise AssertionError("turn did not finish")


async def _until(predicate, what):
    for _ in range(500):
        if predicate():
            return
        await asyncio.sleep(0.01)
    raise AssertionError(what)


def test_settled_cuts_at_the_last_complete_tool_call():
    call = Message("assistant", (ToolCall("a", "read", "{}"), ToolCall("b", "read", "{}")))
    both = Message("tool", (ToolResult("a", "x"), ToolResult("b", "y")))
    user = Message("user", (Text("hi"),))
    assert oneshot.settled([user, call, both]) == [user, call, both]
    assert oneshot.settled([user, call]) == [user]
    assert oneshot.settled([user, call, Message("tool", (ToolResult("a", "x"),))]) == [user]
    assert oneshot.settled([]) == []


def test_clean_title():
    assert oneshot.clean_title('Title: "Fix The Login Bug."\nmore') == "Fix The Login Bug"
    assert oneshot.clean_title("# One two three four five six seven eight nine ten") == "One two three four five six seven eight"
    assert oneshot.clean_title("") == ""


async def test_btw_answers_without_changing_the_context(env):
    rt, client, provider, workspace = env
    sid = await _session(client, workspace)
    await _turn(rt, client, sid)
    before = (await client.get(f"/api/session/{sid}/message")).json()
    provider.requests.clear()
    response = await client.post(f"/api/session/{sid}/btw", json={"question": "what colour is the sky?"})
    assert response.status_code == 200, response.text
    child = response.json()["session"]
    await rt.turns[child]
    state = (await client.get(f"/api/session/{child}/btw")).json()
    assert state["messages"][-1]["parts"][0]["text"] == "It is blue."
    request = provider.requests[0]
    assert _last_user(request).endswith("Question: what colour is the sky?")
    assert [m.role for m in request.messages] == ["user", "assistant", "user"]
    assert (await client.get(f"/api/session/{sid}/message")).json() == before
    events = (await client.get(f"/api/session/{sid}/event")).json()["events"]
    assert not any(e["type"] == "oneshot" for e in events)
    assert any(e["type"] == "btw.started" for e in events)
    assert (await client.post(f"/api/session/{sid}/btw", json={"question": " "})).status_code == 400


async def test_handoff_starts_a_continued_root_session(env):
    rt, client, _provider, workspace = env
    sid = await _session(client, workspace)
    assert (await client.patch(f"/api/session/{sid}", json={"agent": "orchestrate"})).status_code == 200
    await _turn(rt, client, sid)
    before = (await client.get(f"/api/session/{sid}/message")).json()
    response = await client.post(f"/api/session/{sid}/handoff")
    assert response.status_code == 201, response.text
    data = response.json()
    new = data["session"]
    assert new["id"] != sid and new["continued_from"] == sid and new["parent_id"] is None
    assert new["agent"] == "orchestrate" and new["directory"] == str(workspace)
    messages = (await client.get(f"/api/session/{new['id']}/message")).json()
    assert messages[0]["delivery"] == "handoff"
    assert messages[0]["parts"][0]["text"].startswith(f"[Handoff from session {sid}]")
    assert "## Next steps" in messages[0]["parts"][0]["text"]
    assert (await client.get(f"/api/session/{sid}/message")).json() == before  # sent context is never edited
    events = (await client.get(f"/api/session/{sid}/event")).json()["events"]
    assert [e["data"]["to"] for e in events if e["type"] == "session.handoff"] == [new["id"]]
    assert (await client.get(f"/api/session/{new['id']}")).json()["continued_from"] == sid
    assert (await client.get(f"/api/session/{sid}")).json()["continued_to"] == new["id"]
    assert new["continued_to"] is None
    assert (await client.get(f"/api/session/{new['id']}/turn")).json()["floor"] is None  # the summary and tail are not lost turns
    await _until(lambda: new["id"] not in rt.turns, "the new session's first turn did not finish")
    stored = rt.store.messages(new["id"])
    assert [m.message.role for m in stored] == ["user", "user", "assistant", "assistant"]
    assert stored[0].delivery == "handoff"
    assert stored[0].origin is None and not stored[0].notices
    assert [m.origin for m in stored[1:3]] == ["handoff_tail", "handoff_tail"]
    assert stored[1].notices == ({"kind": "handoff_tail", "from": sid, "turns": 1, "steps": 1},)
    assert not stored[2].notices
    assert stored[1].message.parts[0].text == "please fix the login bug"
    assert stored[2].message.parts[0].text == "done"
    assert stored[3].message.role == "assistant"
    continuation = next(r for r in _provider.requests
                        if any(isinstance(p, Text) and p.text.startswith(f"[Handoff from session {sid}]")
                               for m in r.messages for p in m.parts))
    handoff_request = next(r for r in _provider.requests if "Write that handoff now." in _last_user(r))
    assert "The last 1 complete turn of this session will follow your summary verbatim" in _last_user(handoff_request)
    assert [m.role for m in continuation.messages] == ["user", "user", "assistant"]
    assert continuation.messages[0].parts[0].text.startswith(f"[Handoff from session {sid}]")
    assert continuation.messages[1].parts[0].text == "please fix the login bug"
    assert continuation.messages[2].parts[0].text == "done"
    original = next(r for r in _provider.requests if len(r.messages) == 1)
    assert continuation.instructions == original.instructions
    assert [t.name for t in continuation.tools] == [t.name for t in original.tools]
    await _turn(rt, client, new["id"], "carry on")
    assert (await client.get(f"/api/session/{new['id']}/turn")).json()["floor"] is None


async def test_handoff_tail_tokens_zero_disables_the_tail(env):
    rt, client, provider, workspace = env
    sid = await _session(client, workspace)
    response = await client.get("/api/config")
    assert (await client.patch("/api/config", json={
        "expected_revision": response.json()["revision"],
        "set": {"context.handoff_tail_tokens": 0},
    })).status_code == 200
    await _turn(rt, client, sid)
    response = await client.post(f"/api/session/{sid}/handoff")
    assert response.status_code == 201, response.text
    new = response.json()["session"]
    await _until(lambda: new["id"] not in rt.turns, "the continuation turn did not finish")
    stored = rt.store.messages(new["id"])
    assert [m.message.role for m in stored] == ["user", "assistant"]
    assert all(m.origin != "handoff_tail" for m in stored)
    assert stored[0].notices == ()
    continuation = next(r for r in provider.requests
                        if any(isinstance(p, Text) and p.text.startswith(f"[Handoff from session {sid}]")
                               for m in r.messages for p in m.parts))
    assert [m.role for m in continuation.messages] == ["user"]
    assert "will follow" not in "".join(p.text for m in continuation.messages for p in m.parts
                                        if isinstance(p, Text))


async def test_handoff_oversized_tail_is_not_carried_and_says_so(env):
    rt, client, provider, workspace = env
    sid = await _session(client, workspace)
    response = await client.get("/api/config")
    assert (await client.patch("/api/config", json={
        "expected_revision": response.json()["revision"],
        "set": {"context.handoff_tail_tokens": 1},
    })).status_code == 200
    await _turn(rt, client, sid)
    response = await client.post(f"/api/session/{sid}/handoff")
    assert response.status_code == 201, response.text
    new = response.json()["session"]
    await _until(lambda: new["id"] not in rt.turns, "the continuation turn did not finish")
    stored = rt.store.messages(new["id"])
    assert [m.message.role for m in stored] == ["user", "assistant"]
    assert all(m.origin != "handoff_tail" for m in stored)
    assert stored[0].notices == ({"kind": "handoff_tail", "from": sid, "turns": 0,
                                  "omitted": "oversized", "tokens": stored[0].notices[0]["tokens"], "limit": 1},)
    assert stored[0].notices[0]["tokens"] > 1
    messages = (await client.get(f"/api/session/{new['id']}/message")).json()
    assert messages[0]["notices"][0]["omitted"] == "oversized"


async def _child(client, parent_id, agent="build", title="Worker"):
    response = await client.post("/api/session", json={"parent": parent_id, "agent": agent, "title": title})
    assert response.status_code == 200, response.text
    return response.json()


def _running(rt, session_id):
    rt.turns[session_id] = asyncio.ensure_future(asyncio.sleep(60))


def _stop_running(rt, session_id):
    task = rt.turns.pop(session_id, None)
    if task is not None:
        task.cancel()


def test_parse_handoff_tolerates_carry_line_forms():
    base = "## Goal\nFix it.\n## Next steps\nRun tests."
    cases = [
        ("Carry sub agents: ses_a, ses_b", ["ses_a", "ses_b"], []),
        ("carry  sub agents : `ses_a` , `ses_b`.\n", ["ses_a", "ses_b"], []),
        ("**CARRY SUB AGENTS:** `ses_a`, ses_bogus.\n", ["ses_a"], ["ses_bogus"]),
        ("Carry sub agents: none.", [], []),
        ("Carry Sub-Agents: ses_b ses_a", ["ses_b", "ses_a"], []),
    ]
    for line, selected, ignored in cases:
        parsed = oneshot.parse_handoff(base + "\n\n" + line, ["ses_a", "ses_b"])
        assert parsed["explicit"] is True
        assert parsed["selected"] == selected and parsed["ignored"] == ignored
        assert parsed["summary"] == base
    missing = oneshot.parse_handoff(base, ["ses_a"])
    assert missing["explicit"] is False and missing["summary"] == base
    blank = oneshot.parse_handoff(base + "\n\nCarry sub agents:  ", ["ses_a"])
    assert blank["explicit"] is False and blank["summary"] == base
    assert "Keep exact paths, commands" in oneshot.HANDOFF_INSTRUCTION
    assert "unverified" in oneshot.HANDOFF_INSTRUCTION
    assert "Carry sub agents" not in oneshot.HANDOFF_INSTRUCTION
    with_candidates = oneshot.handoff_instruction([{"id": "ses_a", "agent": "build", "title": "Fix X", "state": "running"}])
    assert "ses_a (build, \"Fix X\", running)" in with_candidates and "Carry sub agents" in with_candidates
    many = [{"id": f"ses_{i}", "agent": "build", "title": "T", "state": "idle"} for i in range(33)]
    assert "and 3 more" in oneshot.handoff_instruction(many)


async def test_handoff_carries_chosen_children_and_drops_others(env):
    rt, client, provider, workspace = env
    sid = await _session(client, workspace)
    await _turn(rt, client, sid)
    a = await _child(client, sid, "build", "Fix X")
    b = await _child(client, sid, "scout", "Check")
    c = await _child(client, sid, "quick", "Pending")
    _running(rt, a["id"])
    rt._route_report(a["id"], sid)
    rt._route_report(c["id"], sid)
    provider.handoff_reply = (
        "## Goal\nFix login\n## Next steps\nRun the tests\n\n"
        f"Carry sub agents: {a['id']}, ses_bogus.")
    try:
        response = await client.post(f"/api/session/{sid}/handoff")
        assert response.status_code == 201, response.text
        new = response.json()["session"]
        await _until(lambda: new["id"] not in rt.turns, "the continuation turn did not finish")
        messages = (await client.get(f"/api/session/{new['id']}/message")).json()
        text = messages[0]["parts"][0]["text"]
        assert text.startswith(f"[Handoff from session {sid}]")
        assert "Carry sub agents" not in text
        assert f'Sub agents carried: {a["id"]} (build, "Fix X", running)' in text
        assert f'{b["id"]} (scout, "Check", idle)' in text and "Not carried:" in text
        assert f'{c["id"]} (quick, "Pending", idle → report dropped)' in text
        assert "Ignored (not a candidate): ses_bogus" in text
        row_a = rt.store.session(a["id"])
        row_b = rt.store.session(b["id"])
        row_c = rt.store.session(c["id"])
        assert row_a.carried_to == new["id"] and row_a.report_pending == 1 and row_a.report_to == new["id"]
        assert rt.notify[a["id"]] == new["id"]
        assert row_b.carried_to is None and row_c.carried_to is None
        assert row_c.report_pending == 0 and row_c.report_to is None and c["id"] not in rt.notify
    finally:
        _stop_running(rt, a["id"])


async def test_handoff_none_carries_no_children(env):
    rt, client, provider, workspace = env
    sid = await _session(client, workspace)
    await _turn(rt, client, sid)
    a = await _child(client, sid, "scout", "Look")
    b = await _child(client, sid, "quick", "Wait")
    rt._route_report(b["id"], sid)
    provider.handoff_reply = "## Goal\nFix login\n\nCarry sub agents: none."
    response = await client.post(f"/api/session/{sid}/handoff")
    assert response.status_code == 201, response.text
    new = response.json()["session"]
    await _until(lambda: new["id"] not in rt.turns, "the continuation turn did not finish")
    text = (await client.get(f"/api/session/{new['id']}/message")).json()[0]["parts"][0]["text"]
    assert "Sub agents carried: none" in text
    assert f'{a["id"]} (scout, "Look", idle)' in text and f'{b["id"]} (quick, "Wait", idle → report dropped)' in text
    assert rt.store.session(a["id"]).carried_to is None
    assert rt.store.session(b["id"]).carried_to is None and rt.store.session(b["id"]).report_pending == 0
    assert b["id"] not in rt.notify


async def test_handoff_missing_carry_line_defaults_to_running_and_pending(env):
    rt, client, provider, workspace = env
    sid = await _session(client, workspace)
    await _turn(rt, client, sid)
    running = await _child(client, sid, "build", "Running")
    pending = await _child(client, sid, "scout", "Pending")
    idle = await _child(client, sid, "quick", "Idle")
    _running(rt, running["id"])
    rt._route_report(running["id"], sid)
    rt._route_report(pending["id"], sid)
    provider.handoff_reply = "## Goal\nFix login\n## Next steps\nRun tests"
    try:
        response = await client.post(f"/api/session/{sid}/handoff")
        assert response.status_code == 201, response.text
        new = response.json()["session"]
        await _until(lambda: new["id"] not in rt.turns, "the continuation turn did not finish")
        text = (await client.get(f"/api/session/{new['id']}/message")).json()[0]["parts"][0]["text"]
        assert "Carry line missing or unparsable" in text
        assert running["id"] in text and pending["id"] in text
        assert "Sub agents carried:" in text and f'{running["id"]} (build, "Running", running)' in text
        assert f'{pending["id"]} (scout, "Pending", idle, report pending)' in text
        assert f'Not carried: {idle["id"]} (quick, "Idle", idle)' in text
        for carried in (running, pending):
            row = rt.store.session(carried["id"])
            assert row.carried_to == new["id"] and row.report_to == new["id"] and row.report_pending == 1
        assert rt.store.session(idle["id"]).carried_to is None
    finally:
        _stop_running(rt, running["id"])


async def test_handoff_refusals(env):
    rt, client, _provider, workspace = env
    sid = await _session(client, workspace)
    assert (await client.post(f"/api/session/{sid}/handoff")).status_code == 400  # nothing to hand off
    rt.turns[sid] = asyncio.ensure_future(asyncio.sleep(5))
    assert (await client.post(f"/api/session/{sid}/handoff")).status_code == 409  # busy
    rt.turns.pop(sid).cancel()


async def test_a_session_takes_no_messages_while_its_handoff_is_written(env, monkeypatch):
    rt, client, provider, workspace = env
    sid = await _session(client, workspace)
    await _turn(rt, client, sid)
    gate = asyncio.Event()
    original = provider.stream

    async def slow(req):
        await gate.wait()
        async for item in original(req):
            yield item

    monkeypatch.setattr(provider, "stream", slow)
    task = asyncio.ensure_future(client.post(f"/api/session/{sid}/handoff"))
    await _until(lambda: sid in rt.handoffs, "the handoff did not start")
    assert (await client.get(f"/api/session/{sid}")).json()["handing_off"] is True
    assert (await client.post(f"/api/session/{sid}/prompt", json={"text": "more"})).status_code == 409
    assert (await client.post(f"/api/session/{sid}/handoff")).status_code == 409
    gate.set()
    assert (await task).status_code == 201
    assert (await client.get(f"/api/session/{sid}")).json()["handing_off"] is False
    events = (await client.get(f"/api/session/{sid}/event")).json()["events"]
    assert [e["type"] for e in events if e["type"].startswith("session.handoff")] == [
        "session.handoff_started", "session.handoff"]


async def test_first_prompt_gets_a_generated_title(env, monkeypatch):
    rt, client, provider, workspace = env
    monkeypatch.setattr(Runtime, "background_requests", True)
    sid = await _session(client, workspace)
    await _turn(rt, client, sid)
    await _until(lambda: rt.session(sid).title == "Fix The Login Bug", "title was not generated")
    title_request = next(r for r in provider.requests if _last_user(r).startswith("Write a title"))
    assert title_request.tools == ()  # the title call carries no tools


async def test_renamed_session_keeps_its_name(env, monkeypatch):
    rt, client, provider, workspace = env
    monkeypatch.setattr(Runtime, "background_requests", True)
    sid = await _session(client, workspace)
    gate = asyncio.Event()
    original = provider.stream

    async def slow(req):
        if _last_user(req).startswith("Write a title"):
            await gate.wait()
        async for event in original(req):
            yield event

    monkeypatch.setattr(provider, "stream", slow)
    await _turn(rt, client, sid)
    await client.patch(f"/api/session/{sid}", json={"title": "Mine"})
    gate.set()
    await asyncio.sleep(0.2)
    assert rt.session(sid).title == "Mine"


async def test_auto_handoff_after_a_turn_that_fills_the_window(env, monkeypatch):
    rt, client, provider, workspace = env
    monkeypatch.setattr(Runtime, "background_requests", True)

    async def window(model):
        return 100

    rt.window_for = window
    provider.input_tokens = 85
    sid = await _session(client, workspace)
    await client.patch(f"/api/session/{sid}", json={"title": "Keep"})
    await _turn(rt, client, sid)
    await _until(lambda: len(rt.store.sessions()) == 2, "no handoff session appeared")
    new = next(s for s in rt.store.sessions() if s.id != sid)
    assert new.continued_from == sid
    assert rt.store.messages(new.id)[0].delivery == "handoff"
    await _until(lambda: [m.message.role for m in rt.store.messages(new.id)] == ["user", "user", "assistant", "assistant"],
                 "the new session did not start from the summary and tail")
    assert [m.origin for m in rt.store.messages(new.id)[1:3]] == ["handoff_tail", "handoff_tail"]
    await _until(lambda: new.id not in rt.turns, "the handoff turn did not finish")

    provider.input_tokens = 40  # under the threshold: no further handoff from the new session
    await _turn(rt, client, new.id)
    await asyncio.sleep(0.2)
    assert len(rt.store.sessions()) == 2


async def test_auto_handoff_can_be_turned_off(env, monkeypatch):
    rt, client, provider, workspace = env
    monkeypatch.setattr(Runtime, "background_requests", True)
    await client.patch("/api/config", json={"expected_revision": (await client.get("/api/config")).json()["revision"],
                                            "set": {"context.handoff_percent": 0}})

    async def window(model):
        return 100

    rt.window_for = window
    provider.input_tokens = 99
    sid = await _session(client, workspace)
    await client.patch(f"/api/session/{sid}", json={"title": "Keep"})
    await _turn(rt, client, sid)
    await asyncio.sleep(0.2)
    assert len(rt.store.sessions()) == 1


async def test_root_auto_handoff_stays_at_80_percent(env, monkeypatch):
    rt, client, provider, workspace = env
    monkeypatch.setattr(Runtime, "background_requests", True)

    async def window(model):
        return 1000

    rt.window_for = window
    provider.input_tokens = 750  # above a child's 60%, below the root's 80%
    sid = await _session(client, workspace)
    await _turn(rt, client, sid)
    await asyncio.sleep(0.2)
    assert len(rt.store.sessions()) == 1
    provider.input_tokens = 800
    await _turn(rt, client, sid, "more")
    await _until(lambda: len(rt.store.sessions()) == 2, "no root handoff at 80%")
    assert rt.session_json(rt.session(sid))["state"] == "handed_off"


async def _set_title_models(client, refs):
    revision = (await client.get("/api/config")).json()["revision"]
    response = await client.patch("/api/config", json={"expected_revision": revision, "set": {"context.title_models": refs}})
    assert response.status_code == 200, response.text


async def test_title_falls_back_through_the_model_list(env, monkeypatch):
    rt, client, provider, workspace = env
    monkeypatch.setattr(Runtime, "background_requests", True)

    class Broken(Fake):
        async def stream(self, req):
            raise ProviderError("down", status=500)
            yield

    broken = Broken()
    monkeypatch.setattr(runtime_module, "provider_for",
                        lambda ref: ((broken if ref.startswith("copilot/") else provider), ref.partition("/")[2]))
    await _set_title_models(client, ["copilot/gpt-6-luna", "codex/gpt-6-luna"])
    sid = await _session(client, workspace)
    await _turn(rt, client, sid)
    await _until(lambda: rt.session(sid).title == "Fix The Login Bug", "fallback model was not used")
    events = (await client.get(f"/api/session/{sid}/event")).json()["events"]
    assert [e["data"]["model"] for e in events if e["type"] == "oneshot"] == ["codex/gpt-6-luna"]


async def test_title_keeps_first_words_when_every_model_fails(env, monkeypatch):
    rt, client, provider, workspace = env
    monkeypatch.setattr(Runtime, "background_requests", True)

    class Broken(Fake):
        async def stream(self, req):
            raise ProviderError("down", status=500)
            yield

    broken = Broken()
    monkeypatch.setattr(runtime_module, "provider_for",
                        lambda ref: ((broken if ref.startswith("copilot/") else provider), ref.partition("/")[2]))
    await _set_title_models(client, ["copilot/gpt-6-luna", "copilot/other"])
    sid = await _session(client, workspace)
    await _turn(rt, client, sid, "please fix the login bug")
    await asyncio.sleep(0.2)
    assert rt.session(sid).title == "please fix the login bug"


async def test_deleting_the_original_clears_the_link_back(env):
    rt, client, _provider, workspace = env
    sid = await _session(client, workspace)
    await _turn(rt, client, sid)
    new = (await client.post(f"/api/session/{sid}/handoff")).json()["session"]
    assert (await client.delete(f"/api/session/{sid}")).status_code in (200, 204)
    assert (await client.get(f"/api/session/{new['id']}")).json()["continued_from"] is None


async def test_draft_context_matches_the_first_request_and_stores_nothing(env):
    rt, client, provider, workspace = env
    before = (await client.get("/api/session")).json()
    draft = await client.post("/api/draft/context", json={"directory": str(workspace), "agent": "build"})
    assert draft.status_code == 200, draft.text
    data = draft.json()
    assert data["messages"] == 0 and data["exact"] is False and data["used"] > 0
    assert data["model"] == "fake/m" and data["agent"] == "build"
    assert data["snapshot"]["agent"]["name"] == "build"
    assert data["parts"]["instructions"] > 0 and data["parts"]["tools"] > 0
    assert (await client.get("/api/session")).json() == before  # nothing was created
    details = data["details"]
    assert details["system_prompt"] and details["instruction_file"]["status"] in ("missing", "ok", "found")
    assert set(details["tools"]) == set(data["tools"]) and details["tools"]["bash"]["parameters"]["type"] == "object"
    assert isinstance(details["skills"], list) and isinstance(details["mcp_listing"], str)
    assert isinstance(data["skills"], list) and isinstance(data["mcp"], list)  # the clients list nothing of their own

    off = await client.post("/api/draft/context", json={"directory": str(workspace), "disabled_tools": ["bash"]})
    assert "bash" in data["tools"] and "bash" not in off.json()["tools"]
    assert off.json()["used"] < data["used"]
    order = data["snapshot"]["tool_order"]
    # A switched-off tool keeps its definition-order place; only the live list loses it.
    assert "bash" in order and off.json()["snapshot"]["tool_order"] == order
    assert order.index("bash") == order.index("read") + 3  # read, grep, glob, bash

    sid = await _session(client, workspace)
    await _turn(rt, client, sid)
    first = provider.requests[0]
    assert first.instructions and list(data["tools"]) == [t.name for t in first.tools]
    assert first.instructions == details["system_prompt"]


async def test_started_snapshot_keeps_a_switched_off_tool_in_definition_order(env):
    _rt, client, _provider, workspace = env
    sid = await _session(client, workspace)
    before = (await client.get(f"/api/session/{sid}/snapshot")).json()
    assert "bash" in before["tools"] and "bash" in before["tool_order"]
    patched = (await client.patch(f"/api/session/{sid}", json={"disabled_tools": ["bash"]})).json()
    assert "bash" not in patched["tools"] and "bash" in patched["snapshot"]["tool_order"]
    after = (await client.get(f"/api/session/{sid}/snapshot")).json()
    assert "bash" not in after["tools"] and after["tool_order"] == before["tool_order"]
