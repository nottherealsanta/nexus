"""A scripted HTTP provider for the three streaming dialects. It is also the Core's HTTP(S) proxy, so a request
that tries to leave the machine is recorded in `escaped` and refused."""
from __future__ import annotations

import base64
import json
import re
import threading
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from socketserver import TCPServer
from typing import Any

SECRET_HEADERS = {"authorization", "x-api-key", "cookie", "proxy-authorization"}


class Server(ThreadingHTTPServer):
    def server_bind(self) -> None:
        TCPServer.server_bind(self)  # HTTPServer also looks the host name up, which takes seconds on GitHub's Macs
        self.server_name, self.server_port = self.server_address


@dataclass
class Reply:
    text: str = ""
    reasoning: str = ""
    tools: list[tuple[str, Any]] = field(default_factory=list)  # (name, arguments as dict or raw string)
    usage: tuple[int, int, int] = (100, 20, 40)  # input, output, cached
    status: int = 200
    error: str = "scripted failure"
    headers: dict[str, str] = field(default_factory=dict)
    drop: bool = False  # close the connection after half of the stream
    hold: threading.Event | None = None  # stop after the first delta until set (or the client goes away)
    delay: float = 0.0  # between chunks
    match: str | None = None  # only for requests whose body contains this


def _pieces(text: str) -> list[str]:
    half = (len(text) + 1) // 2
    return [p for p in (text[:half], text[half:]) if p]


def _args(value: Any) -> str:
    return value if isinstance(value, str) else json.dumps(value)


def responses_events(r: Reply, n: int) -> list[tuple[str | None, Any]]:
    out: list[tuple[str | None, Any]] = [("response.created", {"response": {"id": f"resp-{n}"}})]
    items: list[dict] = []

    def done(item: dict) -> None:
        out.append(("response.output_item.done", {"output_index": len(items), "item": item}))
        items.append(item)

    if r.reasoning:
        for piece in _pieces(r.reasoning):
            out.append(("response.reasoning_summary_text.delta", {"output_index": len(items), "summary_index": 0, "delta": piece}))
        done({"type": "reasoning", "id": f"rs-{n}", "encrypted_content": f"encrypted-{n}",
              "summary": [{"type": "summary_text", "text": r.reasoning}]})
    if r.text:
        out.append(("response.output_item.added", {"output_index": len(items), "item": {"type": "message", "id": f"item-{n}", "role": "assistant", "content": []}}))
        for piece in _pieces(r.text):
            out.append(("response.output_text.delta", {"output_index": len(items), "content_index": 0, "delta": piece}))
        done({"type": "message", "id": f"item-{n}", "role": "assistant", "content": [{"type": "output_text", "text": r.text}]})
    for i, (name, args) in enumerate(r.tools):
        call = {"type": "function_call", "id": f"fc-{n}-{i}", "call_id": f"call-{n}-{i}", "name": name, "arguments": ""}
        out.append(("response.output_item.added", {"output_index": len(items), "item": call}))
        out.append(("response.function_call_arguments.delta", {"output_index": len(items), "item_id": call["id"], "delta": _args(args)}))
        done({**call, "arguments": _args(args)})
    inp, outp, cached = r.usage
    out.append(("response.completed", {"response": {"id": f"resp-{n}", "status": "completed", "output": items, "usage": {
        "input_tokens": inp, "output_tokens": outp, "total_tokens": inp + outp,
        "input_tokens_details": {"cached_tokens": cached}, "output_tokens_details": {"reasoning_tokens": 5 if r.reasoning else 0}}}}))
    return [(name, {"type": name, **data}) for name, data in out]


def chat_events(r: Reply, n: int) -> list[tuple[str | None, Any]]:
    def chunk(delta: dict, finish: str | None = None) -> tuple[None, dict]:
        return None, {"id": f"chat-{n}", "object": "chat.completion.chunk", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}

    out = [chunk({"role": "assistant"})]
    out += [chunk({"reasoning_content": p}) for p in _pieces(r.reasoning)]
    out += [chunk({"content": p}) for p in _pieces(r.text)]
    for i, (name, args) in enumerate(r.tools):
        out.append(chunk({"tool_calls": [{"index": i, "id": f"call-{n}-{i}", "type": "function", "function": {"name": name, "arguments": ""}}]}))
        out.append(chunk({"tool_calls": [{"index": i, "function": {"arguments": _args(args)}}]}))
    out.append(chunk({}, "tool_calls" if r.tools else "stop"))
    inp, outp, cached = r.usage
    out.append((None, {"id": f"chat-{n}", "choices": [], "usage": {
        "prompt_tokens": inp, "completion_tokens": outp, "total_tokens": inp + outp,
        "prompt_tokens_details": {"cached_tokens": cached}}}))
    out.append((None, "[DONE]"))
    return out


def messages_events(r: Reply, n: int) -> list[tuple[str | None, Any]]:
    inp, outp, cached = r.usage
    out: list[tuple[str, dict]] = [("message_start", {"message": {
        "id": f"msg-{n}", "type": "message", "role": "assistant", "content": [], "model": "claude",
        "usage": {"input_tokens": inp - cached, "cache_read_input_tokens": cached, "cache_creation_input_tokens": 0, "output_tokens": 1}}})]
    blocks: list[tuple[dict, list[dict]]] = []
    if r.reasoning:
        blocks.append(({"type": "thinking", "thinking": "", "signature": ""},
                       [{"type": "thinking_delta", "thinking": p} for p in _pieces(r.reasoning)]
                       + [{"type": "signature_delta", "signature": f"signature-{n}"}]))
    if r.text:
        blocks.append(({"type": "text", "text": ""}, [{"type": "text_delta", "text": p} for p in _pieces(r.text)]))
    for i, (name, args) in enumerate(r.tools):
        blocks.append(({"type": "tool_use", "id": f"toolu_{n}_{i}", "name": name, "input": {}},
                       [{"type": "input_json_delta", "partial_json": _args(args)}]))
    for index, (start, deltas) in enumerate(blocks):
        out.append(("content_block_start", {"index": index, "content_block": start}))
        out += [("content_block_delta", {"index": index, "delta": d}) for d in deltas]
        out.append(("content_block_stop", {"index": index}))
    out.append(("message_delta", {"delta": {"stop_reason": "tool_use" if r.tools else "end_turn"}, "usage": {"output_tokens": outp}}))
    out.append(("message_stop", {}))
    return [(name, {"type": name, **data}) for name, data in out]


DIALECTS = (("/responses", responses_events), ("/chat/completions", chat_events), ("/messages", messages_events))


class FakeProvider:
    def __init__(self) -> None:
        self.script: list[Reply] = []
        self.requests: list[dict] = []
        self.escaped: list[str] = []
        self.closing = threading.Event()
        self._lock = threading.Lock()
        self._count = 0
        fake = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args: Any) -> None:
                pass

            def do_CONNECT(self) -> None:
                fake.escaped.append(f"CONNECT {self.path}")
                self._json(502, {"error": "no network in the parity harness"})

            def do_GET(self) -> None:
                fake._serve(self)

            do_POST = do_PUT = do_DELETE = do_GET

            def _json(self, status: int, body: Any, headers: dict[str, str] | None = None) -> None:
                raw = json.dumps(body).encode()
                self.send_response_only(status)
                for key, value in {"content-type": "application/json", "content-length": str(len(raw)), "connection": "close",
                                   **(headers or {})}.items():
                    self.send_header(key, value)
                self.end_headers()
                self.wfile.write(raw)
                self.close_connection = True

        self.server = Server(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.port = self.server.server_address[1]
        self.url = f"http://127.0.0.1:{self.port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def add(self, *replies: Reply | None, **kwargs: Any) -> None:
        with self._lock:
            self.script.extend(replies or [Reply(**kwargs)])

    def close(self) -> None:
        self.closing.set()
        self.server.shutdown()
        self.server.server_close()

    def _serve(self, h: Any) -> None:
        if h.path.startswith(("http://", "https://")) and not h.path.startswith(self.url):
            self.escaped.append(f"{h.command} {h.path}")
            return h._json(502, {"error": "no network in the parity harness"})
        path = h.path.removeprefix(self.url)
        body = h.rfile.read(int(h.headers.get("content-length") or 0))
        headers = []
        for key, value in h.headers.items():
            name = key.lower()
            if name in ("connection", "host"):
                continue
            if name == "accept-encoding":
                value = re.sub(r",\s+", ",", value)
            headers.append([name, "<redacted>" if name in SECRET_HEADERS else value])
        headers.sort(key=lambda pair: pair[0])
        record = {"method": h.command, "path": path, "headers": headers}
        try:
            record["body"] = body.decode()
        except UnicodeDecodeError:
            record["body_base64"] = base64.b64encode(body).decode()
        dialect = next((fn for suffix, fn in DIALECTS if path.split("?")[0].endswith(suffix)), None)
        with self._lock:
            self.requests.append(record)
            if h.command != "POST" or dialect is None:
                return h._json(404, {"error": "not scripted"})
            self._count += 1
            n = self._count
            text = body.decode(errors="replace")
            index = next((i for i, r in enumerate(self.script) if r.match is None or r.match in text), None)
            reply = self.script.pop(index) if index is not None else Reply(text="ok")
        if reply.status != 200:
            return h._json(reply.status, {"error": {"message": reply.error, "type": "scripted"}}, reply.headers)
        events = dialect(reply, n)
        h.send_response_only(200)
        h.send_header("content-type", "text/event-stream")
        h.send_header("connection", "close")
        h.end_headers()
        h.close_connection = True
        if reply.drop:
            events = events[: max(1, len(events) // 2)]
        held = False
        try:
            for name, data in events:
                line = f"event: {name}\n" if name else ""
                h.wfile.write(f"{line}data: {data if isinstance(data, str) else json.dumps(data)}\n\n".encode())
                h.wfile.flush()
                if reply.delay:
                    self.closing.wait(reply.delay)
                if reply.hold is not None and not held and "delta" in json.dumps(data) and '"role": "assistant"}' not in json.dumps(data):
                    held = True
                    while not reply.hold.wait(0.05) and not self.closing.is_set():
                        pass
        except OSError:
            pass
