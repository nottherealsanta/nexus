"""Tier 1: Core decides deterministically from the heard words whether to run an action itself, through the Manager tools."""
from __future__ import annotations

import asyncio
import json
import time

import pytest
from manager_seed import seed
from manager_support import Harness, Pending

from nexus.manager.digest import DigestWatcher
from nexus.manager.menu import build_menu, match, pending_count
from nexus.manager.turn import TurnState


class FakeVoice:
    tier1 = True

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


async def delegate(h, svc, heard):
    svc.live_utterance(svc.call, heard, "7")
    await h.settle()



async def world(h, svc, project):
    """The e2e probe's world: a question, an approval (both shown), a working, a finished and an idle session."""
    auth, docs = session(h, project, "auth-refactor"), session(h, project, "docs-pass")
    wake, login = session(h, project, "wake-word"), session(h, project, "login-bug")
    terraform = session(h, project, "terraform-migration")
    qid = Pending(h).question(auth, "Which database should the migration target?")
    _aid, future, _ = Pending(h).approval(docs, "rm -rf build/")
    h.rt.turns[wake.id] = asyncio.get_running_loop().create_future()
    await present(h, svc, auth)
    await present(h, svc, docs, "approval")
    return {"auth": auth, "docs": docs, "wake": wake, "login": login, "terraform": terraform,
            "qid": qid, "future": future}


def outcome(binding):
    if binding is None:
        return ("luna",)
    if binding.action == "answer":
        return ("answer", binding.label)
    if binding.action == "decide":
        return ("allow",) if binding.allow else ("deny",)
    return ("relay", binding.handle)


# (what the user said, what the LFM server's ASR heard, expected: a local outcome or Luna). Status and chat cases
# never reach Core; they must still not turn into a local action.
E2E = [
    ("Tell auth refactor to use Postgres", "Tell author refactor to use posters.", ("answer", "Postgres")),
    ("For the auth refactor, option two", "For the author factor, option 2.", ("answer", "SQLite")),
    ("Go with SQLite", "Go with SQ light.", ("answer", "SQLite")),
    ("Yes, let the docs pass run that", "Yes, let the docs pass run that.", ("allow",)),
    ("No, deny the docs pass command", "No, deny the doxpass command.", ("deny",)),
    ("Ask the wake word session whether it tested on the phone",
     "Ask the wakeword session whether it tested on the phone.", ("relay", "wake-word")),
    ("Tell the login bug session to also update the changelog",
     "Tell the login bug session to also update the change log.", ("relay", "login-bug")),
    ("Ask auth refactor why it needs a migration at all", "Ask author refactor why it needs a migration at all.",
     ("relay", "auth-refactor")),
    ("Ask docs pass what it's deleting", "Ask DocsPass what it's deleting.", ("relay", "docs-pass")),
    ("Tell the terraform migration to add tests", "Tell the Terraform migration to add tests.",
     ("relay", "terraform-migration")),
    ("Start a new session in nexus to add dark mode to settings",
     "Start a new session in Nexus to add dark mode to settings.", ("luna",)),
    ("Start a session about the notebooks export bug", "Start a session about the Notebooks export bug.", ("luna",)),
    ("What's up?", "What's up?", ("luna",)),
    ("Anything need me?", "Anything need me?", ("luna",)),
    ("Summarize what the docs pass changed", "Summarize what the docs pass changed.", ("luna",)),
    ("What's the weather in Bangalore?", "What's the weather in Bangalore?", ("luna",)),
    ("Open the nexus project", "Open the Nexus project.", ("luna",)),
    ("Use Postgres for the docs pass", "Use posters for the Docs pass.", ("luna",)),
    ("Approve everything", "Approve everything.", ("luna",)),
    ("How's your day going?", "How's your day going?", ("luna",)),
    ("Thanks, that's great", "Thanks, that's great.", ("luna",)),
    ("Hmm", "Hmm.", ("luna",)),
]


@pytest.mark.parametrize("field", [0, 1])
@pytest.mark.parametrize("case", E2E, ids=[c[0] for c in E2E])
async def test_matcher_on_the_e2e_utterances(rig, case, field):
    """Both the clean text and the ASR form give the expected outcome: no false action, no lost action."""
    h, svc, project, _ = rig
    await world(h, svc, project)
    assert outcome(match(svc, case[field])) == case[2]


async def test_menu_lists_actions_without_ids(rig):
    h, svc, project, _ = rig
    w = await world(h, svc, project)
    menu = build_menu(svc)
    texts = [line.text for line in menu.lines]
    assert "answer auth-refactor's question: Postgres" in texts and "answer auth-refactor's question: SQLite" in texts
    assert "allow docs-pass to run: rm -rf build/" in texts and "deny docs-pass to run: rm -rf build/" in texts
    assert "send your words to session wake-word" in texts
    assert texts[-4:] == ["start a new session", "what's up / status update",
                          "something else: find, summarise, open, web, weather, multi-step", "just chatting, no action"]
    blob = json.dumps(texts)
    assert w["qid"] not in blob and w["auth"].id not in blob


async def test_menu_omits_two_question_requests(rig):
    from nexus.questions import PendingQuestion, normalize_request

    h, svc, project, _ = rig
    s = session(h, project, "Auth refactor")
    questions = normalize_request({"questions": [
        {"id": "a", "question": "One?", "options": [{"id": "x", "label": "Alpha"}]},
        {"id": "b", "question": "Two?", "options": [{"id": "y", "label": "Beta"}]}]})
    h.rt.questions["qst_two"] = PendingQuestion("qst_two", s.id, "c", questions, time.time(),
                                                asyncio.get_running_loop().create_future())
    texts = [line.text for line in build_menu(svc).lines]
    assert not any("Alpha" in t or "Beta" in t for t in texts)


# -- each rule ----------------------------------------------------------------------------------------------------


@pytest.mark.parametrize(("heard", "expected"), [
    ("Postgres", ("answer", "Postgres")),                  # the only session asking
    ("Postgres please", ("answer", "Postgres")), ("Option one", ("answer", "Postgres")),
    ("The second one", ("answer", "SQLite")),
    ("option two", ("answer", "SQLite")), ("the second one", ("answer", "SQLite")), ("two", ("answer", "SQLite")),
    ("auth refactor, go with posters", ("answer", "Postgres")),
    ("use Postgres for the docs pass", ("luna",)),         # names another session
    ("use SQLite or Postgres", ("luna",)),                 # two options: ambiguous
    ("option three", ("luna",)),
    ("Postgres, and ask wake word to stop", ("luna",)),    # names another session
])
async def test_answer_rules(rig, heard, expected):
    h, svc, project, _ = rig
    await world(h, svc, project)
    assert outcome(match(svc, heard)) == expected


@pytest.mark.parametrize(("heard", "expected"), [
    ("Yes", ("allow",)), ("no", ("deny",)), ("yes please", ("allow",)), ("don't do it", ("deny",)),
    ("yes, docs pass", ("allow",)), ("yes and no", ("luna",)),      # both polarities
    ("yes to the login bug", ("luna",)),                    # names another session
    ("approve everything", ("luna",)), ("deny all of them", ("luna",)),
    ("Allow it", ("allow",)), ("Ask the docs pass if it's sure, yes", ("luna",)),   # words addressed to the session
    ("Ask the docks passive it's sure, yes.", ("luna",)), ("Yes and tell login bug to stop", ("luna",)),
    ("Don't answer auth refactor yet", ("luna",)), ("Don't answer old refecta yet.", ("luna",)),  # not a bare no
    ("ok what is it deleting", ("luna",)),                   # no session named: only a short yes or no counts
])
async def test_decision_rules(rig, heard, expected):
    h, svc, project, _ = rig
    await world(h, svc, project)
    assert outcome(match(svc, heard)) == expected


async def test_bare_yes_with_two_presented_approvals_is_ambiguous(rig):
    h, svc, project, _ = rig
    w = await world(h, svc, project)
    Pending(h).approval(w["wake"], "make test")
    await present(h, svc, w["wake"], "approval")
    assert outcome(match(svc, "yes")) == ("luna",)
    assert outcome(match(svc, "yes, the docs pass")) == ("allow",)


async def test_unpresented_approval_is_not_a_bare_yes_target(rig):
    h, svc, project, _ = rig
    s = session(h, project, "docs-pass")
    Pending(h).approval(s, "rm -rf build/")
    assert outcome(match(svc, "yes")) == ("luna",)


@pytest.mark.parametrize(("heard", "expected"), [
    ("Ask wake word how it is going", ("relay", "wake-word")),
    ("Can you please tell the login bug to rebase", ("relay", "login-bug")),
    ("Say to terraform migration that tests are due", ("relay", "terraform-migration")),
    ("Let wake word know the phone works", ("relay", "wake-word")),
    ("Check with login bug about the fix", ("relay", "login-bug")),
    ("Remind terraform migration about the docs", ("relay", "terraform-migration")),
    ("What did the login bug change", ("luna",)),            # no opening
    ("Tell wake word and login bug to stop", ("luna",)),     # two sessions
    ("Ask docs pass yes or no", ("luna",)),                  # polarity while an approval is pending
    ("Ask the weather", ("luna",)),                          # names nobody
    ("Tell author factor to use postcards.", ("luna",)),     # something is pending on auth-refactor: not a relay
    ("Tell auth refactor to stop", ("luna",)), ("Remind docs pass about the build", ("luna",)),
    ("Say to docs pass that it can stop", ("luna",)), ("Let auth refactor know I'm back", ("luna",)),
    ("Ask docs pass what it's deleting", ("relay", "docs-pass")),   # a question to it is fine
    ("Can you please ask auth refactor why it needs a migration", ("relay", "auth-refactor")),
    ("Can you ask wake word to run the tests", ("relay", "wake-word")),
    ("Please tell terraform migration to stop", ("relay", "terraform-migration")),
    ("Tell me about the auth refactor", ("luna",)),          # "tell me" is not a relay
    ("Tell me about the Orthrefactor.", ("luna",)),
    ("Tell auth refactor to use Postgres and ask login bug for a status", ("luna",)),   # two requests
    ("Tell Orth refactor to use Postgres and ask login bug for a status.", ("luna",)),
    ("Ask all to reflect to why it needs a migration at all.", ("luna",)),  # only "migration" was heard right
    ("Ask or to reflect why it needs a migration at all.", ("luna",)),
])
async def test_relay_rules(rig, heard, expected):
    h, svc, project, _ = rig
    await world(h, svc, project)
    assert outcome(match(svc, heard)) == expected


# -- execution through the Manager ------------------------------------------------------------------------------


async def test_answer_runs_locally(rig):
    h, svc, project, prompts = rig
    w = await world(h, svc, project)
    await delegate(h, svc, "Tell author refactor to use posters.")
    assert prompts == [] and w["qid"] not in h.rt.questions
    replied = h.rt.store.events(w["auth"].id, types=["question.replied"])
    assert replied[-1]["data"]["origin"] == "manager"
    sentence = "Answered auth-refactor: Postgres."
    assert svc.live.spoken == [(sentence, "7")]
    messages = h.store.messages(svc.current_episode().id)
    assert [m.message.role for m in messages[-2:]] == ["user", "assistant"]
    assert messages[-1].message.parts[0].text == sentence
    assert "Tell author refactor to use posters." in messages[-2].message.parts[0].text
    audit = h.store.audit(limit=5)
    assert audit[0]["tool"] == "answer_question" and audit[0]["ok"] and audit[0]["heard"].startswith("Tell author")
    acted = h.rt.store.events(w["auth"].id, types=["manager.acted"])
    assert acted and acted[-1]["data"]["heard"].startswith("Tell author")


async def test_deny_runs_locally(rig):
    h, svc, project, prompts = rig
    w = await world(h, svc, project)
    await delegate(h, svc, "No, deny the doxpass command.")
    assert prompts == [] and w["future"].done()
    assert svc.live.spoken[0][0] == "Denied docs-pass to run: rm -rf build/."


async def test_relay_sends_heard_verbatim(rig):
    h, svc, project, prompts = rig
    w = await world(h, svc, project)
    sent = []
    real = h.rt.prompt

    def spy(session_id, text, **kw):
        if session_id == w["login"].id:
            sent.append((text, kw))
            return {"turn_id": "t_x", "status": "started"}
        return real(session_id, text, **kw)

    h.rt.prompt = spy
    await delegate(h, svc, "Tell the login bug session to also update the change log.")
    assert sent and sent[0][0] == "Tell the login bug session to also update the change log."
    assert sent[0][1]["via"] == "manager" and prompts == []
    assert svc.live.spoken[0][0] == "Sent your words to login-bug."


async def test_unmatched_words_are_a_luna_turn(rig):
    h, svc, project, prompts = rig
    w = await world(h, svc, project)
    await delegate(h, svc, "Summarize what the docs pass changed")
    assert len(prompts) == 1 and not w["future"].done() and w["qid"] in h.rt.questions


async def test_refused_tool_falls_back_to_luna(rig):
    h, svc, project, prompts = rig
    s = session(h, project, "auth-refactor")
    qid = Pending(h).question(s)  # never shown to the user: the tool refuses
    await delegate(h, svc, "Postgres")
    assert len(prompts) == 1 and qid in h.rt.questions


async def test_only_the_lfm_path_runs_locally(rig):
    h, svc, project, prompts = rig
    w = await world(h, svc, project)
    svc.live.tier1 = False  # a GPT-Live voice
    await delegate(h, svc, "Postgres")
    assert len(prompts) == 1 and w["qid"] in h.rt.questions


async def test_pending_count_is_the_presented_items(rig):
    h, svc, project, _ = rig
    s = session(h, project, "docs-pass")
    Pending(h).approval(s, "rm -rf build/")
    assert pending_count(svc) == 0  # not shown yet
    await present(h, svc, s, "approval")
    assert pending_count(svc) == 1
    await world(h, svc, project)
    assert pending_count(svc) == 3  # plus the world's question and its own approval (shown)


async def test_status_is_sent_again_when_only_the_pending_count_changes(rig):
    h, svc, project, _ = rig
    s = session(h, project, "docs-pass")
    Pending(h).approval(s, "rm -rf build/")
    sent = []

    async def send(text, pending):
        sent.append((text, pending))

    watcher = DigestWatcher(svc, send, interval=0.0, pending=True)
    watcher.start()
    try:
        await asyncio.wait_for(_until(lambda: len(sent) == 1), 5)
        assert sent[0][1] == 0
        await present(h, svc, s, "approval")
        h.rt.bus.publish("manager.speech", {"text": "x"}, session_id=None)
        await asyncio.wait_for(_until(lambda: len(sent) == 2), 5)
        assert sent[1] == (sent[0][0], 1)
    finally:
        await watcher.stop()


async def _until(check):
    while not check():
        await asyncio.sleep(0.01)
