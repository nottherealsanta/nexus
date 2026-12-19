"""Tightened Manager <-> voice context: shared memory, soul, history, compaction, transcript handoff and working."""
from __future__ import annotations

import asyncio
import json
import time

import httpx
import pytest
from manager_support import Harness

from nexus.manager import memory as memory_mod
from nexus.manager import soul as soul_mod
from nexus.manager import voice_context
from nexus.manager.live.cascade import CascadeVoice
from nexus.manager.live.cascade_brain import CascadeBrain, LlmConfig
from nexus.manager.live.cascade_prompt import SYSTEM_PROMPT
from nexus.manager.live.prompt import with_context, with_status
from nexus.manager.tools import definitions
from nexus.manager.turn import TurnState
from nexus.tools.base import ToolError


@pytest.fixture
async def h(tmp_path, monkeypatch):
    harness = Harness(tmp_path, monkeypatch, mode="cascade")
    yield harness
    await harness.close()


def _user_messages(store, episode_id):
    return [m.message.parts[0].text for m in store.messages(episode_id) if m.message.role == "user"]


def _sse(text: str) -> list[bytes]:
    return [f"data: {json.dumps({'choices': [{'delta': {'content': text}}]})}\n\n".encode(), b"data: [DONE]\n\n"]


class _CompactionServer:
    def __init__(self, *, summary: str | None = "EARLIER SUMMARY", fail_summary: bool = False) -> None:
        self.summary = summary
        self.fail_summary = fail_summary
        self.summary_requests: list[dict] = []
        self.prefetch_requests: list[dict] = []
        self.prefill_prompts: list[str] = []

    @staticmethod
    def _render(messages, tools=None):
        out = "TOOLS:" + json.dumps(tools or [], sort_keys=True) + "\n"
        for msg in messages:
            out += f"<|im_start|>{msg.get('role')}\n{msg.get('content') or ''}<|im_end|>\n"
        return out + "<|im_start|>assistant\n"

    def handler(self, request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content or b"{}")
        path = request.url.path
        if path.endswith("/apply-template"):
            return httpx.Response(200, json={"prompt": self._render(body.get("messages", []), body.get("tools"))})
        if path.endswith("/completion"):
            self.prefill_prompts.append(body.get("prompt", ""))
            return httpx.Response(200, json={"content": ""})
        if body.get("stream") is False:
            if "tools" in body:
                self.prefetch_requests.append(body)
                return httpx.Response(200, json={"choices": [{"message": {"content": ""}}]})
            self.summary_requests.append(body)
            if self.fail_summary:
                return httpx.Response(500, json={"error": "down"})
            return httpx.Response(200, json={"choices": [{"message": {"content": self.summary}}]})
        chunks = _sse("Ok.")
        return httpx.Response(200, stream=_Bytes(chunks), headers={"content-type": "text/event-stream"})

    def transport(self) -> httpx.MockTransport:
        return httpx.MockTransport(self.handler)


class _Bytes(httpx.AsyncByteStream):
    def __init__(self, chunks):
        self.chunks = chunks

    async def __aiter__(self):
        for chunk in self.chunks:
            yield chunk

    async def aclose(self):
        return None


def _long_initial(turns: int) -> list[dict[str, str]]:
    out = []
    for i in range(turns):
        out.append({"role": "user", "content": f"user turn {i} " + "x" * 800})
        out.append({"role": "assistant", "content": f"assistant turn {i} " + "y" * 800})
    return out


async def test_soul_default_created_and_injected_only_into_voice_not_manager(h):
    assert not soul_mod.soul_path().exists()
    h.open_stream()
    await h.start()
    await h.say("hello")
    episode = h.manager.current_episode()
    snapshot = h.store.snapshot(episode.id)
    assert "edit_soul" in snapshot["tools"] and "read_soul" in snapshot["tools"]
    assert "read_soul" in {d["name"] for d in definitions()}
    assert "edit_soul" in {d["name"] for d in definitions()}
    h.manager.live = None
    voice = CascadeVoice(h.manager, h.manager.call, speech=object(), transcribe=lambda _w: "")
    system = voice.brain._messages[0]["content"]
    assert "<soul>" in system and "sassy" in system
    assert "<user_memory>" not in system
    assert soul_mod.soul_path().exists()
    assert "sassy" not in snapshot["system_prompt"]
    assert "sassy" not in h.store.snapshot(episode.id)["system_prompt"]


async def test_memory_and_soul_injected_into_cascade_and_gpt_live_instructions(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    (tmp_path / "home" / "manager").mkdir(parents=True)
    memory_mod.write_memory("- Likes tea")
    soul_mod.write_soul("Warm and brief.")
    voice_context.append_event("old", "user", "old question", ts=time.time() - 3600)
    voice_context.save_summary("Old call summary.", call_id="old", ts=time.time() - 3600)

    h = Harness(tmp_path, monkeypatch, mode="cascade")
    try:
        h.open_stream()
        await h.start()
        voice = CascadeVoice(h.manager, h.manager.call, speech=object(), transcribe=lambda _w: "")
        system = voice.brain._messages[0]["content"]
        assert "<soul>\nWarm and brief.\n</soul>" in system
        assert "<user_memory>\n- Likes tea\n</user_memory>" in system
        assert "<previous_calls>" in system and "Old call summary." in system

        instructions = with_context(with_status("calm"), memory="- Likes tea", soul="Warm and brief.",
                                    previous_calls="<previous_calls>\nOld call summary.\n</previous_calls>")
        assert "<soul>\nWarm and brief.\n</soul>" in instructions
        assert "<user_memory>\n- Likes tea\n</user_memory>" in instructions
        assert "<previous_calls>\nOld call summary.\n</previous_calls>" in instructions
    finally:
        await h.close()


async def test_read_edit_soul_tools_audit_and_next_call(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    h = Harness(tmp_path, monkeypatch)
    try:
        h.open_stream()
        await h.start()
        await h.say("hi")
        episode = h.manager.current_episode()
        turn = TurnState("mt_1", "typed", "change your personality", index=1, episode_id=episode.id)
        h.manager.turn = turn
        current = await h.manager.tools.read_soul({})
        assert "sassy" in current
        result = await h.manager.tools.edit_soul({"text": "Fresh soul."})
        assert "from" in result and "to 11 characters" in result
        assert soul_mod.read_soul() == "Fresh soul."
        assert "Fresh soul." not in h.store.snapshot(episode.id)["system_prompt"]

        wake = TurnState("mt_2", "wake", "system note", index=2, episode_id=episode.id)
        h.manager.turn = wake
        with pytest.raises(ToolError, match="notification"):
            await h.manager.tools.edit_soul({"text": "Should not apply."})
        assert soul_mod.read_soul() == "Fresh soul."
    finally:
        await h.close()


async def test_soul_and_memory_api_get_put(h):
    response = await h.client.get("/api/manager/soul")
    assert response.status_code == 200
    assert "sassy" in response.json()["text"]
    response = await h.client.put("/api/manager/soul", json={"text": "Calm, kind and concise."})
    assert response.status_code == 200 and response.json()["text"] == "Calm, kind and concise."
    assert (await h.client.get("/api/manager/soul")).json()["text"] == "Calm, kind and concise."
    assert soul_mod.read_soul() == "Calm, kind and concise."

    assert (await h.client.get("/api/manager/memory")).json()["text"] == ""
    response = await h.client.put("/api/manager/memory", json={"text": "- Prefers metric units"})
    assert response.status_code == 200 and response.json()["text"] == "- Prefers metric units"
    assert (await h.client.get("/api/manager/memory")).json()["text"] == "- Prefers metric units"
    assert memory_mod.read_memory() == "- Prefers metric units"


async def test_history_is_bounded_and_resumes_recent_or_summarises_older(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path))
    now = time.time()
    voice_context.append_event("call_a", "user", "hello there", ts=now - 120)
    voice_context.append_event("call_a", "assistant", "hi back", ts=now - 119)
    voice_context.append_event("call_a", "delegation", "check weather", ts=now - 118)
    voice_context.append_event("call_a", "result", "It is sunny", ts=now - 110)
    resumed = voice_context.resume_messages(now=now, max_chars=10000)
    assert resumed[0] == {"role": "user", "content": "hello there"}
    assert resumed[1] == {"role": "assistant", "content": "hi back"}
    assert "It is sunny" in resumed[2]["content"]
    assert voice_context.resume_messages(now=now + 31 * 60) == []

    voice_context.save_summary("Talked about weather.", call_id="call_a", ts=now - 100)
    block = voice_context.previous_calls(now=now)
    assert "<previous_calls>" in block and "Talked about weather." in block
    assert "User: hello there" in block and "Assistant: hi back" in block

    for i in range(2005):
        voice_context.append_event("bulk", "user", f"line {i}", ts=now)
    assert len(voice_context.read_history()) == voice_context.HISTORY_LIMIT


async def test_previous_calls_drops_trailing_unanswered_and_older_than_24h(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "recent"))
    now = time.time()
    voice_context.append_event("old", "user", "ancient question", ts=now - 25 * 3600)
    voice_context.append_event("old", "assistant", "ancient answer", ts=now - 25 * 3600 + 1)
    voice_context.append_event("c", "user", "real question", ts=now - 120)
    voice_context.append_event("c", "assistant", "real answer", ts=now - 119)
    voice_context.append_event("c", "user", "trailing question", ts=now - 60)
    block = voice_context.previous_calls(now=now)
    assert "real question" in block and "real answer" in block
    assert "trailing question" not in block
    assert "ancient" not in block
    voice_context.save_summary("stale summary", ts=now - 25 * 3600)
    assert "stale summary" not in voice_context.previous_calls(now=now)

    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "old"))
    voice_context.append_event("o", "user", "very old", ts=now - 25 * 3600)
    assert voice_context.previous_calls(now=now) == ""


async def test_cascade_voice_resumes_previous_call_within_30_minutes(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    now = time.time()
    voice_context.append_event("prev", "user", "remember the blue door", ts=now - 60)
    voice_context.append_event("prev", "assistant", "Noted, the blue door.", ts=now - 59)
    h = Harness(tmp_path, monkeypatch, mode="cascade")
    try:
        h.open_stream()
        await h.start()
        voice = CascadeVoice(h.manager, h.manager.call, speech=object(), transcribe=lambda _w: "")
        contents = [m["content"] for m in voice.brain._messages[1:]]
        assert "remember the blue door" in contents and "Noted, the blue door." in contents
        assert "<previous_calls>" not in voice.brain._messages[0]["content"]
    finally:
        await h.close()


async def test_transcript_handoff_block_and_carry_after_call_end(tmp_path, monkeypatch):
    h = Harness(tmp_path, monkeypatch)
    try:
        h.open_stream()
        await h.start()
        call = h.manager.call
        h.manager.record_voice(call, "user", "Good morning")
        h.manager.record_voice(call, "assistant", "Morning! What do you need?")
        h.manager.record_voice(call, "user", "what is the weather")
        h.manager.live_utterance(call, "what is the weather", delegation_id="d1")
        assert h.manager.status()["working"] is True
        await h.settle()
        assert h.manager.status()["working"] is False
        states = [e for e in h.events if e["type"] == "manager.state"]
        assert any(e["data"].get("working") is True for e in states)
        episode = h.manager.current_episode()
        first = _user_messages(h.store, episode.id)[-1]
        assert first.index("<voice_transcript>") < first.index("<user_said")
        assert "User: Good morning" in first and "Assistant: Morning! What do you need?" in first
        assert "User: what is the weather" in first

        h.manager.record_voice(call, "user", "a thought after the handoff")
        await h.manager.stop(h.stream.stream_id)
        await h.start()
        await h.say("next typed message")
        second = _user_messages(h.store, episode.id)[-1]
        assert "<voice_transcript>" in second and "User: a thought after the handoff" in second
        assert "Good morning" not in second
    finally:
        await h.close()


async def test_transcript_block_is_capped_and_says_when_clipped():
    block = voice_context.transcript_block([("user", "a" * 5000)])
    assert block.startswith("<voice_transcript>")
    assert "transcript clipped to the last 4000 characters" in block
    assert len(block.split("\n", 1)[1].rsplit("\n", 2)[0]) <= 4100


async def test_compaction_summarises_oldest_and_rewarms_prefix():
    server = _CompactionServer(summary="EARLIER SUMMARY")
    summaries: list[str] = []
    brain = CascadeBrain(
        config=LlmConfig(), delegate=lambda _i, _t: None, transport=server.transport(),
        system_prompt=SYSTEM_PROMPT, context_tokens=1024, initial_messages=_long_initial(4),
        on_summary=summaries.append)
    items = [item async for item in brain.reply("latest question")]
    assert any(getattr(item, "text", "") == "Ok." for item in items)
    assert server.summary_requests, "summary called"
    summary_body = server.summary_requests[0]
    assert "reasoning_effort" not in summary_body
    assert summary_body["temperature"] == 0.7 and summary_body["top_p"] == 0.8
    assert summary_body["enable_thinking"] is False
    assert "chat_template_kwargs" not in summary_body and "cache_prompt" not in summary_body
    assert summaries == ["EARLIER SUMMARY"]
    assert "<conversation_summary>\nEARLIER SUMMARY\n</conversation_summary>" in brain._messages[1]["content"]
    # oldest two turns were summarised, the recent two kept
    contents = [m.get("content", "") for m in brain._messages]
    assert not any("user turn 0" in c for c in contents)
    assert any("user turn 2" in c for c in contents) and any("user turn 3" in c for c in contents)
    await asyncio.sleep(0.05)
    assert server.prefill_prompts == []
    assert any("EARLIER SUMMARY" in json.dumps(body["messages"]) for body in server.prefetch_requests)


async def test_compaction_falls_back_to_dropping_when_summary_fails():
    server = _CompactionServer(fail_summary=True)
    summaries: list[str] = []
    brain = CascadeBrain(
        config=LlmConfig(), delegate=lambda _i, _t: None, transport=server.transport(),
        system_prompt=SYSTEM_PROMPT, context_tokens=1024, initial_messages=_long_initial(5),
        on_summary=summaries.append)
    await collect(brain.reply("latest question"))
    assert server.summary_requests
    assert summaries == []
    contents = [m.get("content", "") for m in brain._messages]
    assert not any("<conversation_summary>" in c for c in contents)
    assert not any("user turn 0" in c for c in contents)
    assert any("latest question" in c for c in contents)


async def test_compaction_does_not_run_while_streaming():
    server = _CompactionServer()
    brain = CascadeBrain(
        config=LlmConfig(), delegate=lambda _i, _t: None, transport=server.transport(),
        system_prompt=SYSTEM_PROMPT, context_tokens=1024, initial_messages=_long_initial(4))
    before = list(brain._messages)
    brain._stream_active = True
    await brain._maybe_compact()
    assert brain._messages == before and not server.summary_requests


async def collect(agen):
    return [item async for item in agen]
