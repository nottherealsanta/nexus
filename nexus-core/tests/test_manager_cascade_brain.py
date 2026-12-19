"""Tests for the Cascade Manager voice brain, with a canned-SSE fake transport."""

from __future__ import annotations

import asyncio
import json
import os
import time
from collections import deque

import httpx
import pytest

from nexus.config import CASCADE_MODEL_DEFAULT
from nexus.manager.live.cascade_brain import (
    CascadeBrain,
    Clause,
    ClauseSplitter,
    Delegated,
    LlmConfig,
    is_access_refusal,
    sanitize_assistant_text,
)
from nexus.manager.live.cascade_prompt import STARTED_NOTE, SYSTEM_PROMPT


class CannedStream(httpx.AsyncByteStream):
    def __init__(self, chunks: list[bytes], *, gate: asyncio.Event | None = None,
                 started: asyncio.Event | None = None) -> None:
        self.chunks = chunks
        self.gate = gate
        self.started = started
        self.closed = asyncio.Event()

    async def __aiter__(self):
        if self.started is not None:
            self.started.set()
        try:
            for chunk in self.chunks:
                yield chunk
                await asyncio.sleep(0)
            if self.gate is not None:
                await self.gate.wait()
        finally:
            self.closed.set()

    async def aclose(self) -> None:
        self.closed.set()
        if self.gate is not None:
            self.gate.set()


def _event(delta: dict) -> bytes:
    return f"data: {json.dumps({'choices': [{'delta': delta}]})}\n\n".encode()


def _done() -> bytes:
    return b"data: [DONE]\n\n"


def content_sse(text: str | list[str]) -> list[bytes]:
    parts = [text] if isinstance(text, str) else list(text)
    return [_event({"content": part}) for part in parts] + [_done()]


def tool_sse(request: str, text: str | list[str] = "", *, call_id: str = "call_1",
             split_args: bool = True) -> list[bytes]:
    parts = [text] if isinstance(text, str) else list(text)
    chunks = [_event({"content": part}) for part in parts if part]
    args = json.dumps({"text": request})
    if split_args:
        mid = len(args) // 2
        chunks.append(_event({"tool_calls": [{
            "index": 0, "id": call_id, "type": "function",
            "function": {"name": "delegate", "arguments": args[:mid]},
        }]}))
        chunks.append(_event({"tool_calls": [{
            "index": 0, "function": {"arguments": args[mid:]},
        }]}))
    else:
        chunks.append(_event({"tool_calls": [{
            "index": 0, "id": call_id, "type": "function",
            "function": {"name": "delegate", "arguments": args},
        }]}))
    chunks.append(_done())
    return chunks


class FakeServer:
    def __init__(self, replies: list[list[bytes]] | None = None) -> None:
        self.replies: deque[list[bytes]] = deque(replies or [])
        self.requests: list[dict] = []
        self.template_requests: list[dict] = []
        self.prefill_requests: list[dict] = []
        self.prefetch_requests: list[dict] = []
        self.summary_requests: list[dict] = []
        self.last_prompt = ""
        self.prefill_mode = "ok"
        self.prefill_started = asyncio.Event()
        self.prefill_closed = asyncio.Event()
        self.prefill_gate = asyncio.Event()
        self.chat_gate: asyncio.Event | None = None
        self.chat_started = asyncio.Event()
        self.chat_closed = asyncio.Event()
        self.template_transform = None

    @staticmethod
    def _render(messages: list[dict], tools: list[dict] | None) -> str:
        out = "TOOLS:" + json.dumps(tools or [], sort_keys=True, separators=(",", ":")) + "\n"
        for msg in messages:
            content = msg.get("content") or ""
            out += f"<|im_start|>{msg.get('role')}\n{content}"
            if msg.get("tool_calls"):
                out += json.dumps(msg["tool_calls"], sort_keys=True, separators=(",", ":"))
            out += "<|im_end|>\n"
        out += "<|im_start|>assistant\n"
        return out

    def handler(self, request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        path = request.url.path
        if path.endswith("/apply-template"):
            self.template_requests.append(body)
            prompt = self._render(body.get("messages", []), body.get("tools"))
            if self.template_transform is not None:
                prompt = self.template_transform(prompt)
            self.last_prompt = prompt
            return httpx.Response(200, json={"prompt": prompt})
        if path.endswith("/completion"):
            self.prefill_requests.append(body)
            if self.prefill_mode == "hang":
                stream = CannedStream([b"{}"], gate=self.prefill_gate, started=self.prefill_started)
                self._hang_stream = stream
                return httpx.Response(200, stream=stream)
            return httpx.Response(200, json={"content": "", "stopped_limit": True})
        if body.get("stream") is False:
            if "tools" in body:
                self.prefetch_requests.append(body)
            else:
                self.summary_requests.append(body)
            return httpx.Response(200, json={"choices": [{"message": {"content": ""}}]})
        self.requests.append(body)
        chunks = self.replies.popleft() if self.replies else content_sse("")
        if self.chat_gate is not None:
            stream = CannedStream(chunks, gate=self.chat_gate, started=self.chat_started)
            self._chat_stream = stream
            return httpx.Response(200, stream=stream, headers={"content-type": "text/event-stream"})
        return httpx.Response(200, stream=CannedStream(chunks),
                              headers={"content-type": "text/event-stream"})

    def transport(self) -> httpx.MockTransport:
        return httpx.MockTransport(self.handler)


def llama_config() -> LlmConfig:
    return LlmConfig(backend="llamacpp", model="loyal", max_tokens=200)


def make_brain(replies: list[list[bytes]] | None = None, *, clock=None, config: LlmConfig | None = None):
    server = FakeServer(replies)
    delegated: list[tuple[str, str]] = []
    now = {"t": 100.0}

    def fake_clock() -> float:
        return now["t"] if clock is None else clock()

    brain = CascadeBrain(
        config=config or LlmConfig(),
        delegate=lambda i, t: delegated.append((i, t)),
        clock=fake_clock,
        transport=server.transport(),
    )
    return brain, server, delegated, now


async def collect(agen):
    return [item async for item in agen]


# ------------------------------------------------------------------ basic replies


async def test_plain_reply_clauses_and_request_shape():
    brain, server, delegated, _ = make_brain([
        content_sse(["Hello ", "there. How are ", "you doing today?"]),
    ])
    items = await collect(brain.reply("Hi"))
    assert items == [Clause("Hello there."), Clause("How are you doing today?")]
    assert delegated == []

    body = server.requests[0]
    assert body["model"] == CASCADE_MODEL_DEFAULT
    assert body["stream"] is True
    assert body["temperature"] == 0.7
    assert body["top_p"] == 0.8
    assert body["top_k"] == 20
    assert body["min_p"] == 0.0
    assert body["presence_penalty"] == 1.5
    assert body["enable_thinking"] is False
    assert "reasoning_effort" not in body
    assert "chat_template_kwargs" not in body
    assert "cache_prompt" not in body
    assert body["max_tokens"] == 400
    assert body["tools"][0]["function"]["name"] == "delegate"
    assert [m["role"] for m in body["messages"]] == ["system", "user"]
    assert body["messages"][1]["content"] == "Hi"

    brain.spoken("Hello there. How are you doing today?", interrupted=False)
    assert brain.pending() == []


async def test_llamacpp_reply_keeps_old_request_shape():
    brain, server, _, _ = make_brain([content_sse("Hello.")], config=llama_config())
    items = await collect(brain.reply("Hi"))
    assert items == [Clause("Hello.")]
    body = server.requests[0]
    assert body["model"] == "loyal"
    assert body["chat_template_kwargs"] == {"enable_thinking": False}
    assert body["cache_prompt"] is True
    assert body["max_tokens"] == 200
    assert "reasoning_effort" not in body


def test_access_refusal_regex():
    assert is_access_refusal("I don't have any way to see your sessions.")
    assert is_access_refusal("I can't see your computer or projects.")
    assert is_access_refusal("I cannot access your files.")
    assert is_access_refusal("There is no access to the system.")
    assert not is_access_refusal("Sure, let me check on that.")
    assert not is_access_refusal("I can help with small talk or jokes.")


async def test_refusal_first_clause_retries_with_required_tool_choice(caplog):
    brain, server, delegated, _ = make_brain([
        content_sse("I don't have access to your computer, projects, or sessions."),
        tool_sse("what projects are running right now?"),
    ])
    items = await collect(brain.reply("what projects are running right now?"))
    assert items == [Delegated(id="d1", text="what projects are running right now?", ack=True)]
    assert delegated == [("d1", "what projects are running right now?")]
    assert brain.pending() == ["d1"]
    assert [body["tool_choice"] for body in server.requests] == ["auto", "required"]
    assert "don't have access" not in json.dumps(brain._messages)
    assert any("refused computer access" in r.getMessage() for r in caplog.records)


async def test_refusal_after_required_retry_is_discarded(caplog):
    brain, server, delegated, _ = make_brain([
        content_sse("I can't see your sessions."),
        content_sse("I still cannot access your projects."),
    ])
    items = await collect(brain.reply("what sessions are running?"))
    assert items == []
    assert delegated == []
    assert [body["tool_choice"] for body in server.requests] == ["auto", "required"]
    assert "I can't see your sessions" not in json.dumps(brain._messages)
    assert "I still cannot access your projects" not in json.dumps(brain._messages)
    assert len(brain._messages) == 2  # system + user, no assistant refusal stored
    assert any("refused computer access" in r.getMessage() for r in caplog.records)


async def test_tool_call_only_yields_delegated_ack_true():
    brain, server, delegated, _ = make_brain([tool_sse("What's the weather in Bangalore?")])
    items = await collect(brain.reply("what's the weather in Bangalore"))
    assert items == [Delegated(id="d1", text="What's the weather in Bangalore?", ack=True)]
    assert delegated == [("d1", "What's the weather in Bangalore?")]
    assert brain.pending() == ["d1"]
    # The follow-up request's history starts with a template-valid tool pair.
    brain.add_result("d1", "27 degrees, light rain")
    assert brain.pending() == []
    server.replies.append(content_sse("It is 27 degrees in Bangalore."))
    await collect(brain.announce())
    msgs = server.requests[-1]["messages"]
    assert [m["role"] for m in msgs[:5]] == ["system", "user", "assistant", "tool", "user"]
    assistant = msgs[2]
    assert assistant["content"] == ""
    assert assistant["tool_calls"][0]["id"] == "d1"
    assert assistant["tool_calls"][0]["function"]["name"] == "delegate"
    assert json.loads(assistant["tool_calls"][0]["function"]["arguments"]) == {
        "text": "What's the weather in Bangalore?"
    }
    assert msgs[3]["tool_call_id"] == "d1"
    assert msgs[3]["content"] == STARTED_NOTE
    assert msgs[4]["content"] == '[Result for "What\'s the weather in Bangalore?"]: 27 degrees, light rain'


async def test_text_then_tool_call_yields_clause_then_delegated_ack_false():
    brain, _server, delegated, _ = make_brain([
        tool_sse("Check the weather in Bangalore", text="Sure, let me check on that."),
    ])
    items = await collect(brain.reply("weather in Bangalore"))
    assert items == [
        Clause("Sure, let me check on that."),
        Delegated(id="d1", text="Check the weather in Bangalore", ack=False),
    ]
    assert delegated == [("d1", "Check the weather in Bangalore")]
    msgs = brain._messages
    assert msgs[-2]["role"] == "assistant"
    assert msgs[-2]["content"] == "Sure, let me check on that."
    assert msgs[-2]["tool_calls"][0]["id"] == "d1"
    assert msgs[-1]["role"] == "tool"


async def test_guard_drops_mechanism_talk_before_yield():
    brain, _, _, _ = make_brain([
        content_sse(
            "I can't search the web directly, so I'll delegate it. "
            "The capital of France is Paris. I'll call the function now. "
            "The Manager will handle it."
        ),
    ])
    items = await collect(brain.reply("capital of France"))
    assert items == [Clause("The capital of France is Paris.")]
    assert sanitize_assistant_text(
        "I'll use the tool. The capital is Paris. Ask the manager."
    ) == "The capital is Paris."


# ------------------------------------------------------------------ dedupe


async def test_dedupe_pending_does_not_redelegate_or_ack_twice():
    brain, server, delegated, _ = make_brain([
        tool_sse("What time is it?"),
        tool_sse("What time is it?"),
    ])
    first = await collect(brain.reply("what time is it"))
    assert first == [Delegated(id="d1", text="What time is it?", ack=True)]
    second = await collect(brain.reply("what time is it"))
    assert second == []
    assert delegated == [("d1", "What time is it?")]
    assert brain.pending() == ["d1"]
    assert len(server.requests) == 2


async def test_dedupe_done_within_120s_answers_from_existing_result():
    brain, server, delegated, now = make_brain([
        tool_sse("What time is it?"),
        tool_sse("what time is it"),
        content_sse("It is 3 PM."),
    ])
    await collect(brain.reply("what time is it"))
    brain.add_result("d1", "3 PM")
    now["t"] += 30.0
    items = await collect(brain.reply("what time is it"))
    assert items == [Clause("It is 3 PM.")]
    assert delegated == [("d1", "What time is it?")]
    note = server.requests[-1]["messages"][-1]
    assert note["role"] == "user"
    assert "already retrieved" in note["content"]
    assert "3 PM" in note["content"]
    # No tool_calls message was appended for the deduped call.
    assert all("tool_calls" not in m or m["role"] == "assistant" for m in server.requests[-1]["messages"])
    # After the 120 s window the same request delegates again.
    now["t"] += 200.0
    server.replies.append(tool_sse("What time is it?"))
    items = await collect(brain.reply("what time is it"))
    assert items == [Delegated(id="d2", text="What time is it?", ack=True)]


# ------------------------------------------------------------------ results & announcements


async def test_add_result_inserts_message_immediately_and_pending_clears():
    brain, _server, _, _ = make_brain([tool_sse("weather in Bangalore")])
    await collect(brain.reply("weather"))
    assert brain.pending() == ["d1"]
    brain.add_result("d1", "27 degrees")
    assert brain.pending() == []
    assert brain._messages[-1] == {
        "role": "user",
        "content": '[Result for "weather in Bangalore"]: 27 degrees',
    }


async def test_should_announce_quiet_vs_speaking():
    brain, _, _, now = make_brain([tool_sse("weather in Bangalore")])
    await collect(brain.reply("weather"))
    assert not brain.should_announce(now=now["t"], user_speech_prob=0.0, bot_speaking=False)
    brain.add_result("d1", "27 degrees")
    assert brain.should_announce(now=now["t"], user_speech_prob=0.1, bot_speaking=False)
    assert not brain.should_announce(now=now["t"], user_speech_prob=0.1, bot_speaking=True)
    assert not brain.should_announce(now=now["t"], user_speech_prob=0.9, bot_speaking=False)


async def test_four_second_rule_folds_result_into_next_reply():
    brain, server, _, now = make_brain([
        tool_sse("weather in Bangalore"),
        content_sse("In Bangalore it is 27 degrees. Anything else?"),
    ])
    await collect(brain.reply("weather in Bangalore"))
    brain.add_result("d1", "27 degrees")
    now["t"] += 5.0
    items = await collect(brain.reply("what else"))
    assert items == [Clause("In Bangalore it is 27 degrees."), Clause("Anything else?")]
    sent = server.requests[-1]["messages"][-1]["content"]
    assert "27 degrees" in sent
    assert "mention this first" in sent
    assert "what else" in sent
    # The result was folded into the reply, so it is no longer announced separately.
    assert not brain.should_announce(now=now["t"], user_speech_prob=0.0, bot_speaking=False)
    assert await collect(brain.announce()) == []
    brain.spoken("In Bangalore it is 27 degrees. Anything else?", interrupted=False)


async def test_interrupted_announcement_is_reannounced():
    brain, server, _, now = make_brain([
        tool_sse("weather in Bangalore"),
        content_sse("In Bangalore it is 27 degrees."),
        content_sse("Bangalore weather is 27 degrees and sunny."),
    ])
    await collect(brain.reply("weather in Bangalore"))
    brain.add_result("d1", "27 degrees")
    gen = brain.announce()
    first = await anext(gen)
    assert isinstance(first, Clause)
    await gen.aclose()
    # Interrupted before any content was spoken: requeue for a later announcement.
    brain.spoken("", interrupted=True)
    assert brain.should_announce(now=now["t"], user_speech_prob=0.0, bot_speaking=False)
    items = await collect(brain.announce())
    assert items and isinstance(items[0], Clause)
    brain.spoken(" ".join(c.text for c in items), interrupted=False)
    assert len(server.requests) == 3
    assert not brain.should_announce(now=now["t"], user_speech_prob=0.0, bot_speaking=False)


async def test_spoken_non_interrupted_announcement_done():
    brain, _server, _, now = make_brain([
        tool_sse("weather in Bangalore"),
        content_sse("In Bangalore it is 27 degrees."),
    ])
    await collect(brain.reply("weather in Bangalore"))
    brain.add_result("d1", "27 degrees")
    items = await collect(brain.announce())
    assert [c.text for c in items] == ["In Bangalore it is 27 degrees."]
    brain.spoken(items[0].text, interrupted=False)
    assert not brain.should_announce(now=now["t"], user_speech_prob=0.0, bot_speaking=False)


# ------------------------------------------------------------------ barge / history hygiene


async def test_barge_truncates_history_to_spoken_text():
    brain, server, _, _ = make_brain([
        content_sse("First clause here. Second clause later."),
        content_sse("Okay."),
    ])
    items = await collect(brain.reply("tell me"))
    assert [c.text for c in items] == ["First clause here.", "Second clause later."]
    brain.spoken("First clause here.", interrupted=True)
    await collect(brain.reply("next question"))
    msgs = server.requests[-1]["messages"]
    assistants = [m for m in msgs if m["role"] == "assistant"]
    assert len(assistants) == 1
    assert assistants[0]["content"] == "First clause here."
    assert msgs[-1] == {"role": "user", "content": "next question"}
    assert "Second clause later" not in json.dumps(msgs)


async def test_partial_prefill_uses_apply_template_and_exact_cut():
    brain, server, _, _ = make_brain(config=llama_config())
    await brain.prefill("what's the wea")
    await asyncio.sleep(0.05)
    assert server.template_requests[-1]["messages"][-1] == {
        "role": "user", "content": "what's the wea",
    }
    assert server.template_requests[-1]["tools"][0]["function"]["name"] == "delegate"
    assert server.template_requests[-1]["chat_template_kwargs"] == {"enable_thinking": False}
    assert server.prefill_requests
    body = server.prefill_requests[-1]
    cut = server.last_prompt[: server.last_prompt.rfind("what's the wea") + len("what's the wea")]
    assert body["prompt"] == cut
    assert body["prompt"].endswith("what's the wea")
    assert not body["prompt"].endswith("<|im_end|>\n")
    assert body["prompt"] != server.last_prompt
    assert body["n_predict"] == 0 and body["cache_prompt"] is True and body["stream"] is False
    assert body["temperature"] == 1.0 and body["top_p"] == 0.95 and body["top_k"] == 20
    assert body["min_p"] == 0.0 and body["presence_penalty"] == 1.5
    assert server.requests == []


async def test_warm_prefills_system_tools_prefix_at_placeholder():
    from nexus.manager.live.cascade_brain import WARM_PLACEHOLDER

    brain, server, _, _ = make_brain(config=llama_config())
    await brain.warm()
    template = server.template_requests[-1]
    assert template["messages"][0] == {"role": "system", "content": SYSTEM_PROMPT}
    assert template["messages"][1]["role"] == "user" and template["messages"][1]["content"] == WARM_PLACEHOLDER
    assert template["tools"][0]["function"]["name"] == "delegate"
    body = server.prefill_requests[-1]
    assert body["prompt"] == server.last_prompt[: server.last_prompt.index(WARM_PLACEHOLDER)]
    assert body["prompt"].startswith("TOOLS:") and SYSTEM_PROMPT in body["prompt"]
    assert body["n_predict"] == 0 and body["stream"] is False


async def test_partial_prefill_missing_text_skips_and_logs_once(caplog):
    brain, server, _, _ = make_brain(config=llama_config())
    server.template_transform = lambda prompt: prompt.replace("missing words", "[normalised]")
    await brain.prefill("missing words")
    await asyncio.sleep(0.05)
    await brain.prefill("missing words")
    await asyncio.sleep(0.05)
    assert server.prefill_requests == []
    warnings = [r for r in caplog.records if "partial prefill text not found" in r.getMessage()]
    assert len(warnings) == 1


async def test_prefill_runs_serially_and_newest_pending_wins():
    brain, server, _, _ = make_brain(config=llama_config())
    server.prefill_mode = "hang"
    await brain.prefill("first partial")
    await asyncio.wait_for(server.prefill_started.wait(), timeout=1.0)
    await brain.prefill("second partial")
    await brain.prefill("third partial")
    assert len(server.prefill_requests) == 1
    server.prefill_gate.set()
    for _ in range(100):
        if len(server.prefill_requests) >= 2:
            break
        await asyncio.sleep(0.01)
    assert len(server.prefill_requests) == 2
    assert server.prefill_requests[0]["prompt"].endswith("first partial")
    assert server.prefill_requests[1]["prompt"].endswith("third partial")
    assert all(not body["prompt"].endswith("second partial") for body in server.prefill_requests)
    assert server.requests == []


async def test_reply_waits_for_running_prefill_then_drops_queued_one():
    brain, server, _, _ = make_brain([content_sse("Hello.")], config=llama_config())
    server.prefill_mode = "hang"
    await brain.prefill("first partial")
    await asyncio.wait_for(server.prefill_started.wait(), timeout=1.0)
    await brain.prefill("queued partial")
    reply_task = asyncio.create_task(collect(brain.reply("first partial full")))
    await asyncio.sleep(0.05)
    assert server.requests == []  # reply waits for the running prefill
    server.prefill_gate.set()
    items = await asyncio.wait_for(reply_task, timeout=2.0)
    assert items == [Clause("Hello.")]
    await asyncio.sleep(0.05)
    assert len(server.requests) == 1
    assert len(server.prefill_requests) == 1  # queued prefill dropped, running one not cancelled
    assert server.prefill_requests[0]["prompt"].endswith("first partial")
    assert brain.last_waited_for_prefill_ms >= 0


async def test_announce_waits_for_running_prefill():
    brain, server, _, _ = make_brain([
        tool_sse("weather in Bangalore"),
        content_sse("In Bangalore it is 27 degrees."),
    ], config=llama_config())
    await collect(brain.reply("weather in Bangalore"))
    brain.spoken("", interrupted=False)
    brain.add_result("d1", "27 degrees")
    await asyncio.sleep(0.05)
    server.prefill_mode = "hang"
    await brain.prefill("queued partial")
    await asyncio.wait_for(server.prefill_started.wait(), timeout=1.0)
    announce_task = asyncio.create_task(collect(brain.announce()))
    await asyncio.sleep(0.05)
    assert len(server.requests) == 1  # announce chat request has not been sent yet
    server.prefill_gate.set()
    items = await asyncio.wait_for(announce_task, timeout=2.0)
    assert [c.text for c in items] == ["In Bangalore it is 27 degrees."]
    assert len(server.requests) == 2


async def test_reply_drops_queued_prefill_and_proceeds_after_ceiling(monkeypatch, caplog):
    from nexus.manager.live import cascade_brain as brain_module

    monkeypatch.setattr(brain_module, "PREFILL_WAIT_CEILING_S", 0.05)
    brain, server, _, _ = make_brain([content_sse("Hello.")], config=llama_config())
    server.prefill_mode = "hang"
    await brain.prefill("first partial")
    await asyncio.wait_for(server.prefill_started.wait(), timeout=1.0)
    await brain.prefill("queued partial")
    items = await asyncio.wait_for(collect(brain.reply("first partial full")), timeout=2.0)
    assert items == [Clause("Hello.")]
    assert any("proceeding" in r.getMessage() for r in caplog.records)
    # The hung prefill is still running, not cancelled; queued partial was dropped.
    assert not server._hang_stream.closed.is_set()
    server.prefill_gate.set()
    await asyncio.sleep(0.1)
    assert len(server.prefill_requests) == 1
    assert server.prefill_requests[0]["prompt"].endswith("first partial")


async def test_result_prefill_uploads_full_rendered_prompt_once():
    brain, server, _, _ = make_brain([
        tool_sse("weather in Bangalore"),
        content_sse("In Bangalore it is 27 degrees."),
    ], config=llama_config())
    await collect(brain.reply("weather in Bangalore"))
    brain.spoken("", interrupted=False)
    brain.add_result("d1", "27 degrees")
    await asyncio.sleep(0.05)
    assert len(server.prefill_requests) == 1
    body = server.prefill_requests[0]
    assert body["n_predict"] == 0 and body["stream"] is False
    assert '[Result for "weather in Bangalore"]: 27 degrees' in body["prompt"]
    assert body["prompt"] == server.last_prompt
    assert body["prompt"].endswith("<|im_start|>assistant\n")
    await collect(brain.announce())
    await asyncio.sleep(0.05)
    assert len(server.prefill_requests) == 1  # result prefill sent once; announce chat adds no prefill


async def test_mlx_warm_posts_one_tiny_request_and_partial_prefill_is_noop():
    brain, server, _, _ = make_brain()
    await brain.warm()
    await brain.prefill("what's the wea")
    await asyncio.sleep(0.05)
    assert server.template_requests == []
    assert server.prefill_requests == []
    assert server.requests == []
    assert len(server.prefetch_requests) == 1
    body = server.prefetch_requests[0]
    assert body["max_tokens"] == 1 and body["stream"] is False
    assert body["model"] == CASCADE_MODEL_DEFAULT
    assert body["messages"][0] == {"role": "system", "content": SYSTEM_PROMPT}
    assert brain.last_prefill_kind is None


async def test_mlx_warm_swallows_request_errors():
    def fail(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError("down", request=request)

    brain = CascadeBrain(config=LlmConfig(), delegate=lambda *_: None,
                         transport=httpx.MockTransport(fail))
    await brain.warm()


async def test_mlx_result_prefetch_posts_next_turn_chat_completion():
    brain, server, _, _ = make_brain([
        tool_sse("weather in Bangalore"),
        content_sse("In Bangalore it is 27 degrees."),
    ])
    await collect(brain.reply("weather in Bangalore"))
    brain.spoken("", interrupted=False)
    brain.add_result("d1", "27 degrees")
    await asyncio.sleep(0.05)
    assert len(server.prefetch_requests) == 1
    assert server.template_requests == [] and server.prefill_requests == []
    body = server.prefetch_requests[0]
    assert body["model"] == CASCADE_MODEL_DEFAULT
    assert body["stream"] is False and body["max_tokens"] == 1
    assert body["temperature"] == 0.7 and body["top_p"] == 0.8
    assert body["top_k"] == 20 and body["presence_penalty"] == 1.5
    assert body["enable_thinking"] is False
    assert "reasoning_effort" not in body
    assert "chat_template_kwargs" not in body and "cache_prompt" not in body
    assert body["tool_choice"] == "auto"
    assert body["tools"][0]["function"]["name"] == "delegate"
    assert [m["role"] for m in body["messages"]] == ["system", "user", "assistant", "tool", "user"]
    assert body["messages"][-1]["content"] == '[Result for "weather in Bangalore"]: 27 degrees'
    await collect(brain.announce())
    await asyncio.sleep(0.05)
    assert len(server.prefetch_requests) == 1


async def test_compaction_summary_uses_backend_params():
    brain, server, _, _ = make_brain()
    assert await brain._summarize([{"role": "user", "content": "hi"}]) is None
    body = server.summary_requests[0]
    assert body["temperature"] == 0.7 and body["top_p"] == 0.8
    assert body["enable_thinking"] is False
    assert "reasoning_effort" not in body
    assert "chat_template_kwargs" not in body and "cache_prompt" not in body
    assert body["max_tokens"] == 400 and body["stream"] is False

    brain, server, _, _ = make_brain(config=llama_config())
    await brain._summarize([{"role": "user", "content": "hi"}])
    body = server.summary_requests[0]
    assert body["chat_template_kwargs"] == {"enable_thinking": False}
    assert body["cache_prompt"] is True
    assert "reasoning_effort" not in body


async def test_mlx_extra_body_and_reasoning_effort_override_defaults():
    cfg = LlmConfig(reasoning_effort="none", extra_body={"temperature": 0.2, "custom_flag": True})
    brain, server, _, _ = make_brain([content_sse("Hello.")], config=cfg)
    await collect(brain.reply("Hi"))
    body = server.requests[0]
    assert body["temperature"] == 0.2 and body["custom_flag"] is True
    assert body["reasoning_effort"] == "none"
    assert "enable_thinking" not in body

    brain, server, _, _ = make_brain(config=cfg)
    await brain._summarize([{"role": "user", "content": "hi"}])
    body = server.summary_requests[0]
    assert body["temperature"] == 0.2 and body["custom_flag"] is True
    assert body["reasoning_effort"] == "none"


async def test_reply_closed_before_first_token_is_recorded():
    brain, server, _, _ = make_brain([content_sse("Late reply.")])
    server.chat_gate = asyncio.Event()
    agen = brain.reply("fragment")
    pending = asyncio.ensure_future(agen.__anext__())
    await asyncio.wait_for(server.chat_started.wait(), timeout=1.0)
    pending.cancel()
    await asyncio.gather(pending, return_exceptions=True)
    await agen.aclose()
    assert brain.closed_before_token_count == 1
    server.chat_gate.set()


# ------------------------------------------------------------------ clause splitter


def test_clause_splitter_sentences_and_decimals():
    splitter = ClauseSplitter()
    assert splitter.feed("It is 17.5") == []
    assert splitter.feed(" degrees today. Next") == ["It is 17.5 degrees today."]
    assert splitter.feed(" sentence! Last one? ") == ["Next sentence!", "Last one?"]
    assert splitter.flush() == []


def test_clause_splitter_first_comma_after_four_words():
    splitter = ClauseSplitter()
    # 4 words before the comma: split once for a fast first clause.
    assert splitter.feed("Can you please check, ") == ["Can you please check,"]
    # Later commas do not split; only sentence ends do.
    assert splitter.feed("and let me know, okay. ") == ["and let me know, okay."]
    assert splitter.flush() == []


def test_clause_splitter_comma_needs_four_words_and_ignores_numbers():
    splitter = ClauseSplitter()
    assert splitter.feed("Sure, I can help with that, ") == ["Sure, I can help with that,"]
    other = ClauseSplitter()
    assert other.feed("It costs 1,000 dollars for") == []
    assert other.feed(" two. More") == ["It costs 1,000 dollars for two."]
    assert other.flush() == ["More"]


def test_clause_splitter_flush_and_newlines():
    splitter = ClauseSplitter()
    assert splitter.feed("Line one\nLine") == ["Line one"]
    assert splitter.flush() == ["Line"]


# ------------------------------------------------------------------ live smoke (opt-in)


@pytest.mark.skipif(os.environ.get("NEXUS_CASCADE_LIVE") != "1",
                    reason="set NEXUS_CASCADE_LIVE=1 to run against the live Loyal server")
async def test_live_smoke(capsys):
    cfg = LlmConfig()
    delegated: list[tuple[str, str]] = []
    brain = CascadeBrain(config=cfg, delegate=lambda i, t: delegated.append((i, t)))

    # Wait out brief server restarts from tuning.
    base = cfg.url.rstrip("/")
    for attempt in range(30):
        try:
            async with httpx.AsyncClient(timeout=5.0) as client:
                response = await client.get(base + "/models")
            if response.status_code == 200:
                break
        except httpx.HTTPError:
            pass
        await asyncio.sleep(2.0)
    else:
        pytest.fail("live Loyal server did not answer /models")

    t0 = time.perf_counter()
    await brain.warm()
    print(f"warm: {time.perf_counter() - t0:.2f}s")

    t1 = time.perf_counter()
    items = []
    async for item in brain.reply("what's the weather in Bangalore"):
        items.append(item)
        print(f"reply item at {time.perf_counter() - t1:.2f}s: {item!r}")
    print(f"reply done: {time.perf_counter() - t1:.2f}s")
    delegated_items = [item for item in items if isinstance(item, Delegated)]
    assert delegated_items, f"expected a Delegated item, got {items!r}"
    delegation = delegated_items[0]
    assert delegation.text
    assert brain.pending() == [delegation.id]

    t2 = time.perf_counter()
    brain.add_result(delegation.id, "Bengaluru: 27 degrees C, light rain, humidity 78%.")
    print(f"add_result queued at {time.perf_counter() - t2:.2f}s from announce start")
    assert brain.should_announce(
        now=time.monotonic(), user_speech_prob=0.0, bot_speaking=False
    )
    t3 = time.perf_counter()
    announced = []
    async for clause in brain.announce():
        announced.append(clause)
        print(f"announce clause at {time.perf_counter() - t3:.2f}s: {clause.text!r}")
    print(f"announce done: {time.perf_counter() - t3:.2f}s")
    assert announced, "expected at least one announcement clause"
    brain.spoken(" ".join(c.text for c in announced), interrupted=False)
    with capsys.disabled():
        print("live smoke timings:", {
            "reply_s": round(time.perf_counter() - t1, 2),
            "announce_s": round(time.perf_counter() - t3, 2),
            "delegated": delegation,
            "clauses": [c.text for c in announced],
        })
