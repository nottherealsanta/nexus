"""What the real Python adapters send and yield, for the Rust adapters to match. Run from nexus-core:
`.venv/bin/python crates/nx-llm/tests/fixtures/generate.py`"""
import asyncio
import base64
import gzip
import io
import json
import os
import tempfile
from pathlib import Path

os.environ["NEXUS10_HOME"] = tempfile.mkdtemp()
os.environ.pop("NEXUS10_DEV", None)

import httpx
from PIL import Image as Pillow

from nexus import provider_usage
from nexus.llmhub import anthropic, anthropic_images, image_prep, providers, types
from nexus.mock.provider import MockProvider
from nexus.mock.scenarios import CATALOG

HERE = Path(__file__).parent
png = io.BytesIO()
Pillow.new("RGB", (4, 3), (200, 10, 10)).save(png, "PNG")
PIXEL = "data:image/png;base64," + base64.b64encode(png.getvalue()).decode()
ODD = 'é — 漢 \u2028\u2029 \x00\x1f\x7f \\ " / 😀\t\r\n'
SCHEMA = {"type": "object", "properties": {"path": {"type": "string", "description": ODD},
                                           "n": {"type": "number", "default": 1e-7, "maximum": 1e16},
                                           "f": {"type": "number", "default": 1.0, "minimum": -0.0},
                                           "i": {"type": "integer", "default": 2**53}},
          "required": ["path"], "additionalProperties": False}
TOOLS = [{"name": "read", "description": "Read " + ODD, "parameters": SCHEMA},
         {"name": "pick", "description": "", "parameters": {"type": "object", "properties": {
             "v": {"anyOf": [{"type": "string", "minLength": 1}, {"type": "null"}]},
             "l": {"type": "array", "items": {"type": "string", "format": "uri"}, "minItems": 2}}}}]


def text(value, **extra):
    return {"kind": "text", "text": value, **extra}


def user(*parts):
    return {"role": "user", "parts": list(parts)}


def history(origin):
    """A turn of every part kind. `origin` is this provider's name: its own raw items replay."""
    return [
        user(text("look " + ODD), {"kind": "image", "data_url": PIXEL, "name": "a.png"},
             text("pasted", collapsed=True, label="chip")),
        {"role": "assistant", "parts": [
            {"kind": "reasoning", "summary": "think", "origin": origin,
             "raw": {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "abc==",
                     "thinking": "think", "signature": "sig+/="}},
            {"kind": "reasoning", "summary": "elsewhere", "origin": "other", "raw": {"type": "reasoning", "id": "rs_9"}},
            {"kind": "text", "text": "I will read.", "origin": origin,
             "raw": {"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
                     "content": [{"type": "output_text", "text": "I will read.", "annotations": []}]}},
            {"kind": "tool_call", "id": "call_1", "name": "read", "arguments": '{"path": "a.py", "n": 1.50}',
             "origin": origin, "raw": {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "read",
                                       "arguments": '{"path": "a.py", "n": 1.50}'}},
            {"kind": "tool_call", "id": "call|2/x", "name": "pick", "arguments": "", "origin": "other", "raw": None},
        ]},
        {"role": "tool", "parts": [
            {"kind": "tool_result", "call_id": "call_1", "output": "ok " + ODD, "media": [
                {"artifact": "art1", "mime": "image/png", "name": "shot.png", "data_url": PIXEL},
                {"artifact": "art2", "mime": "image/png", "name": "gone.png", "data_url": None}]},
            {"kind": "tool_result", "call_id": "call|2/x", "output": "", "is_error": True},
        ]},
        {"role": "assistant", "parts": [{"kind": "text", "text": "done", "origin": "other"}]},
        user(text("again")),
    ]


def requests(origin):
    base = {"model": "m-1", "instructions": "Be brief. " + ODD, "tools": TOOLS, "conversation_id": "c" * 70,
            "thread_id": "t" * 70, "reasoning_effort": "high", "direct": None}
    yield "full", {**base, "messages": history(origin)}
    yield "bare", {**base, "instructions": "", "tools": [], "conversation_id": None, "thread_id": None,
                   "reasoning_effort": None, "messages": [user(text("hi"))]}
    for effort in ("none", "minimal", "low", "medium", "xhigh", "max"):
        yield f"effort-{effort}", {**base, "reasoning_effort": effort, "tools": TOOLS[:1],
                                   "messages": [user(text("hi"))]}


def part(value):
    fields = {k: v for k, v in value.items() if k != "kind"}
    if value["kind"] == "tool_result":
        fields["media"] = tuple(types.Media(**m) for m in fields.get("media", []))
    return {"text": types.Text, "reasoning": types.Reasoning, "tool_call": types.ToolCall,
            "tool_result": types.ToolResult, "image": types.Image}[value["kind"]](**fields)


def request(spec):
    values = {k: v for k, v in spec.items() if k not in ("messages", "tools", "direct")}
    values["messages"] = tuple(types.Message(m["role"], tuple(part(p) for p in m["parts"])) for m in spec["messages"])
    values["tools"] = tuple(types.ToolSpec(**t) for t in spec["tools"])
    if spec["direct"] is None:
        return types.Request(**values)
    direct = dict(spec["direct"])
    if direct.get("task_budget"):
        direct["task_budget"] = anthropic.TokenTaskBudget(**direct["task_budget"])
    return anthropic.DirectRequest(**values, **direct)


def dump_part(p):
    if isinstance(p, types.Text):
        return {"kind": "text", "text": p.text, "origin": p.origin, "raw": p.raw}
    if isinstance(p, types.Reasoning):
        return {"kind": "reasoning", "summary": p.summary, "origin": p.origin, "raw": p.raw}
    return {"kind": "tool_call", "id": p.id, "name": p.name, "arguments": p.arguments, "origin": p.origin, "raw": p.raw}


def dump(event):
    match event:
        case types.WireRequest():
            return {"t": "wire_request", "body": event.body}
        case types.WireResponse():
            return {"t": "wire_response", "status": event.status}
        case types.WireEvent():
            return {"t": "wire_event", "name": event.name, "data": event.data}
        case types.TextDelta():
            return {"t": "text", "text": event.text}
        case types.ReasoningDelta():
            return {"t": "reasoning", "text": event.text}
        case types.ToolCallStarted():
            return {"t": "tool_started", "id": event.id, "name": event.name}
        case types.ToolArgsDelta():
            return {"t": "tool_args", "id": event.id, "delta": event.delta}
        case types.PartDone():
            return {"t": "part", "part": dump_part(event.part)}
        case types.Usage():
            return {"t": "usage", "v": [event.input_tokens, event.cached_input_tokens, event.output_tokens,
                                        event.reasoning_tokens]}
        case types.Done():
            return {"t": "done", "stop": event.stop, "response_id": event.response_id, "detail": event.detail}
    raise TypeError(event)


class Auth:
    async def headers(self):
        return {"authorization": "Bearer secret-token", "x-extra": "1"}


def sse(*events, end="\n\n"):
    return "".join((f"event: {n}\n" if n else "") + f"data: {d if isinstance(d, str) else json.dumps(d, ensure_ascii=False)}\n\n"
                   for n, d in events)[:-2] + end


R = "response."
RESPONSES_STREAMS = {
    "turn": ": comment\n\n" + sse(
        (R + "created", {"type": R + "created", "response": {"id": "resp_1"}}),
        (R + "reasoning_summary_part.added", {"type": R + "reasoning_summary_part.added", "summary_index": 0}),
        (R + "reasoning_summary_text.delta", {"type": R + "reasoning_summary_text.delta", "delta": "hmm é"}),
        (R + "reasoning_summary_part.added", {"type": R + "reasoning_summary_part.added", "summary_index": 1}),
        (R + "output_item.done", {"type": R + "output_item.done", "item": {
            "type": "reasoning", "id": "rs_1", "encrypted_content": "zz",
            "summary": [{"type": "summary_text", "text": "a"}, {"type": "summary_text", "text": "b"}]}}),
        (R + "output_text.delta", {"type": R + "output_text.delta", "delta": "Hi 😀\u2028 there"}),
        (R + "output_item.done", {"type": R + "output_item.done", "item": {
            "type": "message", "id": "msg_1", "content": [{"type": "output_text", "text": "Hi 😀 there"},
                                                           {"type": "refusal", "refusal": "no"}]}}),
        (R + "output_item.added", {"type": R + "output_item.added", "item": {
            "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "read", "arguments": ""}}),
        (R + "function_call_arguments.delta", {"type": R + "function_call_arguments.delta", "item_id": "fc_1",
                                               "delta": '{"a":'}),
        (R + "output_item.done", {"type": R + "output_item.done", "item": {
            "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "read", "arguments": '{"a":1}'}}),
        (R + "completed", {"type": R + "completed", "response": {"id": "resp_1", "status": "completed", "usage": {
            "input_tokens": 100, "input_tokens_details": {"cached_tokens": 40}, "output_tokens": 7,
            "output_tokens_details": {"reasoning_tokens": 3}}}}),
    ),
    "unnamed-multiline": 'data: {"type":"response.output_text.delta",\ndata:  "delta":"x"}\n\ndata: not json\n\n'
                         'data:{"type":"response.completed","response":{}}',
    "incomplete": sse((R + "incomplete", {"type": R + "incomplete", "response": {
        "id": "r", "incomplete_details": {"reason": "max_output_tokens"}}})),
    "filtered": sse((R + "incomplete", {"type": R + "incomplete", "response": {
        "id": "r", "incomplete_details": {"reason": "content_filter"}}})),
    "failed": sse((R + "failed", {"type": R + "failed", "response": {"error": {"code": "x", "message": "boom é"}}})),
    "error-event": sse(("error", {"type": "error", "message": "nope", "code": "bad"})),
    "truncated": sse((R + "output_text.delta", {"type": R + "output_text.delta", "delta": "x"})),
}


def choice(delta, finish=None, **extra):
    return {"id": "chat_1", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}], **extra}


CHAT_STREAMS = {
    "turn": sse(
        ("", choice({"role": "assistant", "content": ""})),
        ("", choice({"reasoning_content": "hmm "})),
        ("", choice({"reasoning": "é"})),
        ("", choice({"content": "Hi 😀"})),
        ("", choice({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                                     "function": {"name": "read", "arguments": ""}}]})),
        ("", choice({"tool_calls": [{"index": 0, "function": {"arguments": '{"a":1}'}}]})),
        ("", choice({"tool_calls": [{"index": 1, "function": {"name": "pick", "arguments": "{}"}}]})),
        ("", choice({}, "tool_calls")),
        ("", {"id": "chat_1", "choices": [], "usage": {"prompt_tokens": 9, "completion_tokens": 4,
                                                       "prompt_tokens_details": {"cached_tokens": 2},
                                                       "completion_tokens_details": {"reasoning_tokens": 1}}}),
        ("", "[DONE]"),
    ),
    "length": sse(("", choice({"content": "a"}, "length")), ("", "[DONE]")),
    "other-finish": sse(("", choice({"content": "a"}, "content_filter")), ("", "[DONE]")),
    "no-done": sse(("", choice({"content": "a"}, "stop"))),
    "error": sse(("", {"error": {"message": "quota é", "code": 429}})),
    "garbage": "data: {nope\n\n",
    "truncated": sse(("", choice({"content": "a"}))),
}


def block(index, content):
    return ("content_block_start", {"type": "content_block_start", "index": index, "content_block": content})


def delta(index, value):
    return ("content_block_delta", {"type": "content_block_delta", "index": index, "delta": value})


def stop(index):
    return ("content_block_stop", {"type": "content_block_stop", "index": index})


START = ("message_start", {"type": "message_start", "message": {"id": "msg_1", "model": "m-1", "usage": {
    "input_tokens": 5, "cache_read_input_tokens": 30, "cache_creation_input_tokens": 2, "output_tokens": 1}}})


def end(reason, **usage):
    return [("message_delta", {"type": "message_delta", "delta": {"stop_reason": reason},
                               "usage": {"output_tokens": 11, **usage}}),
            ("message_stop", {"type": "message_stop"})]


MESSAGES_STREAMS = {
    "turn": sse(
        START, ("ping", {"type": "ping"}),
        block(0, {"type": "thinking", "thinking": "", "signature": ""}),
        delta(0, {"type": "thinking_delta", "thinking": "hmm é"}),
        delta(0, {"type": "signature_delta", "signature": "sig+/="}), stop(0),
        block(1, {"type": "redacted_thinking", "data": "opaque"}), stop(1),
        block(2, {"type": "text", "text": ""}), delta(2, {"type": "text_delta", "text": "Hi 😀"}), stop(2),
        block(3, {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {}}),
        delta(3, {"type": "input_json_delta", "partial_json": '{"path": "é"'}),
        delta(3, {"type": "input_json_delta", "partial_json": ', "n": 1.50}'}), stop(3),
        block(4, {"type": "tool_use", "id": "toolu_2", "name": "pick", "input": {}}), stop(4),
        *end("tool_use"),
    ),
    "end-turn": sse(START, block(0, {"type": "text", "text": "a"}), stop(0), *end("end_turn")),
    "max-tokens": sse(START, *end("max_tokens")),
    "refusal": sse(START, *end("refusal")),
    "error": sse(("error", {"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}})),
    "unknown-event": sse(("surprise", {"type": "surprise"})),
    "bad-json": "data: {nope\n\n",
    "truncated": sse(START),
}

HTTP_ERRORS = {
    "429": (429, {"retry-after": "7", "set-cookie": "s=1"}, json.dumps(
        {"type": "error", "error": {"type": "rate_limit_error", "message": "slow é"}}, ensure_ascii=False)),
    "529": (529, {}, "overloaded " + "é" * 5000),
    "400": (400, {"request-id": "req_1"}, '{"error":{"type":"invalid_request_error","message":"prompt is too long"}}'),
}

WARM = json.dumps({"id": "msg_w", "type": "message", "content": [], "stop_reason": "max_tokens",
                   "usage": {"input_tokens": 3, "cache_read_input_tokens": 9, "output_tokens": 0}})


async def run(build, spec, status, headers, body):
    sent = {}

    async def handle(req):
        gzipped = req.headers.get("content-encoding") == "gzip"
        sent["body"] = gzip.decompress(req.content) if gzipped else req.content
        sent["headers"] = {k: v for k, v in req.headers.items()
                           if k not in ("host", "content-length", "user-agent", "accept-encoding", "connection")}
        return httpx.Response(status, headers=headers, content=body.encode())

    events, error = [], None
    async with httpx.AsyncClient(transport=httpx.MockTransport(handle)) as client:
        try:
            provider = build(client)
            async for event in provider.stream(request(spec)):
                events.append(dump(event))
        except types.ProviderError as exc:
            error = {"message": str(exc), "status": exc.status, "phase": exc.phase, "body": exc.body,
                     "retry_after": exc.retry_after}
    return sent, events, error


def adapter(provider_id, model, client, options):
    info = providers.PROVIDERS[provider_id]
    if info.dialect == "messages":
        return anthropic.AnthropicProvider(Auth(), client=client, **options)
    made = providers.make(provider_id, Auth(), model)
    cls = type(made)
    return cls(made.name, made._base_url, Auth(), made._quirks, client=client)


def encoded(mode, size, fmt, color, mime=None, **options):
    out = io.BytesIO()
    Pillow.new(mode, size, color).save(out, fmt, **options)
    return f"data:image/{mime or fmt.lower()};base64," + base64.b64encode(out.getvalue()).decode()


def shape(url):
    header, _, data = url.partition(",")
    return [header[5:-7], *Pillow.open(io.BytesIO(base64.b64decode(data))).size]


def images():
    turned = Pillow.Exif()
    turned[274] = 6
    urls = [encoded(mode, size, fmt, color) for mode, size, fmt, color in (
        ("RGB", (2500, 100), "JPEG", "red"), ("RGBA", (2500, 500), "PNG", (255, 0, 0, 100)),
        ("RGB", (800, 800), "PNG", "red"), ("RGBA", (80, 80), "PNG", (255, 0, 0, 0)),
        ("RGB", (9000, 101), "PNG", "red"), ("RGB", (101, 9000), "JPEG", "red"), ("RGB", (3500, 1999), "PNG", "red"),
        ("RGB", (80, 40), "GIF", "red"), ("RGB", (80, 40), "WEBP", "red"), ("RGB", (2001, 2001), "WEBP", "red"),
        ("RGB", (8001, 3), "GIF", "red"))]
    urls.append(encoded("RGB", (2500, 101), "JPEG", "red", exif=turned))
    urls.append(encoded("RGB", (8, 8), "PNG", "red", mime="jpeg"))
    urls += ["data:image/png;base64,@@@", "data:image/bmp;base64,AAAA", "https://x/y.png", "data:image/png;base64,AAAA"]
    cases = []
    for url in urls:
        out = image_prep.prepare_wire_image(url)
        case = {"url": url, "wire": None if out == url else shape(out), "claude": []}
        for limit in (anthropic_images.IMAGE_DIMENSION_LIMIT, anthropic_images.MANY_IMAGE_DIMENSION_LIMIT):
            try:
                mime, data = anthropic_images.prepare_image(url, dimension_limit=limit)
                same = url == f"data:{mime};base64,{data}"
                case["claude"].append([limit, None if same else shape(f"data:{mime};base64,{data}"), None])
            except types.ProviderError as exc:
                case["claude"].append([limit, None, str(exc)])
        cases.append(case)
    return cases


async def converse(name, actor):
    """Drive one scenario to its end, answering every call, the way it.rs does."""
    provider = MockProvider(name)
    tools = () if actor == "child" else (types.ToolSpec("session", "", {}),)
    first = "[Nexus fork] side task" if actor == "fork" else "go é"
    messages = [types.Message("user", (types.Text(first),))]
    steps, errors = [], 0
    for _ in range(40):
        request = types.Request("m", "i", tuple(messages), tools)
        events, parts, error = [], [], None
        stream = provider.stream(request)
        try:
            while True:
                event = await asyncio.wait_for(anext(stream), 0.3)
                events.append(dump(event))
                if events[-1]["t"] == "wire_request":  # the newest two messages; all of them would be megabytes
                    events[-1]["body"] = {**events[-1]["body"], "messages": events[-1]["body"]["messages"][-2:]}
                if isinstance(event, types.PartDone):
                    parts.append(event.part)
        except StopAsyncIteration:
            pass
        except TimeoutError:
            error = "hang"
        except types.ProviderError as exc:
            error = str(exc)
        except AssertionError:  # provider_failure's recovery is a verdict() Dyn, which Python never resolves
            error = "mock: the scripted step did not resolve to a turn"
        steps.append({"events": events, "error": error})
        if error == "hang":
            break
        if error:
            errors += 1
            if errors > 3:
                break
            messages.append(types.Message("user", (types.Text("again"),)))
            continue
        if any(isinstance(p, types.Text) and p.text.endswith("script finished.") for p in parts):
            break
        messages.append(types.Message("assistant", tuple(parts)))
        calls = [p for p in parts if isinstance(p, types.ToolCall)]
        if calls:
            messages.append(types.Message("tool", tuple(types.ToolResult(c.id, f"ok {c.name}\nid: s1") for c in calls)))
        else:
            messages.append(types.Message("user", (types.Text("more"),)))
    return {"scenario": name, "actor": actor, "steps": steps}


async def mocks():
    runs = [await converse(name, actor) for name, scenario in CATALOG.items() for actor in scenario.actors]
    (HERE / "mock.json").write_text(json.dumps({"runs": runs}, ensure_ascii=True, separators=(",", ":")))
    print(len(CATALOG), "scenarios", len(runs), "runs", sum(len(r["steps"]) for r in runs), "steps")


def object_of(**properties):
    return {"type": "object", "additionalProperties": False, "properties": properties}


def schemas():
    """The tool schemas of test_anthropic_strict, test_anthropic_schema and the root combinator tests."""
    a = {"type": "object", "properties": {"kind": {"const": "a"}, "a": {"type": "string"}},
         "required": ["kind", "a"], "additionalProperties": False}
    b = {"type": "object", "properties": {"kind": {"const": "b"}, "b": {"type": "number"}},
         "required": ["kind", "b"], "additionalProperties": False}
    optional = lambda n: object_of(**{f"p{i}": {"type": "string"} for i in range(n)})
    union = lambda n: object_of(**{f"u{i}": {"anyOf": [{"type": "string"}, {"type": "null"}]} for i in range(n)})
    yield "literals", [object_of(patternProperties={"type": "string", "enum": ["$ref", "oneOf"]})]
    for name, schema in (("open", {"type": "object"}), ("true", {"type": "object", "additionalProperties": True}),
                         ("typed", {"type": "object", "additionalProperties": {"type": "string"}}),
                         ("infer", {"additionalProperties": False, "properties": {"m": {"properties": {}}}})):
        yield name, [schema]
    for name, value in (("refs", {"$ref": "#/$defs/x"}), ("oneof", {"oneOf": [{"type": "string"}]}),
                        ("pattern", {"type": "string", "pattern": "a", "default": {"minimum": 4}}),
                        ("enum", {"enum": [{"pattern": "literal"}]}),
                        ("array", {"type": "array", "minItems": 2, "maxItems": 3, "items": {"type": "integer", "minimum": 1},
                                   "prefixItems": [{"oneOf": [{"type": "string"}, {"type": "number"}]}]}),
                        ("map", {"type": "object", "additionalProperties": {"type": "string", "maxLength": 4}}),
                        ("nullable", {"type": ["string", "null"], "format": "email"}),
                        ("items", {"type": "array", "minItems": 1, "items": {"type": "string"}})):
        yield name, [object_of(v=value)]
    yield "defs", [{**object_of(), "$defs": {"item": {"type": "number", "maximum": 5}},
                    "definitions": {"other": {"type": "string", "format": "unsupported"}}}]
    for name, root in (("anyof", {"type": "object", "anyOf": [a, b]}), ("allof", {"type": "object", "allOf": [a, b]}),
                       ("open-oneof", {"type": "object", "oneOf": [{"properties": {"a": {"type": "string"}}},
                                                                   {"properties": {"b": {"type": "number"}}}]}),
                       ("bare-anyof", {"anyOf": [a, b], "description": "d"})):
        yield name, [root]
    yield "optional-budget", [optional(20), optional(5), optional(4)]
    yield "union-budget", [union(10), union(7), union(6)]
    yield "tool-budget", [object_of() for _ in range(21)]
    shared = {"type": "object", "additionalProperties": False, "properties": {"o": {"type": "string"}}}
    yield "repeated", [object_of(**{f"k{i}": shared for i in range(25)})]


async def behaviours(add, none, simple):
    """Cases ported from Core's adapter tests."""
    def spec(model="claude-haiku-4-5", tools=None, messages=None, instructions="", effort=None, **direct):
        return {**simple, "model": model, "instructions": instructions, "reasoning_effort": effort,
                "tools": [{"name": "probe", "description": "", "parameters": {"type": "object"}}]
                if tools is None else tools,
                "messages": [user(text("go"))] if messages is None else messages,
                "direct": {**none, **direct} if direct else None}

    for name, values in schemas():
        tools = [{"name": f"t{i}", "description": "d", "parameters": s} for i, s in enumerate(values)]
        options = {"strict_tools": [t["name"] for t in tools]}
        await add(f"schema/{name}", "claude", spec(tools=tools), options=options)
        await add(f"schema/{name}-eager", "claude", spec(tools=tools), options={**options, "eager_tools": ["t0"]})
        for other in ("codex", "groq"):
            await add(f"schema/{name}", other, spec(model="m-1", tools=tools), keep=False)
    for name, instructions, boundary, retention in (
            ("a", "stable\nvolatile A", 7, "long"), ("zero", "abc", 0, "long"), ("end", "abc", 3, "long"),
            ("unicode", "こんにちは suffix", 5, "none"), ("past", "abc", 4, "long")):
        await add(f"boundary/{name}", "claude",
                  spec(instructions=instructions, stable_system_chars=boundary, cache_retention=retention))
    for name, model, extra in (
            ("invalid", "claude-haiku-4-5", {"tool_choice": "invalid"}), ("unnamed", "claude-haiku-4-5", {"tool_choice": "tool"}),
            ("missing", "claude-haiku-4-5", {"forced_tool": "missing"}),
            ("conflict", "claude-haiku-4-5", {"forced_tool": "probe", "tool_choice": "none"}),
            ("thinking", "claude-haiku-4-5", {"forced_tool": "probe", "effort": "low"}),
            ("prewarm", "claude-haiku-4-5", {"tool_choice": "any", "prewarm": True}),
            ("adaptive", "claude-sonnet-4-6", {"tool_choice": "any", "effort": "low"}),
            ("off", "claude-sonnet-5-5", {"tool_choice": "any", "effort": "off"}),
            ("fable", "claude-fable-5", {"tool_choice": "any"}), ("mythos", "claude-mythos-5-1", {"tool_choice": "any"}),
            ("no-tools", "claude-haiku-4-5", {"tool_choice": "any", "tools": []})):
        await add(f"choice/{name}", "claude", spec(model, **extra))
    signed = [{"role": "assistant", "parts": [{"kind": "reasoning", "summary": "thought", "origin": "claude",
              "raw": {"type": "thinking", "thinking": "thought", "signature": "signed"}}]}]
    for total, remaining in ((100, None), (100, 0), (100, 100), (0, None), (-1, None), (100, -1), (100, 101)):
        await add(f"budget/{total}-{remaining}", "claude",
                  spec("claude-sonnet-4-6", tools=[], task_budget={"total": total, "remaining": remaining}))
    for name, remaining in (("signed", 50), ("signed-whole", None)):
        await add(f"budget/{name}", "claude", spec("claude-sonnet-4-6", tools=[], messages=signed,
                                                   task_budget={"total": 100, "remaining": remaining}))
    for model in ("claude-haiku-4-5", "claude-opus-4-5", "unknown", "claude-opus-6"):
        await add(f"budget/{model}", "claude", spec(model, tools=[], task_budget={"total": 1000, "remaining": None}))
    for model in ("claude-3-5-haiku-20241022", "claude-haiku-4-5-20251001", "claude-sonnet-4-6", "claude-mythos-5-1",
                  "claude-opus-5", "claude-unknown-9", "claude-sonnet-5-5"):
        for effort in (None, "off", "low", "max"):
            await add(f"model/{model}-{effort}", "claude", spec(model, effort=effort), keep=False)
    image = {"kind": "image", "data_url": PIXEL, "name": "a.png"}
    for count, model in ((21, "claude-haiku-4-5"), (101, "claude-haiku-4-5"), (101, "claude-sonnet-4-6"),
                         (601, "claude-sonnet-4-6")):
        await add(f"images/{count}-{model}", "claude", spec(model, messages=[user(*[image] * count)]), keep=False)
    for i, url in enumerate(("https://x/y.png", "data:image/bmp;base64,AAAA", "data:image/png;base64,AAAA")):
        await add(f"images/bad-{i}", "claude",
                  spec(messages=[user({"kind": "image", "data_url": url, "name": "a"})]))
    for name, arguments in (("array", "[1]"),):  # unparsable text is a ValueError here, a ProviderError in Rust
        await add(f"replay/{name}", "claude", spec(messages=[{"role": "assistant", "parts": [
            {"kind": "tool_call", "id": "c", "name": "probe", "arguments": arguments, "origin": "other", "raw": None}]}]))
    for kind in ("server_tool_use", "mystery"):
        await add(f"replay/{kind}", "claude", spec(messages=[{"role": "assistant", "parts": [
            {"kind": "reasoning", "summary": "", "origin": "claude", "raw": {"type": kind}}]}]))

    def start(**message):
        return ("message_start", {"type": "message_start", "message": {"id": "msg", "usage": {"input_tokens": 10},
                                                                      **message}})

    def message_delta(delta_value, **usage_values):
        return ("message_delta", {"type": "message_delta", "delta": delta_value,
                                  **({"usage": usage_values} if usage_values else {})})

    finished = ("message_stop", {"type": "message_stop"})
    hello = {"type": "text", "text": "hello"}
    streams = {
        "usage-only": [start(), message_delta({"stop_reason": "end_turn"}, output_tokens=2),
                       message_delta({}, output_tokens=3), finished],
        "twice": [start(), start()],
        "reused": [start(), block(0, hello), stop(0), block(0, hello)],
        "unknown-delta": [start(), delta(0, {"type": "text_delta", "text": "x"})],
        "unknown-stop": [start(), stop(0)],
        "conflicting-stops": [start(), message_delta({"stop_reason": "tool_use"}),
                              message_delta({"stop_reason": "end_turn"})],
        "initial-content": [start(content=[hello])],
        "no-start": [message_delta({"stop_reason": "end_turn"}), finished],
        "tool-input-twice": [start(), block(0, {"type": "tool_use", "id": "c", "name": "probe", "input": {"o": True}}),
                             delta(0, {"type": "input_json_delta", "partial_json": "{}"})],
        "tool-input-whole": [start(), block(0, {"type": "tool_use", "id": "c", "name": "probe", "input": {"o": 1.0}}),
                             stop(0), *end("tool_use")],
        "tool-input-array": [start(), block(0, {"type": "tool_use", "id": "c", "name": "probe", "input": {}}),
                             delta(0, {"type": "input_json_delta", "partial_json": "[1]"}), stop(0)],
        "mismatched": [start(), block(0, hello), delta(0, {"type": "thinking_delta", "thinking": "x"})],
        "mystery-block": [start(), block(0, {"type": "mystery"})],
        "mystery-delta": [start(), block(0, hello), delta(0, {"type": "mystery"})],
        "open-block": [start(), block(0, hello), *end("end_turn")],
    }
    for i, index in enumerate((-1, True, "0", 1.5)):
        streams[f"index-{i}"] = [start(), block(index, hello)]
    for i, value in enumerate((-1, True, "1", 1.5)):
        streams[f"usage-{i}"] = [start(), message_delta({}, output_tokens=value)]
    for reason in ("refusal", "sensitive", "pause_turn", "compaction", "future_reason"):
        streams[reason] = [start(), message_delta({"stop_reason": reason}), finished]
    for i, message in enumerate(([], None, {}, {"id": ""}, {"id": 1})):
        streams[f"envelope-{i}"] = [("message_start", {"type": "message_start", "message": message})]
    for name, events in streams.items():
        await add(f"integrity/{name}", "claude", spec(), (200, {"content-type": "text/event-stream"}, sse(*events)))
    warm = json.loads(WARM)
    for name, value in (("content", {**warm, "content": [{"type": "text", "text": "x"}]}),
                        ("tokens", {**warm, "usage": {"output_tokens": 1}}),
                        ("negative", {**warm, "usage": {"input_tokens": -1, "output_tokens": 0}}),
                        ("list", [1]), ("big", {**warm, "pad": "x" * 70000})):
        await add(f"prewarm/{name}", "claude", spec(prewarm=True), (200, {}, json.dumps(value)))
    await add("prewarm/garbage", "claude", spec(prewarm=True), (200, {}, "{"))


def usage():
    """Every plan-usage parser on the payloads of test_provider_usage and a few odd ones."""
    codex = {"plan_type": "plus", "rate_limit": {"limit_reached": True,
             "primary_window": {"used_percent": 42, "reset_at": 1_700_000_000, "limit_window_seconds": 18_000},
             "secondary_window": {"used_percent": 80.55, "reset_at": 1_700_100_000, "limit_window_seconds": 604_800}},
             "credits": {"has_credits": True, "balance": "12.5"},
             "rate_limit_reset_credits": {"available_count": 2}}
    copilot = {"copilot_plan": "pro", "quota_reset_date_utc": "2026-12-01T00:00:00Z", "quota_snapshots": {
        "premium_interactions": {"percent_remaining": 75, "entitlement": 300, "remaining": 225},
        "chat": {"unlimited": True}}}
    xai = {"config": {"creditUsagePercent": 12.5, "currentPeriod": {"start": 1_700_000_000, "end": 1_700_604_800},
                      "prepaidBalance": {"val": 250}, "productUsage": [{"product": "GrokChat", "usagePercent": 1}]}}
    opencode = {"usage": {"rolling": {"usagePercent": 7, "resetInSec": 600},
                          "weekly": {"usagePercent": 101.2, "resetInSec": 5}, "monthly": {"usagePercent": 0}}}
    panel = ("Current session: 59% used · resets Oct 15 at 8:30pm (UTC)\n"
             "Current week (Sonnet only): 31% used · resets Oct 20 at 12pm (UTC)\n"
             "Current week (all models): 3% used · resets 9am (America/New_York)\n")
    at = 1_700_000_000.0
    oauth = {"five_hour": {"utilization": 12.3, "resets_at": "2026-12-01T00:00:00+00:00"},
             "seven_day": {"utilization": 0, "resets_at": None}, "seven_day_opus": None,
             "extra_usage": {"is_enabled": True, "used_credits": 150, "monthly_limit": 2000}}
    calls = [("parse_codex", [codex]), ("parse_codex", [{}]), ("parse_copilot", [copilot]), ("parse_copilot", [{}]),
             ("parse_opencode", [opencode, at]), ("parse_opencode", [{}, at]),
             ("parse_xai", [xai, "SuperGrok", at]), ("parse_xai", [{}, "", at]),
             ("parse_claude", [panel, at]), ("parse_claude", ["nothing here", at]),
             ("parse_claude_oauth", [oauth, "max"]), ("parse_claude_oauth", [{}, ""]), ("parse_opendesign", [{}]),
             ("parse_agy", [{}]), ("parse_codex_monthly", [{}])]
    out = []
    for name, args in calls:
        positional, keywords = args, {}
        if name in ("parse_opencode", "parse_claude"):
            positional, keywords = args[:1], {"now": args[1]}
        elif name == "parse_xai":
            positional, keywords = args[:1], {"plan": args[1], "now": args[2]}
        elif name == "parse_claude_oauth":
            positional, keywords = args[:1], {"plan": args[1]}
        try:
            out.append({"fn": name, "args": args, "out": getattr(provider_usage, name)(*positional, **keywords)})
        except Exception as exc:  # noqa: BLE001 - the message is what Rust must repeat
            out.append({"fn": name, "args": args, "error": str(exc)})
    (HERE / "usage.json").write_text(json.dumps(out, ensure_ascii=True, separators=(",", ":")))


async def main():
    cases = []

    async def add(name, provider_id, spec, response=(200, {}, ""), options={}, keep=True):
        sent, events, error = await run(lambda c: adapter(provider_id, spec["model"], c, options), spec, *response)
        status, headers, body = response
        cases.append({"name": f"{provider_id}/{name}", "provider": provider_id, "options": options, "request": spec,
                      "status": status, "response_headers": headers, "response": body,
                      "sent": sent["body"].decode("latin-1") if sent.get("body") is not None else None,
                      "sent_headers": sent.get("headers"), "events": events if keep else None, "error": error})

    for provider_id, info in providers.PROVIDERS.items():
        models = ["m-1", "gpt-5.1"] if provider_id == "copilot" else ["m-1"]
        for model in models:
            origin = info.id
            for name, spec in requests(origin):
                await add(f"{model}/{name}", provider_id, {**spec, "model": model}, keep=False)

    simple = {"model": "m-1", "instructions": "i", "tools": TOOLS, "conversation_id": "conv", "thread_id": None,
              "reasoning_effort": None, "direct": None, "messages": [user(text("hi"))]}
    for provider_id, model, streams in (("codex", "m-1", RESPONSES_STREAMS), ("chat:groq", "m-1", CHAT_STREAMS),
                                        ("claude", "claude-sonnet-4-5", MESSAGES_STREAMS)):
        provider_id = provider_id.removeprefix("chat:")
        for name, body in streams.items():
            await add(f"stream/{name}", provider_id, {**simple, "model": model},
                      (200, {"content-type": "text/event-stream"}, body))
        for name, response in HTTP_ERRORS.items():
            await add(f"http/{name}", provider_id, {**simple, "model": model}, response)

    models = ["claude-sonnet-4-5", "claude-opus-4-6", "claude-opus-4-8", "claude-haiku-4-5", "claude-sonnet-5",
              "claude-opus-5-5", "claude-fable-5-5", "claude-3-7-sonnet-latest"]
    for model in models:
        for name, spec in requests("claude"):
            await add(f"{model}/{name}", "claude", {**spec, "model": model}, keep=False)
    full = dict(requests("claude"))["full"]
    full["model"] = "claude-sonnet-4-5"
    opus = {**full, "model": "claude-opus-4-8"}
    for name, options in {
        "short": {"cache_retention": "short"}, "nocache": {"cache": False}, "max": {"max_tokens": 2000},
        "eager-strict": {"eager_tools": ["read"], "strict_tools": ["read", "pick"]},
        "strict": {"strict_tools": ["read", "pick"]}, "gzip": {"request_encoding": "gzip"},
        "version": {"api_version": "2026-10-21"}, "named": {"name": "claude#2"},
    }.items():
        await add(f"option/{name}", "claude", opus, options=options)
    none = {"cache_retention": None, "prewarm": False, "tool_choice": None, "forced_tool": None,
            "stable_system_chars": None, "task_budget": None}
    for name, direct in {
        "short": {"cache_retention": "short"}, "off": {"cache_retention": "none"}, "any": {"tool_choice": "any"},
        "none": {"tool_choice": "none"}, "forced": {"forced_tool": "read"}, "stable": {"stable_system_chars": 3},
        "budget": {"task_budget": {"total": 30000, "remaining": 100}}, "prewarm": {"prewarm": True},
        "bad": {"tool_choice": "sometimes"},
    }.items():
        for model in ("claude-opus-4-8", "claude-sonnet-4-5"):
            spec = {**full, "model": model, "direct": {**none, **direct},
                    "reasoning_effort": None if name in ("any", "forced", "prewarm") else "high"}
            response = (200, {"content-type": "application/json"}, WARM) if name == "prewarm" else (200, {}, "")
            await add(f"direct/{model}/{name}", "claude", spec, response)

    await behaviours(add, none, simple)
    (HERE / "adapters.json").write_text(json.dumps({"cases": cases, "images": images()}, ensure_ascii=True,
                                                   separators=(",", ":")))
    await mocks()
    usage()
    print(len(cases), "cases", sum(c["error"] is not None for c in cases), "errors")


asyncio.run(main())
