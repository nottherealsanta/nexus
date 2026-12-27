"""The Manager end to end with the scripted model: calls, holders, events, turns, errors, episodes."""
from __future__ import annotations

import asyncio
import time

import pytest
from manager_seed import seed
from manager_support import Harness, until


@pytest.fixture
async def h(tmp_path, monkeypatch):
    harness = Harness(tmp_path, monkeypatch)
    harness.store.set_preference("model.last", "mock/hello")
    yield harness
    await harness.close()


async def test_a_disabled_manager_refuses_to_start_and_says_how_to_turn_it_on(tmp_path, monkeypatch):
    off = Harness(tmp_path, monkeypatch, enabled=False)
    try:
        stream = off.open_stream()
        response = await off.client.post("/api/manager/start", json={"stream_id": stream.stream_id, "client_id": "tui"})
        assert response.status_code == 409 and response.json()["code"] == "manager_disabled"
        status = (await off.client.get("/api/manager")).json()
        assert status["call"] is None and status["enabled"] is False and status["model"] == "copilot/gpt-6-luna"
        assert status["consent"]["provider"] == "copilot"
    finally:
        await off.close()


async def test_start_returns_a_call_and_status_restores_it_without_secrets(h):
    h.project()
    stream = h.open_stream()
    started = await h.start("tui")
    assert started["call_id"].startswith("call_") and started["holder"] == "tui"
    status = (await h.client.get("/api/manager")).json()
    assert status["call"] == {
        "call_id": started["call_id"], "holder": "tui", "phase": "idle", "error": None,
        "card": None, "last_card": None, "live": None, "preview": None}
    assert stream.stream_id not in str(status) and stream.stream_id not in str(h.events)
    assert [e["data"]["active"] for e in h.of("manager.state")] == [True]


async def test_starting_again_from_the_same_stream_is_the_same_call(h):
    h.open_stream()
    first = await h.start()
    assert (await h.start())["call_id"] == first["call_id"]


async def test_starting_on_another_client_moves_the_call_and_the_old_holder_is_locked_out(h):
    old, new = h.open_stream(), h.open_stream([])
    first = await h.start("tui", old)
    second = await h.start("nsh", new)
    assert second["call_id"] != first["call_id"] and second["holder"] == "nsh"
    states = h.of("manager.state")
    assert [s["data"]["call_id"] for s in states][-1] == second["call_id"]
    refused = await h.client.post("/api/manager/say", json={"stream_id": old.stream_id, "text": "hi", "source": "typed"})
    assert refused.status_code == 403 and refused.json()["code"] == "not_holder"
    assert old.stream_id not in refused.text and "tui" not in refused.text


async def test_every_stream_taking_route_is_holder_only_and_echoes_no_identifier(h):
    h.open_stream()
    await h.start()
    stranger = h.open_stream([])
    body = {"stream_id": stranger.stream_id}
    for path, extra in [("stop", {}), ("say", {"text": "x", "source": "typed"}), ("cancel", {}),
                        ("activity", {"listening": True, "speaking": False}),
                        ("card/dismiss", {"card_id": "card_1"}),
                        ("navigate/result", {"request_id": "nav_1", "ok": True})]:
        response = await h.client.post(f"/api/manager/{path}", json={**body, **extra})
        assert response.status_code == 403, path
        assert stranger.stream_id not in response.text
    assert h.manager.call.active  # a stranger's stop did nothing


async def test_start_needs_a_connected_stream(h):
    response = await h.client.post("/api/manager/start", json={"stream_id": "stream_nope", "client_id": "tui"})
    assert response.status_code == 409 and response.json()["code"] == "stream_closed"
    assert "stream_nope" not in response.text


async def test_the_holder_closing_its_stream_ends_the_call_but_not_a_session(h):
    project = h.project()
    session = h.rt.create_session(project, title="work", model="mock/hello", permission=None)
    stream = h.open_stream()
    await h.start()
    stream.close()
    await until(lambda: not h.manager.call.active, what="the call to end")
    assert not h.manager.call.active
    assert h.rt.store.session(session.id) is not None
    assert (await h.client.get("/api/manager")).json()["call"] is None


async def test_stop_ends_the_call_with_a_state_event_and_never_touches_sessions(h):
    project = h.project()
    seed(h.store, project, title="Keep me", user="hello", answer="hi", now=time.time())
    h.open_stream()
    started = await h.start()
    response = await h.client.post("/api/manager/stop", json={"stream_id": h.stream.stream_id})
    assert response.status_code == 204
    await h.flush()
    last = h.of("manager.state")[-1]["data"]
    assert last["call_id"] == started["call_id"] and last["active"] is False
    assert len(h.store.sessions()) == 1


async def test_a_typed_line_is_captioned_and_the_answer_arrives_as_cards_and_speech(h):
    project = h.project()
    seed(h.store, project, title="Auth refactor", user="refactor", answer="done", now=time.time(), age_days=0.1)
    h.open_stream()
    await h.start()
    posted = await h.say("what's going on?")
    caption = h.of("manager.caption")[0]["data"]
    assert caption["role"] == "user" and caption["text"] == "what's going on?" and caption["turn_id"] == posted["turn_id"]
    card = h.card()
    assert card["type"] == "board" and card["focused"] is True and card["id"].startswith("card_")
    assert [r["handle"] for r in card["columns"]["finished"]] == ["auth-refactor"]
    assert h.spoken() == ["I put it on the screen."]
    speech = h.of("manager.speech")[0]["data"]
    assert speech["turn_id"] == posted["turn_id"] and speech["seq"] == 0 and speech["urgent"] is False
    phases = [e["data"]["phase"] for e in h.of("manager.state")]
    assert phases[:3] == ["idle", "thinking", "replying"] and phases[-1] == "idle"
    assert (await h.client.get("/api/manager")).json()["call"]["card"]["id"] == card["id"]


async def test_spoken_source_is_not_captioned_back_but_is_the_users_words(h):
    h.open_stream()
    await h.start()
    await h.say("what's going on?", source="speech")
    assert h.of("manager.caption") == []
    assert h.card()["type"] == "board"


async def test_bad_input_is_rejected(h):
    h.open_stream()
    await h.start()
    for body in ({"text": "", "source": "typed"}, {"text": "x", "source": "voice"}, {"text": "x" * 5000, "source": "typed"},
                 {"text": "x", "source": "wake"}):
        response = await h.client.post("/api/manager/say", json={"stream_id": h.stream.stream_id, **body})
        assert response.status_code == 400, body


async def test_speech_streams_sentence_by_sentence(h, monkeypatch):
    from nexus import runtime as runtime_module
    from nexus.llmhub.types import Done, PartDone, Text, TextDelta

    class Chatty:
        name = "scripted"

        async def stream(self, req):
            text = "First sentence. Second one here! And a third?"
            for i in range(0, len(text), 7):
                yield TextDelta(text[i:i + 7])
                await asyncio.sleep(0)
            yield PartDone(Text(text))
            yield Done("end_turn")

    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (Chatty(), "m"))
    h.open_stream()
    await h.start()
    await h.say("hello there")
    assert h.spoken() == ["First sentence.", "Second one here!", "And a third?"]
    assert [e["data"]["seq"] for e in h.of("manager.speech")] == [0, 1, 2]


async def test_an_unavailable_model_fails_visibly_and_never_falls_back(tmp_path, monkeypatch):
    bad = Harness(tmp_path, monkeypatch, model="copilot/gpt-6-luna")
    try:
        bad.open_stream()
        await bad.start()
        await bad.say("hello")
        state = bad.of("manager.state")[-1]["data"]
        assert state["error"]["code"] == "model_unavailable" and "copilot" in state["error"]["message"]
        assert state["error"]["fix"]
        captions = [e["data"] for e in bad.of("manager.caption") if e["data"]["role"] == "manager"]
        assert captions and captions[0]["final"] and "not logged in" in captions[0]["text"]
        assert bad.spoken() == []
        # The error is on the call until a turn succeeds, and GET restores it.
        assert (await bad.client.get("/api/manager")).json()["call"]["error"]["code"] == "model_unavailable"
        # No fallback: the episode's model is exactly what the config says.
        assert bad.manager.current_episode().model == "copilot/gpt-6-luna"
    finally:
        await bad.close()


async def test_a_later_good_turn_clears_the_error(tmp_path, monkeypatch):
    bad = Harness(tmp_path, monkeypatch, model="copilot/gpt-6-luna")
    try:
        bad.open_stream()
        await bad.start()
        await bad.say("hello")
        from manager_support import enable_manager

        enable_manager(bad.home, "mock/manager_demo")
        await bad.say("what's going on?")
        assert bad.of("manager.state")[-1]["data"]["error"] is None
        assert bad.manager.current_episode().model == "mock/manager_demo"
    finally:
        await bad.close()


async def test_cancel_before_any_side_effect_interrupts_the_turn(h, monkeypatch):
    from nexus import runtime as runtime_module
    from nexus.llmhub.types import Done, PartDone, Text, TextDelta

    gate = asyncio.Event()

    class Slow:
        name = "scripted"

        async def stream(self, req):
            yield TextDelta("Thinking about it. ")
            await gate.wait()
            yield TextDelta("Never said.")
            yield PartDone(Text("Thinking about it. Never said."))
            yield Done("end_turn")

    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (Slow(), "m"))
    h.open_stream()
    await h.start()
    await h.say("go on", wait=False)
    await until(h.spoken, what="the first spoken words")
    response = await h.client.post("/api/manager/cancel", json={"stream_id": h.stream.stream_id})
    assert response.json()["cancelled"] is True and response.json()["muted"] is True
    await h.settle()
    assert h.spoken() == ["Thinking about it."]
    episode = h.manager.current_episode()
    assert h.store.turns_for_session(episode.id)[-1]["status"] == "interrupted"


async def test_cancel_after_an_act_mutes_speech_but_lets_the_turn_finish(h):
    project = h.project()
    seed(h.store, project, title="Flaky test", user="x", answer="y", now=time.time())
    h.open_stream()
    await h.start()
    await h.say("what's going on?")
    h.manager.turn = None
    from nexus.manager.turn import TurnState

    turn = TurnState("mt_x", "typed", "tell it hi", index=9)
    turn.acted = True
    h.manager.turn = turn
    result = await h.manager.cancel(h.stream.stream_id)
    assert result["cancelled"] is False and result["muted"] is True and "keeps going" in result["reason"]
    assert turn.muted is True
    h.manager.turn = None


async def test_activity_and_card_dismiss_are_accepted_from_the_holder(h):
    h.open_stream()
    await h.start()
    await h.say("what's going on?")
    card = h.card()
    ok = await h.client.post("/api/manager/activity", json={"stream_id": h.stream.stream_id, "listening": True, "speaking": False})
    assert ok.status_code == 204 and h.manager.call.listening is True
    stale = await h.client.post("/api/manager/card/dismiss", json={"stream_id": h.stream.stream_id, "card_id": "card_old"})
    assert stale.status_code == 204 and h.manager.stage.card is not None  # a stale id changes nothing
    done = await h.client.post("/api/manager/card/dismiss", json={"stream_id": h.stream.stream_id, "card_id": card["id"]})
    await h.flush()
    assert done.status_code == 204 and h.card() is None and h.manager.stage.card is None
    bad = await h.client.post("/api/manager/activity", json={"stream_id": h.stream.stream_id, "listening": "yes", "speaking": False})
    assert bad.status_code == 400


async def test_the_next_delta_tells_the_manager_the_user_closed_the_card(h):
    h.open_stream()
    await h.start()
    await h.say("what's going on?")
    await h.client.post("/api/manager/card/dismiss", json={"stream_id": h.stream.stream_id, "card_id": h.card()["id"]})
    await h.say("okay")
    episode = h.manager.current_episode()
    last_user = [m for m in h.store.messages(episode.id) if m.message.role == "user"][-1]
    assert "The user closed the board card you showed." in last_user.message.parts[0].text


async def test_first_turn_has_a_snapshot_and_later_turns_only_a_delta(h):
    project = h.project()
    first = seed(h.store, project, title="Docs pass", user="x", answer="y", now=time.time(), age_days=0.2)
    h.open_stream()
    await h.start()
    await h.say("hello")
    await h.say("hello again")
    h.rt.errors.clear()
    h.store.update_session(first.id, title="Docs pass renamed")
    episode = h.manager.current_episode()
    users = [m.message.parts[0].text for m in h.store.messages(episode.id) if m.message.role == "user"]
    assert "State of Nexus now" in users[0] and "docs-pass" in users[0]
    assert "State of Nexus now" not in users[1] and "<nexus_state>" not in users[1]
    assert users[1].rstrip().endswith("</user_said>")


async def test_idle_and_size_do_not_roll_over_and_archive_starts_new_session(h):
    h.open_stream()
    await h.start()
    await h.say("what's going on?")
    first = h.manager.current_episode()
    h.manager.clock = lambda: time.time() + 31 * 60
    await h.say("what's going on?")
    assert h.manager.current_episode().id == first.id
    h.store.set_tree_archived(first.id, True)
    await h.say("what's going on?")
    second = h.manager.current_episode()
    assert second.id != first.id and not second.archived
    assert len(h.manager.episodes()) == 2


async def test_a_new_call_does_not_start_a_new_episode(h):
    h.open_stream()
    await h.start()
    await h.say("what's going on?")
    first = h.manager.current_episode()
    await h.client.post("/api/manager/stop", json={"stream_id": h.stream.stream_id})
    second_stream = h.open_stream([])
    await h.start("tui", second_stream)
    await h.say("what's going on?", stream=second_stream)
    assert h.manager.current_episode().id == first.id


async def test_a_wake_turn_cannot_act_and_says_so(h):
    project = h.project()
    seed(h.store, project, title="Docs pass", user="x", answer="y", now=time.time())
    h.open_stream()
    await h.start()
    await h.say("what's going on?")
    h.manager.wake("start fix the dictation cue in nexus")
    await h.settle()
    assert h.manager.tools  # tools exist, and the turn that ran had no authority
    audit = h.store.audit()
    assert audit and audit[0]["tool"] == "start_session" and audit[0]["ok"] is False
    assert len(h.store.sessions()) == 1
    assert any("notification" in (r["result"] or "") for r in audit)


async def _async(value):
    return value


async def test_model_excerpt_is_bounded_redacted_and_restored_with_tool_status(h):
    h.project()
    h.open_stream()
    await h.start()
    await h.say("what's going on?")
    previews = [e["data"]["preview"] for e in h.of("manager.preview")]
    assert previews
    assert any(p["tool"] and p["tool"]["status"] == "running" for p in previews)
    assert any(p["tool"] and p["tool"]["status"] == "done" for p in previews)
    h.manager._preview(h.manager.call, "\n".join(["earlier"] * 4 + ['password = "hidden"']), "Input", force=True)
    status = (await h.client.get("/api/manager")).json()["call"]["preview"]
    assert len(status["lines"]) <= 3 and status["clipped"]
    assert "hidden" not in str(status)
    assert status["tool"]["status"] == "done"


async def test_a_retired_call_cannot_update_the_new_holders_excerpt(h):
    stream = h.open_stream()
    await h.start("first", stream)
    retired = h.manager.call
    other = h.open_stream([])
    await h.start("second", other)
    before = len(h.of("manager.preview"))
    h.manager._preview(retired, "old call output", "Model", force=True)
    assert h.manager.call.preview is None
    assert len(h.of("manager.preview")) == before


async def test_details_include_full_current_text_and_pretty_tool_arguments(h):
    h.project(); h.open_stream(); await h.start()
    await h.say("what's going on?")
    previews = [event["data"]["preview"] for event in h.of("manager.preview")]
    tool = next(p["tool"] for p in previews if p.get("tool"))
    assert not tool["arguments"].startswith('"{')
    text = "full detail\n" * 100
    h.manager._preview(h.manager.call, text, "Response", force=True)
    assert h.manager.call.preview["text"] == text
    assert not h.manager.call.preview["details_clipped"]
    h.manager._preview(h.manager.call, "x" * 13000, "Response", force=True)
    assert len(h.manager.call.preview["text"]) == 12000
    assert h.manager.call.preview["details_clipped"]


async def test_debug_session_is_fixed_without_a_call_or_model_request(h):
    first = await h.client.post("/api/manager/session")
    assert first.status_code == 200
    session = first.json()
    assert session["kind"] == "manager"
    assert (await h.client.post("/api/manager/session")).json()["id"] == session["id"]
    assert (await h.client.get("/api/manager/session")).json()["id"] == session["id"]
    assert h.manager.call is None and h.manager.live is None
    assert not h.of("request.start")
    normal = (await h.client.get("/api/session")).json()
    assert session["id"] not in str(normal)
    assert session["id"] in str((await h.client.get("/api/session?kind=manager")).json())
    snapshot = (await h.client.get("/api/snapshot", params={"session": session["id"]})).json()
    assert any(row["id"] == session["id"] and row["kind"] == "manager" for row in snapshot["sessions"])
    assert session["id"] in str((await h.client.get("/api/snapshot")).json())
    accepted = await h.client.post(f"/api/session/{session['id']}/prompt", json={"text": "hello"})
    assert accepted.status_code == 202
    await until(lambda: h.manager.call is None)


async def test_existing_episode_keeps_its_frozen_tool_prefix(h):
    episode = h.manager._new_episode("mock/manager_demo")
    snapshot = h.store.snapshot(episode.id)
    snapshot["tools"] = [name for name in snapshot["tools"] if name != "web_search"]
    snapshot["tool_definitions"] = {name: snapshot["tool_definitions"][name] for name in snapshot["tools"]}
    snapshot["system_prompt"] = "old frozen prompt"
    h.store.set_snapshot(episode.id, snapshot)
    agent = h.manager.build_agent(episode)
    assert list(agent.tools) == snapshot["tools"]
    assert agent.instructions == "old frozen prompt"


async def test_audio_stop_preserves_the_manager_control_call_and_debug_session(h):
    stream = h.open_stream()
    started = await h.client.post("/api/manager/start", json={"stream_id": stream.stream_id, "client_id": "tui", "audio": False})
    assert started.status_code == 200
    session = (await h.client.post("/api/manager/session")).json()
    response = await h.client.post("/api/manager/live/stop", json={"stream_id": stream.stream_id})
    assert response.status_code == 204
    assert h.manager.call.active and h.manager.call.call_id == started.json()["call_id"]
    assert h.manager.current_episode().id == session["id"]


async def test_typed_start_in_live_mode_needs_no_live_consent(tmp_path, monkeypatch):
    h = Harness(tmp_path, monkeypatch, mode="live")
    try:
        stream = h.open_stream()
        response = await h.client.post("/api/manager/start", json={"stream_id": stream.stream_id, "client_id": "tui", "audio": False})
        assert response.status_code == 200 and response.json()["mode"] == "live"
        assert h.manager.live is None
        refused = await h.client.post("/api/manager/live/start", json={"stream_id": stream.stream_id})
        assert refused.status_code == 409 and refused.json()["code"] == "consent_required"
    finally:
        await h.close()


@pytest.mark.parametrize("text", [
    "bye", "Bye.", "bye bye", "Bye-bye!", "okay bye", "Okay, bye bye.",
    "alright goodbye", "thanks, bye", "Thanks! Good night.", "see you", "That's all.",
    "That is all for now.", "end the call", "hang up", "okay, thanks, that's all for now",
])
def test_spoken_end_phrases_match(text):
    from nexus.manager.service import is_end_phrase
    assert is_end_phrase(text)


@pytest.mark.parametrize("text", [
    "", "   ", "okay", "thanks", "what's up?", "say bye to the team in the email",
    "can you tell the team goodbye for me", "that's all right, keep going",
    "good night and check the weather", "bye for now, tell me the weather",
])
def test_spoken_end_phrases_reject_longer_or_non_farewell_text(text):
    from nexus.manager.service import is_end_phrase
    assert not is_end_phrase(text)


async def test_an_idle_call_ends_after_the_timeout_and_leaves_sessions_alone(h):
    project = h.project()
    seed(h.store, project, title="Keep me", user="hello", answer="hi", now=time.time())
    h.manager.call_idle_seconds = 0.1
    h.open_stream()
    started = await h.start()
    await until(lambda: not h.manager.call.active, timeout=3, what="the idle call to end")
    await h.flush()
    last = h.of("manager.state")[-1]["data"]
    assert last["call_id"] == started["call_id"] and last["active"] is False
    assert len(h.store.sessions()) == 1


async def test_activity_before_the_deadline_postpones_the_idle_end(h):
    h.manager.call_idle_seconds = 0.2
    h.open_stream()
    started = await h.start()
    await asyncio.sleep(0.12)
    h.manager.note_activity(started["call_id"])
    await asyncio.sleep(0.12)
    assert h.manager.call.active
    await until(lambda: not h.manager.call.active, timeout=3, what="the idle call to end")


async def test_running_work_pauses_the_idle_countdown_until_a_full_idle_period_after_it(h, monkeypatch):
    from nexus import runtime as runtime_module
    from nexus.llmhub.types import Done, PartDone, Text, TextDelta

    gate = asyncio.Event()

    class Slow:
        name = "scripted"

        async def stream(self, req):
            yield TextDelta("Working. ")
            await gate.wait()
            yield TextDelta("Done.")
            yield PartDone(Text("Working. Done."))
            yield Done("end_turn")

    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (Slow(), "m"))
    project = h.project()
    seed(h.store, project, title="Work", user="x", answer="y", now=time.time())
    h.manager.call_idle_seconds = 0.5
    h.open_stream()
    await h.start()
    await h.say("go on", wait=False)
    await until(lambda: h.manager.turn is not None, what="the turn to start")
    await asyncio.sleep(0.7)
    assert h.manager.call.active
    released_at = time.monotonic()  # before the turn can end, so a slow machine only adds to the wait
    gate.set()
    await h.settle()
    assert h.manager.call.active
    await until(lambda: not h.manager.call.active, timeout=3, what="the idle call to end")
    assert time.monotonic() - released_at >= 0.45


async def test_pending_delegation_blocks_the_idle_end(h):
    class Pending:
        def __init__(self) -> None:
            self._pending_delegations = {"d1"}

        async def close(self, reason="done"):
            pass

    # Pending before the call starts: a slow start must not reach the idle limit first.
    voice = Pending()
    h.manager.live = voice
    h.manager.call_idle_seconds = 0.1
    h.open_stream()
    started = await h.start()
    assert h.manager.live is voice
    await asyncio.sleep(0.2)
    assert h.manager.call.active
    voice._pending_delegations.clear()
    h.manager.note_activity(started["call_id"])
    await until(lambda: not h.manager.call.active, timeout=3, what="the idle call to end")


async def test_stop_cancels_the_idle_timer_and_a_new_call_gets_a_fresh_one(h):
    h.manager.call_idle_seconds = 0.1
    h.open_stream()
    first = await h.start()
    first_task = h.manager._idle_task
    response = await h.client.post("/api/manager/stop", json={"stream_id": h.stream.stream_id})
    assert response.status_code == 204
    await h.flush()
    assert first_task is not None and first_task.done()
    them = [e["data"] for e in h.of("manager.state")
            if e["data"]["call_id"] == first["call_id"] and e["data"]["active"] is False]
    assert len(them) == 1
    h.manager.call_idle_seconds = 0.3
    second = await h.start()
    second_task = h.manager._idle_task
    assert second_task is not None and not second_task.done() and second_task is not first_task
    await asyncio.sleep(0.15)
    assert h.manager.call.active and h.manager.call.call_id == second["call_id"]
    response = await h.client.post(
        "/api/manager/stop", json={"stream_id": h.stream.stream_id, "call_id": second["call_id"]})
    assert response.status_code == 204
