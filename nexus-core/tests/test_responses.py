import asyncio
import itertools
from dataclasses import replace

from nexus import payloads
from nexus.counting import budget, estimate_tokens
from nexus.llmhub.providers import PROVIDERS
from nexus.llmhub.responses import ResponsesProvider, ResponsesQuirks, _State, build_body, events_for, input_items
from nexus.llmhub.types import (
    Done,
    Message,
    PartDone,
    Reasoning,
    ReasoningDelta,
    Request,
    Text,
    TextDelta,
    ToolArgsDelta,
    ToolCall,
    ToolCallStarted,
    ToolResult,
    ToolSpec,
    Usage,
)

REASONING_ITEM = {"id": "rs_1", "type": "reasoning", "summary": [{"type": "summary_text", "text": "Plan."}], "encrypted_content": "gAAA"}
CALL_ITEM = {"id": "fc_1", "type": "function_call", "status": "completed", "call_id": "call_1", "name": "bash", "arguments": '{"command":"ls"}'}

STREAM = [
    ("response.created", {"type": "response.created", "response": {"id": "resp_1"}}),
    ("response.output_item.added", {"type": "response.output_item.added", "item": {"id": "rs_1", "type": "reasoning"}}),
    ("response.reasoning_summary_part.added", {"type": "response.reasoning_summary_part.added"}),
    ("response.reasoning_summary_text.delta", {"type": "response.reasoning_summary_text.delta", "delta": "Plan."}),
    ("response.output_item.done", {"type": "response.output_item.done", "item": REASONING_ITEM}),
    ("response.output_item.added", {"type": "response.output_item.added", "item": {**CALL_ITEM, "arguments": ""}}),
    ("response.function_call_arguments.delta", {"type": "response.function_call_arguments.delta", "item_id": "fc_1", "delta": '{"command":'}),
    ("response.function_call_arguments.delta", {"type": "response.function_call_arguments.delta", "item_id": "fc_1", "delta": '"ls"}'}),
    ("response.output_item.done", {"type": "response.output_item.done", "item": CALL_ITEM}),
    ("response.completed", {"type": "response.completed", "response": {"id": "resp_1", "usage": {
        "input_tokens": 100, "input_tokens_details": {"cached_tokens": 80},
        "output_tokens": 20, "output_tokens_details": {"reasoning_tokens": 7}}}}),
]


CODEX = PROVIDERS["codex"].quirks
GROK = PROVIDERS["grok"].quirks


def _normalize(stream, origin="codex"):
    state = _State()
    return [event for name, data in stream for event in events_for(name, data, state, origin=origin)]


def test_stream_normalizes_to_deltas_parts_usage_done():
    events = _normalize(STREAM)
    assert ReasoningDelta("Plan.") in events
    assert ToolCallStarted("call_1", "bash") in events
    assert [e.delta for e in events if isinstance(e, ToolArgsDelta)] == ['{"command":', '"ls"}']
    assert all(e.id == "call_1" for e in events if isinstance(e, ToolArgsDelta))
    parts = [e.part for e in events if isinstance(e, PartDone)]
    assert parts == [Reasoning("Plan.", origin="codex", raw=REASONING_ITEM), ToolCall("call_1", "bash", '{"command":"ls"}', origin="codex", raw=CALL_ITEM)]
    assert Usage(100, 80, 20, 7) in events
    assert events[-1] == Done("tool_calls", "resp_1")


def test_text_and_incomplete():
    state = _State()
    assert events_for("x", {"type": "response.output_text.delta", "delta": "hi"}, state, origin="codex") == [TextDelta("hi")]
    out = events_for("x", {"type": "response.incomplete", "response": {"id": "r", "incomplete_details": {"reason": "max_output_tokens"}}}, state, origin="codex")
    assert out[-1].stop == "max_tokens"


def _request(parts):
    return Request(
        model="m",
        instructions="be brief",
        messages=(
            Message("user", (Text("list files"),)),
            Message("assistant", tuple(parts)),
            Message("tool", (ToolResult("call_1", "a\nb"),)),
            Message("assistant", (Text("from another provider"), Reasoning("foreign"))),
        ),
        tools=(ToolSpec("bash", "run", {"type": "object"}),),
        reasoning_effort="low",
        conversation_id="conv",
    )


def test_codex_replays_own_items_verbatim_and_translates_others():
    parts = [e.part for e in _normalize(STREAM) if isinstance(e, PartDone)]
    body = build_body(_request(parts), origin="codex", quirks=CODEX)
    assert "instructions" not in body
    assert body["input"][0] == {
        "id": "msg_9919a9b2-f24e-55ab-9a2b-e9cca793ff0f",
        "type": "message",
        "role": "developer",
        "content": [{"type": "input_text", "text": "be brief"}],
        "internal_chat_message_metadata_passthrough": {"content_item_kinds": ["model.base_instructions"]},
    }
    assert body["input"][1:] == [
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "list files"}]},
        REASONING_ITEM,
        CALL_ITEM,
        {"type": "function_call_output", "call_id": "call_1", "output": "a\nb"},
        {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "from another provider"}]},
    ]
    assert body["store"] is False and body["stream"] is True
    assert body["include"] == ["reasoning.encrypted_content"]
    assert body["reasoning"] == {"summary": "auto", "effort": "low"}
    assert body["prompt_cache_key"] == "conv"
    assert body["tools"][0]["name"] == "bash"


def test_grok_rebuilds_items_and_drops_reasoning_without_encrypted_content():
    parts = [e.part for e in _normalize(STREAM, origin="grok") if isinstance(e, PartDone)]
    body = build_body(_request(parts), origin="grok", quirks=GROK)
    assert body["input"][1] == {"type": "function_call", "call_id": "call_1", "name": "bash", "arguments": '{"command":"ls"}'}
    assert not any(item.get("type") == "reasoning" for item in body["input"])
    assert "include" not in body and "prompt_cache_key" not in body


def test_foreign_items_are_never_replayed_raw():
    parts = [e.part for e in _normalize(STREAM, origin="grok") if isinstance(e, PartDone)]
    body = build_body(_request(parts), origin="codex", quirks=ResponsesQuirks(encrypted_reasoning=True, replay_raw=True))
    assert body["input"][1] == {"type": "function_call", "call_id": "call_1", "name": "bash", "arguments": '{"command":"ls"}'}
    assert not any(item.get("type") == "reasoning" for item in body["input"])


def test_grok_and_openai_keep_top_level_instructions_and_no_developer_item():
    for name in ("grok", "openai"):
        parts = [e.part for e in _normalize(STREAM, origin=name) if isinstance(e, PartDone)]
        req = _request(parts)
        body = build_body(req, origin=name, quirks=PROVIDERS[name].quirks)
        assert body["instructions"] == "be brief"
        assert not any(item.get("role") == "developer" for item in body["input"])
        assert body["input"] == input_items(req.messages, origin=name, quirks=PROVIDERS[name].quirks)


def test_codex_empty_instructions_adds_no_item():
    req = _request(())
    empty = Request(model=req.model, instructions="", messages=req.messages, tools=req.tools,
                    reasoning_effort=req.reasoning_effort, conversation_id=req.conversation_id)
    body = build_body(empty, origin="codex", quirks=CODEX)
    assert "instructions" not in body
    assert body["input"] == input_items(empty.messages, origin="codex", quirks=CODEX)


def test_codex_instructions_item_is_deterministic_and_keyed_by_prompt_and_conversation():
    req = _request(())
    first = build_body(req, origin="codex", quirks=CODEX)
    assert build_body(req, origin="codex", quirks=CODEX) == first
    other_prompt = build_body(replace(req, instructions="be verbose"),
                              origin="codex", quirks=CODEX)
    assert other_prompt["input"][0]["content"][0]["text"] == "be verbose"
    assert other_prompt["input"][0]["id"] != first["input"][0]["id"]
    other_conversation = build_body(replace(req, conversation_id="conv-2"),
                                    origin="codex", quirks=CODEX)
    assert other_conversation["input"][0]["content"] == first["input"][0]["content"]
    assert other_conversation["input"][0]["id"] != first["input"][0]["id"]


def test_codex_prefix_is_stable_while_the_conversation_grows():
    base = _request(())
    steps = []
    for n in range(1, 4):
        messages = (*base.messages, *(Message("user", (Text(f"step {i}"),)) for i in range(1, n + 1)))
        steps.append(build_body(replace(base, messages=messages),
                                origin="codex", quirks=CODEX))
    for prev, current in itertools.pairwise(steps):
        assert current["input"][:len(prev["input"])] == prev["input"]


def test_context_parts_estimate_codex_body_from_the_snapshot_prompt():
    from nexus.runtime import Runtime

    prompt = "You are a careful agent. " * 80
    req = Request(model="m", instructions=prompt, messages=(Message("user", (Text("hi"),)),),
                  conversation_id="conv")
    body = build_body(req, origin="codex", quirks=CODEX)
    snapshot = {"system_prompt": prompt, "instruction_file": {}}
    parts = Runtime._context_parts(body, snapshot)
    assert parts["instructions"] == estimate_tokens(prompt)
    assert parts["instruction_file"] == 0
    assert sum(v for k, v in parts.items() if k != "messages") == budget(body, None)["used"]


def test_prepare_body_shares_the_codex_developer_item_blob():
    base = _request(())
    first_body = build_body(base, origin="codex", quirks=CODEX)
    second_body = build_body(replace(base, messages=(
        *base.messages, Message("user", (Text("follow-up"),)),)), origin="codex", quirks=CODEX)
    first = payloads.prepare_body(first_body, request=True)
    second = payloads.prepare_body(second_body, request=True)

    def developer_shas(prepared):
        return {sha for sha, raw, tree, _children in prepared.nodes
                if tree and b'"developer"' in raw and b'"model.base_instructions"' in raw}

    first_shas, second_shas = developer_shas(first), developer_shas(second)
    assert len(first_shas) == 1
    assert first_shas == second_shas
    # The shared item is referenced by each request manifest, not re-embedded.
    assert first_shas <= {child for _sha, _raw, _tree, children in first.nodes for child in children}
    assert second_shas <= {child for _sha, _raw, _tree, children in second.nodes for child in children}


def _headers(provider_id: str, req: Request) -> tuple[dict[str, str], dict]:
    class Auth:
        async def headers(self):
            return {}

    info = PROVIDERS[provider_id]
    provider = ResponsesProvider(provider_id, info.base_url, Auth(), info.quirks)

    async def first():
        stream = provider.stream(req)
        try:
            return await anext(stream)
        finally:
            await stream.aclose()

    wire = asyncio.run(first())
    return wire.headers, wire.body


def test_codex_headers_carry_session_and_thread_ids():
    conversation = "a" * 64 + "tail"
    headers, body = _headers("codex", replace(_request(()), conversation_id=conversation,
                                             thread_id=conversation))
    assert headers["session-id"] == conversation[:64]
    assert headers["thread-id"] == conversation[:64]
    assert headers["x-client-request-id"] == conversation[:64]
    assert "session_id" not in headers
    assert body["prompt_cache_key"] == conversation[:64]


def test_codex_fork_headers_split_cache_key_from_own_session():
    parent = "p" * 64 + "tail"
    child = "c" * 64 + "tail"
    headers, body = _headers("codex", replace(_request(()), conversation_id=parent, thread_id=child))
    assert headers["session-id"] == parent[:64]
    assert headers["thread-id"] == child[:64]
    assert headers["x-client-request-id"] == child[:64]
    assert body["prompt_cache_key"] == parent[:64]


def test_codex_thread_headers_fall_back_to_conversation_id():
    headers, _ = _headers("codex", replace(_request(()), conversation_id="conv"))
    assert headers["thread-id"] == headers["x-client-request-id"] == "conv"


def test_grok_headers_unchanged():
    headers, _ = _headers("grok", replace(_request(()), conversation_id="conv", thread_id="own"))
    assert headers["x-grok-conv-id"] == "conv"
    assert "session-id" not in headers and "thread-id" not in headers
    assert "x-client-request-id" not in headers
