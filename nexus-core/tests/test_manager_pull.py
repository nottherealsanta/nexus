"""The Manager pulls: it never speaks or raises a card unprompted, reports pending items on request, and every
turn reflects the current pending state (resolved items said as resolved)."""
from __future__ import annotations

import asyncio
import time

import pytest
from manager_seed import seed
from manager_support import Harness, Pending

from nexus.manager.prompt import PROMPT
from nexus.manager.turn import TurnState


@pytest.fixture
async def h(tmp_path, monkeypatch):
    harness = Harness(tmp_path, monkeypatch)
    harness.store.set_preference("model.last", "mock/hello")
    yield harness
    await harness.close()


def session(h, title):
    return seed(h.store, h.project(), title=title, user="u", answer="a", now=time.time(), age_days=0.1)


def user_texts(h):
    episode = h.manager.current_episode()
    return ["".join(p.text for p in m.message.parts if hasattr(p, "text"))
            for m in h.store.messages(episode.id) if m.message.role == "user"]


async def test_a_question_or_approval_during_a_call_produces_no_speech_or_card(h):
    s = session(h, "Auth refactor")
    h.pending = Pending(h)
    aid, _future, _ = h.pending.approval(s)
    h.open_stream()
    await h.start()
    qid = h.pending.question(s)
    h.rt.bus.publish("session.error", {"kind": "provider", "message": "boom"}, session_id=s.id)
    await asyncio.sleep(1.3)
    await h.flush()
    assert h.of("manager.speech") == []
    assert h.of("manager.card") == []
    assert h.card() is None
    assert qid in h.rt.questions and aid in h.rt.approvals


async def test_a_resolved_pending_item_is_stated_as_resolved_in_the_next_turn(h):
    s = session(h, "Auth refactor")
    qid = Pending(h).question(s)
    h.open_stream()
    await h.start()
    await h.say("what's waiting?")
    first = user_texts(h)[-1]
    assert "needs answer" in first
    pending = h.rt.questions.pop(qid)
    if not pending.future.done():
        pending.future.set_result([])
    await h.say("what's new?")
    second = user_texts(h)[-1]
    assert "Question in auth-refactor was answered in the session; no longer pending" in second


async def test_overview_lists_every_needs_you_session_and_all_pending_requests(h):
    sessions = [session(h, f"Task {name}") for name in ("alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta")]
    for n, s in enumerate(sessions):
        Pending(h).question(s, f"Which option for task {n}?")
    h.manager.turn = TurnState("mt_1", "typed", "what's waiting", index=1)
    out = await h.manager.tools.overview({})
    assert "Needs the user: 7" in out
    assert "more not listed" not in out
    for n, s in enumerate(sessions):
        assert h.manager.retriever.handle_for(s) in out
        assert f"Which option for task {n}?" in out


async def test_answer_question_works_after_overview_reported_it(h):
    s = session(h, "Auth refactor")
    qid = Pending(h).question(s)
    handle = h.manager.retriever.handle_for(s)
    h.manager.turn = TurnState("mt_1", "typed", "what's waiting?", index=1)
    out = await h.manager.tools.overview({})
    assert qid in out and "Which database should the test use?" in out
    h.manager.turn = TurnState("mt_2", "typed", "Postgres please", index=2)
    result = await h.manager.tools.answer_question(
        {"handle": handle, "question": qid, "answers": [{"question_id": "db", "selected": ["Postgres"]}]})
    assert "Answered" in result
    assert qid not in h.rt.questions


def test_the_system_prompt_asks_for_pull_and_trusts_the_state_block():
    assert "Do not bring up pending approvals" in PROMPT
    assert "check with overview" in PROMPT
    assert "trust it over earlier" in PROMPT
