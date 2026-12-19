"""The Manager modal: new show cards, choices picking, stable card id/kind and last_card reopen."""
from __future__ import annotations

import subprocess
import time

import pytest
from manager_seed import project as seed_project
from manager_seed import seed
from manager_support import Harness

from nexus.manager import stage
from nexus.manager.live.cascade_prompt import TOOLS as CASCADE_TOOLS
from nexus.manager.live.prompt import INSTRUCTIONS
from nexus.manager.live.protocol import LiveSession
from nexus.manager.tools import definitions
from nexus.manager.turn import TurnState


@pytest.fixture
async def h(tmp_path, monkeypatch):
    harness = Harness(tmp_path, monkeypatch)
    yield harness
    await harness.close()


def _turn(h) -> None:
    episode = h.manager.current_episode()
    h.manager.turn = TurnState("mt_modal", "typed", "show me", index=1, episode_id=episode.id)


def test_markdown_diff_and_choices_card_builders_are_bounded_and_typed():
    markdown = stage.finish(stage.markdown("x" * 9000), focused=True, title="Plan")
    assert markdown.payload["kind"] == markdown.payload["type"] == "markdown"
    assert markdown.payload["id"].startswith("card_") and markdown.payload["clipped"] is True
    assert len(markdown.payload["markdown"]) <= stage.MARKDOWN_CHARS
    with pytest.raises(stage.CardError):
        stage.markdown(" ")

    body = stage.diff("--- a\n+++ b\n@@ -1 +1 @@\n-x\n+y\n", handle="auth-refactor", session_id="ses_1", path="a.txt")
    assert set(body) == {"type", "diff", "clipped", "handle", "session_id", "path"}
    assert body["type"] == "diff" and body["clipped"] is False
    long = stage.diff("+" * (stage.DIFF_CHARS + 50))
    assert long["clipped"] is True and len(long["diff"]) <= stage.DIFF_CHARS
    with pytest.raises(stage.CardError):
        stage.diff("")

    choices = stage.choices("Which db?", ["Postgres", "SQLite"])
    assert choices == {"type": "choices", "prompt": "Which db?", "options": ["Postgres", "SQLite"]}
    with pytest.raises(stage.CardError):
        stage.choices("Which?", ["Only one"])
    with pytest.raises(stage.CardError):
        stage.choices("Which?", [f"opt{i}" for i in range(7)])
    with pytest.raises(stage.CardError):
        stage.choices("Which?", ["A", " "])
    with pytest.raises(stage.CardError):
        stage.choices("", ["A", "B"])


async def test_show_creates_the_new_card_kinds_with_stable_id_and_kind(h):
    h.open_stream()
    await h.start()
    await h.say("hello")
    _turn(h)
    result = await h.manager.tools.show({"type": "markdown", "title": "Release plan", "markdown": "# Plan\n- ship"})
    assert "Showing a markdown card." in result
    await h.flush()
    card = h.card()
    assert card["type"] == "markdown" and card["kind"] == "markdown" and card["id"].startswith("card_")
    assert card["title"] == "Release plan" and card["markdown"] == "# Plan\n- ship" and card["clipped"] is False
    event = h.of("manager.card")[-1]["data"]["card"]
    assert event["id"] == card["id"] and event["kind"] == "markdown"
    status = (await h.client.get("/api/manager")).json()["call"]
    assert status["card"]["id"] == card["id"] and status["card"]["kind"] == "markdown"

    with pytest.raises(Exception, match="title"):
        await h.manager.tools.show({"type": "markdown", "markdown": "no title"})
    result = await h.manager.tools.show({
        "type": "choices", "title": "Pick one", "prompt": "Which database?", "options": ["Postgres", "SQLite"]})
    assert "Showing a choices card." in result
    await h.flush()
    card = h.card()
    assert card["type"] == "choices" and card["kind"] == "choices"
    assert card["prompt"] == "Which database?" and card["options"] == ["Postgres", "SQLite"]
    assert card["id"] != event["id"]


async def test_diff_card_fetches_session_changes_or_takes_manager_text(tmp_path, monkeypatch):
    h = Harness(tmp_path, monkeypatch)
    try:
        root = tmp_path / "diff-repo"
        root.mkdir()
        subprocess.run(["git", "init", "-q"], cwd=root, check=True)  # noqa: ASYNC221
        (root / "a.txt").write_text("old\n", encoding="utf-8")
        subprocess.run(["git", "add", "a.txt"], cwd=root, check=True)  # noqa: ASYNC221
        subprocess.run(["git", "-c", "user.name=T", "-c", "user.email=t@example.test", "commit", "-q", "-m", "init"],  # noqa: ASYNC221
                       cwd=root, check=True)
        (root / "a.txt").write_text("new\n", encoding="utf-8")
        proj = seed_project(h.store, tmp_path, "diff-repo")
        session = seed(h.store, proj, title="Diff repo", user="u", answer="a", now=time.time(), age_days=0.1)
        handle = h.manager.retriever.handle_for(session)
        h.open_stream()
        await h.start()
        await h.say("hello")
        _turn(h)
        await h.manager.tools.show({"type": "diff", "handle": handle})
        await h.flush()
        card = h.card()
        assert card["type"] == "diff" and card["kind"] == "diff" and card["clipped"] is False
        assert card["handle"] == handle and card["session_id"] == session.id
        assert "a.txt" in card["diff"] and "-old" in card["diff"] and "+new" in card["diff"]

        await h.manager.tools.show({"type": "diff", "handle": handle, "path": "a.txt"})
        await h.flush()
        assert h.card()["path"] == "a.txt" and "-old" in h.card()["diff"]

        await h.manager.tools.show({"type": "diff", "diff": "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n"})
        await h.flush()
        card = h.card()
        assert card["type"] == "diff" and "handle" not in card and "+b" in card["diff"]

        await h.manager.tools.show({"type": "diff", "diff": "+" * (stage.DIFF_CHARS + 100)})
        await h.flush()
        assert h.card()["clipped"] is True
    finally:
        await h.close()


async def test_choices_route_validates_closes_and_queues_the_users_typed_pick(h):
    h.open_stream()
    await h.start()
    await h.say("ask me")
    _turn(h)
    await h.manager.tools.show({"type": "choices", "prompt": "Which database?", "options": ["Postgres", "SQLite"]})
    await h.flush()
    card = h.card()
    stale = await h.client.post("/api/manager/card/choose", json={"card_id": "card_old", "option": "Postgres"})
    assert stale.status_code == 409 and stale.json()["code"] == "card_stale"
    bad = await h.client.post("/api/manager/card/choose", json={"card_id": card["id"], "option": "MySQL"})
    assert bad.status_code == 400
    chosen = await h.client.post("/api/manager/card/choose", json={"card_id": card["id"], "option": "Postgres"})
    assert chosen.status_code == 202 and chosen.json()["turn_id"].startswith("mt_")
    await h.flush()
    assert h.card() is None and h.of("manager.card")[-1]["data"]["card"] is None
    caption = [e for e in h.of("manager.caption") if e["data"]["role"] == "user"][-1]["data"]
    assert caption["text"] == 'The user picked "Postgres" for "Which database?".'
    await h.settle()
    episode = h.manager.current_episode()
    last_user = [m for m in h.store.messages(episode.id) if m.message.role == "user"][-1].message.parts[0].text
    assert '<user_said source="typed">\nThe user picked "Postgres" for "Which database?".\n</user_said>' in last_user
    again = await h.client.post("/api/manager/card/choose", json={"card_id": card["id"], "option": "Postgres"})
    assert again.status_code == 409


async def test_dismiss_without_stream_keeps_last_card_for_reopen(h):
    h.open_stream()
    await h.start()
    await h.say("show me")
    _turn(h)
    await h.manager.tools.show({"type": "markdown", "title": "Note", "markdown": "body"})
    await h.flush()
    card = h.card()
    dismissed = await h.client.post("/api/manager/card/dismiss", json={"card_id": card["id"]})
    assert dismissed.status_code == 204
    await h.flush()
    assert h.card() is None
    status = (await h.client.get("/api/manager")).json()["call"]
    assert status["card"] is None
    assert status["last_card"]["id"] == card["id"] and status["last_card"]["kind"] == "markdown"
    stale = await h.client.post("/api/manager/card/dismiss", json={"card_id": "card_old"})
    assert stale.status_code == 204
    status = (await h.client.get("/api/manager")).json()["call"]
    assert status["last_card"]["id"] == card["id"]


def test_voice_tool_lists_never_expose_show():
    names = [tool["function"]["name"] for tool in CASCADE_TOOLS]
    assert names == ["delegate"] and "show" not in names
    assert any(definition["name"] == "show" for definition in definitions())
    payload = LiveSession(instructions=INSTRUCTIONS).to_payload()
    assert "tools" not in payload and "show" not in payload
    assert "You have no tools of your own" in payload["instructions"]
