"""Tier 1: Core executes an action line the local LFM picked from the menu, through the ordinary Manager tools."""
from __future__ import annotations

import asyncio
import json
import time

import pytest
from manager_seed import seed
from manager_support import Harness, Pending, until

from nexus.manager.digest import DigestWatcher
from nexus.manager.menu import build_menu
from nexus.manager.turn import TurnState


class FakeVoice:
    def __init__(self) -> None:
        self.spoken: list[tuple[str, str | None]] = []
        self.done: list[tuple[str | None, bool]] = []

    def speak(self, text, delegation_id):
        self.spoken.append((text, delegation_id))

    def note(self, text, delegation_id=None):
        pass

    def turn_done(self, delegation_id, spoke, error):
        self.done.append((delegation_id, spoke))

    async def stop_speaking(self):
        pass

    async def close(self, reason="done"):
        pass


@pytest.fixture
async def rig(tmp_path, monkeypatch):
    h = Harness(tmp_path, monkeypatch)
    await h.start()
    svc = h.manager
    svc.live = FakeVoice()
    project = h.project()
    prompts: list[tuple] = []

    def prompt(session_id, text, **kw):
        prompts.append((session_id, text, kw))
        return {"turn_id": "t_fake", "status": "started"}

    real_prompt = h.rt.prompt

    def routed(session_id, text, **kw):
        if session_id == (svc.current_episode().id if svc.current_episode() else None):
            return prompt(session_id, text, **kw)
        return real_prompt(session_id, text, **kw)

    monkeypatch.setattr(h.rt, "prompt", routed)
    yield h, svc, project, prompts
    await h.close()


def session(h, project, title):
    return seed(h.store, project, title=title, user="hi", answer="ok", now=time.time(), age_days=0.1)


async def present(h, svc, session_, kind="question"):
    """The Manager showed the pending item on an earlier turn (index 0)."""
    svc.turn = TurnState("mt_0", "speech", "show", index=0)
    approvals, questions = svc.tools._pending(session_)
    for request in approvals if kind == "approval" else questions:
        svc.tools._present(request["id"], request)
    svc.turn = None


def pick(menu, prefix):
    return next(line for line in menu.lines if line.text.startswith(prefix))


async def delegate(h, svc, heard, menu=None, line=None, *, version=None, n=None):
    choice = None
    if line is not None:
        choice = {"version": version or menu.version, "n": n or line.n}
    svc.live_utterance(svc.call, heard, "7", choice)
    await h.settle()


async def test_menu_lists_actions_without_ids(rig):
    h, svc, project, _ = rig
    s = session(h, project, "Auth refactor")
    aid, _, _ = Pending(h).approval(s, "rm -rf build/")
    qid = Pending(h).question(s)
    menu = build_menu(svc)
    texts = [line.text for line in menu.lines]
    assert any(t.startswith("answer ") and t.endswith("question: Postgres") for t in texts)
    assert any(t.endswith("question: SQLite") for t in texts)
    assert any(t.startswith("allow ") and "rm -rf build/" in t for t in texts)
    assert any(t.startswith("deny ") for t in texts)
    assert any(t.startswith("send your words to session ") for t in texts)
    assert texts[-4:] == ["start a new session", "what's up / status update",
                          "something else: find, summarise, open, web, weather, multi-step", "just chatting, no action"]
    assert [line.kind for line in menu.lines[-4:]] == ["luna", "status", "luna", "chat"]
    blob = json.dumps(menu.wire())
    assert aid not in blob and qid not in blob and s.id not in blob and "pg" not in json.loads(blob)["lines"][0]["text"].split()
    assert menu.version.startswith("m_") and menu.version == build_menu(svc).version


async def test_answer_choice_runs_locally(rig):
    h, svc, project, prompts = rig
    s = session(h, project, "Auth refactor")
    qid = Pending(h).question(s)
    await present(h, svc, s)
    menu = build_menu(svc)
    line = next(x for x in menu.lines if x.text.endswith("SQLite"))
    await delegate(h, svc, "use sqlite for that", menu, line)
    assert prompts == []
    assert qid not in h.rt.questions
    replied = h.rt.store.events(s.id, types=["question.replied"])
    assert replied[-1]["data"]["origin"] == "manager"
    sentence = f"Answered {svc.retriever.handle_for(s)}: SQLite."
    assert svc.live.spoken == [(sentence, "7")]
    episode = svc.current_episode()
    messages = h.store.messages(episode.id)
    assert [m.message.role for m in messages[-2:]] == ["user", "assistant"]
    assert messages[-1].message.parts[0].text == sentence
    assert "use sqlite for that" in messages[-2].message.parts[0].text
    added = [e for e in h.rt.store.events(episode.id, types=["message.added"])]
    assert len(added) >= 2
    audit = h.store.audit(limit=5)
    assert audit[0]["tool"] == "answer_question" and audit[0]["ok"] and audit[0]["heard"] == "use sqlite for that"
    acted = h.rt.store.events(s.id, types=["manager.acted"])
    assert acted and acted[-1]["data"]["heard"] == "use sqlite for that"


async def test_relay_sends_heard_verbatim(rig):
    h, svc, project, prompts = rig
    s = session(h, project, "wake word")
    sent = []
    real = h.rt.prompt

    def spy(session_id, text, **kw):
        if session_id == s.id:
            sent.append((text, kw))
            return {"turn_id": "t_x", "status": "started"}
        return real(session_id, text, **kw)

    h.rt.prompt = spy
    menu = build_menu(svc)
    line = pick(menu, "send your words to session")
    await delegate(h, svc, "tell the wake word one to try again", menu, line)
    assert sent and sent[0][0] == "tell the wake word one to try again" and sent[0][1]["via"] == "manager"
    assert prompts == []
    assert svc.live.spoken[0][0].startswith("Sent your words to ")


@pytest.mark.parametrize("case", ["unpresented", "stale", "guard", "luna", "absent"])
async def test_falls_back_to_luna(rig, case):
    h, svc, project, prompts = rig
    s = session(h, project, "Auth refactor")
    qid = Pending(h).question(s)
    if case != "unpresented":
        await present(h, svc, s)
    menu = build_menu(svc)
    line = next(x for x in menu.lines if x.text.endswith("SQLite"))
    heard = "banana" if case == "guard" else "use sqlite"
    if case == "stale":
        await delegate(h, svc, heard, menu, line, version="m_000000000000")
    elif case == "luna":
        await delegate(h, svc, heard, menu, menu.lines[-1])
    elif case == "absent":
        await delegate(h, svc, heard)
    else:
        await delegate(h, svc, heard, menu, line)
    assert len(prompts) == 1
    assert qid in h.rt.questions
    assert not h.rt.store.events(s.id, types=["question.replied"])


async def test_menu_is_sent_when_it_changes(rig):
    h, svc, project, _ = rig
    sent = []

    async def status(text):
        pass

    async def menu(m):
        sent.append(m)

    watcher = DigestWatcher(svc, status, interval=0.0, send_menu=menu)
    watcher.start()
    await until(lambda: len(sent) == 1)
    s = session(h, project, "Auth refactor")
    Pending(h).question(s)
    await asyncio.sleep(0)
    h.rt.bus.publish("question.asked", {"id": "x"}, session_id=s.id)
    await until(lambda: len(sent) == 2)
    assert sent[0]["version"] != sent[1]["version"] and sent[0]["type"] == "menu"
    await watcher.stop()


@pytest.mark.parametrize(("verb", "heard"), [("deny", "Ask docs pass what it's deleting"), ("allow", "No, don't"),
                                             ("deny", "yes do it"), ("allow", "what does it want to delete")])
async def test_approval_words_guard_falls_back_to_luna(rig, verb, heard):
    h, svc, project, prompts = rig
    s = session(h, project, "docs pass")
    aid, future, _ = Pending(h).approval(s, "rm -rf build/")
    await present(h, svc, s, "approval")
    menu = build_menu(svc)
    line = next(x for x in menu.lines if x.text.startswith(verb + " "))
    await delegate(h, svc, heard, menu, line)
    assert len(prompts) == 1 and not future.done() and aid in h.rt.approvals


async def test_approval_words_pass_the_guard(rig):
    h, svc, project, prompts = rig
    s = session(h, project, "docs pass")
    _aid, future, _ = Pending(h).approval(s, "rm -rf build/")
    await present(h, svc, s, "approval")
    menu = build_menu(svc)
    line = next(x for x in menu.lines if x.text.startswith("deny "))
    await delegate(h, svc, "no, don't let it", menu, line)
    assert prompts == [] and future.done()
    assert svc.live.spoken[0][0].startswith("Denied ")


async def test_menu_omits_two_question_requests(rig):
    import asyncio as aio

    from nexus.questions import PendingQuestion, normalize_request

    h, svc, project, _ = rig
    s = session(h, project, "Auth refactor")
    questions = normalize_request({"questions": [
        {"id": "a", "question": "One?", "options": [{"id": "x", "label": "Alpha"}]},
        {"id": "b", "question": "Two?", "options": [{"id": "y", "label": "Beta"}]}]})
    h.rt.questions["qst_two"] = PendingQuestion("qst_two", s.id, "c", questions, time.time(),
                                                aio.get_running_loop().create_future())
    texts = [line.text for line in build_menu(svc).lines]
    assert not any("Alpha" in t or "Beta" in t for t in texts)


async def _world(rig, approval=False):
    h, svc, project, prompts = rig
    auth = session(h, project, "Auth refactor")
    docs = session(h, project, "Docs pass")
    session(h, project, "Login bug")
    if approval:
        _aid, future, _ = Pending(h).approval(docs, "rm -rf build/")
        await present(h, svc, docs, "approval")
        return h, svc, prompts, docs, future
    qid = Pending(h).question(auth)
    await present(h, svc, auth)
    return h, svc, prompts, auth, qid


@pytest.mark.parametrize(("heard", "label"), [("Use Postgres for the docs pass", "Postgres"),
                                              ("Yes, let the docs pass run that", "SQLite")])
async def test_answer_naming_another_session_goes_to_luna(rig, heard, label):
    h, svc, prompts, _, qid = await _world(rig)
    menu = build_menu(svc)
    line = next(x for x in menu.lines if x.text.endswith(label))
    await delegate(h, svc, heard, menu, line)
    assert len(prompts) == 1 and qid in h.rt.questions


async def test_asr_misheard_session_name_still_answers_locally(rig):
    h, svc, prompts, _, qid = await _world(rig)
    menu = build_menu(svc)
    line = next(x for x in menu.lines if x.text.endswith("Postgres"))
    await delegate(h, svc, "Tell author refactor to use Postgres", menu, line)
    assert prompts == [] and qid not in h.rt.questions


async def test_deny_with_summarize_words_goes_to_luna(rig):
    h, svc, prompts, _, future = await _world(rig, approval=True)
    menu = build_menu(svc)
    line = next(x for x in menu.lines if x.text.startswith("deny "))
    await delegate(h, svc, "Summarize what the docs pass changed", menu, line)
    assert len(prompts) == 1 and not future.done()


async def test_relay_naming_another_session_goes_to_luna(rig):
    h, svc, prompts, _, _ = await _world(rig)
    menu = build_menu(svc)
    line = next(x for x in menu.lines if x.text.startswith("send your words to session auth"))
    await delegate(h, svc, "Tell the login bug session to also update the changelog", menu, line)
    assert len(prompts) == 1
