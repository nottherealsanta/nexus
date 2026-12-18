"""Manager rollover with recap and the user memory file (plan 87 steps 1-2)."""
from __future__ import annotations

import re
import time

import pytest
from manager_support import Harness

from nexus.manager import memory
from nexus.manager.prompt import PROMPT
from nexus.manager.turn import TurnState
from nexus.tools.base import ToolError


@pytest.fixture
async def h(tmp_path, monkeypatch):
    harness = Harness(tmp_path, monkeypatch)
    yield harness
    await harness.close()


def _first_user_text(store, episode_id: str) -> str:
    users = [m for m in store.messages(episode_id) if m.message.role == "user"]
    assert users
    return users[0].message.parts[0].text


async def test_memory_file_is_read_into_the_first_message_and_never_the_prompt(h):
    path = h.home / "manager" / "memory.md"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("- Likes tea\n- Prefers metric units (2026-12-17, ses_old)\n", encoding="utf-8")
    h.open_stream()
    await h.start()
    await h.say("hello")
    episode = h.manager.current_episode()
    first = _first_user_text(h.store, episode.id)
    assert "<manager_memory>\n- Likes tea\n- Prefers metric units (2026-12-17, ses_old)\n</manager_memory>" in first
    assert first.index("<manager_memory>") < first.index("<nexus_state>")
    snapshot = h.store.snapshot(episode.id)
    assert "Likes tea" not in snapshot["system_prompt"] and "Likes tea" not in PROMPT
    assert "remember" in PROMPT and "memory" in PROMPT.lower()
    await h.say("second turn")
    second = [m for m in h.store.messages(episode.id) if m.message.role == "user"][1].message.parts[0].text
    assert "<manager_memory>" not in second


async def test_remember_and_forget_write_and_remove_dated_lines_with_the_episode(h):
    h.open_stream()
    await h.start()
    await h.say("hi")
    episode = h.manager.current_episode()
    turn = TurnState("mt_1", "typed", "I prefer metric units", index=1, episode_id=episode.id)
    h.manager.turn = turn
    result = await h.manager.tools.remember({"text": "Prefers metric units"})
    assert "Prefers metric units" in result
    path = memory.memory_path()
    assert path == h.home / "manager" / "memory.md"
    body = path.read_text(encoding="utf-8")
    assert re.search(rf"- Prefers metric units \(\d{{4}}-\d{{2}}-\d{{2}}, {re.escape(episode.id)}\)", body)
    body = "- Handwritten fact\n" + body
    path.write_text(body, encoding="utf-8")
    removed = await h.manager.tools.forget({"text": "metric"})
    assert "Prefers metric units" in removed
    left = path.read_text(encoding="utf-8")
    assert "Prefers metric units" not in left and "Handwritten fact" in left
    none = await h.manager.tools.forget({"match": "nothing matches this"})
    assert "No saved memory matched" in none


async def test_remember_needs_the_users_words(h):
    h.open_stream()
    await h.start()
    await h.say("hi")
    episode = h.manager.current_episode()
    h.manager.turn = TurnState("mt_2", "wake", "system note", index=2, episode_id=episode.id)
    with pytest.raises(ToolError, match="notification"):
        await h.manager.tools.remember({"text": "Prefers metric units"})
    assert not memory.memory_path().exists()


async def test_turn_within_the_hour_reuses_the_episode_and_after_the_sweep_rolls_over_with_recap_and_memory(h):
    h.open_stream()
    await h.start()
    await h.say("my favourite colour is blue")
    first = h.manager.current_episode()
    h.manager.clock = lambda: time.time() + 31 * 60
    await h.say("still here")
    assert h.manager.current_episode().id == first.id

    old_snapshot = h.store.snapshot(first.id)
    old_snapshot["tools"] = [name for name in old_snapshot["tools"] if name not in ("remember", "forget")]
    old_snapshot["tool_definitions"] = {name: old_snapshot["tool_definitions"][name] for name in old_snapshot["tools"]}
    h.store.set_snapshot(first.id, old_snapshot)
    path = h.home / "manager" / "memory.md"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("- Prefers metric units (2026-12-17, ses_old)\n", encoding="utf-8")

    h.store.update_session(first.id, title="Manager")
    with h.store.db:
        h.store.db.execute("update session set updated = ? where id = ?", (time.time() - 7200, first.id))
    assert h.rt.autoarchive.sweep() == [first.id]
    assert h.store.session(first.id).archived == 1

    await h.say("what did we talk about?")
    second = h.manager.current_episode()
    assert second.id != first.id and second.continued_from == first.id
    text = _first_user_text(h.store, second.id)
    assert "<manager_memory>\n- Prefers metric units (2026-12-17, ses_old)\n</manager_memory>" in text
    assert "<manager_recap>" in text and "my favourite colour is blue" in text
    assert text.index("<manager_memory>") < text.index("<manager_recap>") < text.index("<nexus_state>")
    assert h.store.snapshot(first.id) == old_snapshot
    new_snapshot = h.store.snapshot(second.id)
    assert {"remember", "forget"} <= set(new_snapshot["tools"])
    assert "remember" not in old_snapshot["tools"]
