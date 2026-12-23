"""A scripted LSP server over stdio for the client tests.

Run with `python lsp_fake_server.py`. It implements initialize/shutdown plus
test-only methods that exercise framing, cancellation, crashes, malformed
output, server requests, diagnostics, document sync and stderr.
"""
from __future__ import annotations

import asyncio
import json
import os
import signal
import subprocess
import sys


def write_all(payload: bytes) -> None:
    fd = 1
    while payload:
        written = os.write(fd, payload)
        payload = payload[written:]


def frame(message: dict) -> bytes:
    body = json.dumps(message, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    return f"Content-Length: {len(body)}\r\n\r\n".encode("ascii") + body


def send(message: dict) -> None:
    write_all(frame(message))


def notify(method: str, params) -> None:
    send({"jsonrpc": "2.0", "method": method, "params": params})


state = {
    "reader": None,
    "children": [],
    "initialize": None,
    "documents": [],
    "cancels": [],
    "stubborn": False,
    "server_requests": {},
    "server_answers": {},
    "server_answer_event": None,
}

SERVER_REQUESTS = [
    ("srv-1", "workspace/configuration", {"items": [
        {"section": "python"},
        {"section": "nested.key"},
        {"section": "missing"},
        {"scopeUri": "file:///tmp/x"},
    ]}),
    ("srv-2", "client/registerCapability", {"registrations": [
        {"id": "reg-1", "method": "workspace/didChangeWatchedFiles", "registerOptions": {}},
    ]}),
    ("srv-3", "window/workDoneProgress/create", {"token": "tok-1"}),
    ("srv-4", "workspace/diagnostic/refresh", None),
    ("srv-5", "custom/unknownMethod", {"anything": True}),
]


SPLIT_LOCK = asyncio.Lock()


async def handle_split(request_id, params):
    payload = frame({"jsonrpc": "2.0", "id": request_id, "result": {"split": True}})
    pieces = [payload[:1], payload[1:5], payload[5:20], payload[20:]]
    async with SPLIT_LOCK:
        for piece in pieces:
            if piece:
                write_all(piece)
                await asyncio.sleep(0.01)


def server_request_done() -> bool:
    return len(state["server_answers"]) == len(SERVER_REQUESTS)


async def handle_answers(request_id):
    event = state["server_answer_event"]
    assert event is not None
    try:
        await asyncio.wait_for(event.wait(), 5.0)
    except TimeoutError:
        pass
    result = {
        "answers": state["server_answers"],
        "received": [entry["id"] for entry in state["server_requests"]],
        "complete": server_request_done(),
    }
    send({"jsonrpc": "2.0", "id": request_id, "result": result})


def handle(message: dict):
    if "method" not in message:
        response_id = message.get("id")
        for entry in state["server_requests"]:
            if entry["id"] == response_id:
                entry["response"] = message
                state["server_answers"][entry["method"]] = {
                    "result": message.get("result"),
                    "error": message.get("error"),
                }
                break
        event = state["server_answer_event"]
        if event is not None and server_request_done():
            event.set()
        return

    method = message["method"]
    params = message.get("params")
    request_id = message.get("id")

    if method == "initialize":
        state["initialize"] = params
        capabilities = {}
        encoding = os.environ.get("FAKE_POSITION_ENCODING")
        if encoding:
            capabilities["positionEncoding"] = encoding
        send({"jsonrpc": "2.0", "id": request_id, "result": {
            "capabilities": capabilities,
            "serverInfo": {"name": "fake-lsp", "version": "1.0"},
        }})
        return
    if method == "initialized":
        return
    if method == "shutdown":
        send({"jsonrpc": "2.0", "id": request_id, "result": None})
        return
    if method == "exit":
        if not state["stubborn"]:
            sys.stdout.flush()
            os._exit(0)
        return
    if method == "$/cancelRequest":
        state["cancels"].append((params or {}).get("id"))
        return

    if method == "textDocument/didOpen":
        state["documents"].append({"method": method, "params": params})
        return
    if method == "textDocument/didChange":
        state["documents"].append({"method": method, "params": params})
        return
    if method == "textDocument/didClose":
        state["documents"].append({"method": method, "params": params})
        return
    if method == "workspace/didChangeConfiguration":
        state["documents"].append({"method": method, "params": params})
        return

    if method == "textDocument/diagnostic":
        send({"jsonrpc": "2.0", "id": request_id, "result": {
            "kind": "full",
            "resultId": "r1",
            "items": [{
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3}},
                "severity": 1,
                "message": f"pulled {params['textDocument']['uri']}",
            }],
        }})
        return
    if method == "workspace/diagnostic":
        send({"jsonrpc": "2.0", "id": request_id, "result": {
            "items": [{
                "uri": "file:///workspace/a.py",
                "kind": "full",
                "resultId": "r1",
                "items": [],
            }],
        }})
        return

    if method == "test/ping":
        send({"jsonrpc": "2.0", "id": request_id, "result": {"pong": params}})
        return
    if method == "test/slow":
        return
    if method == "test/cancel_log":
        send({"jsonrpc": "2.0", "id": request_id, "result": list(state["cancels"])})
        return
    if method == "test/split":
        asyncio.create_task(handle_split(request_id, params))
        return
    if method == "test/joined":
        payload = frame({"jsonrpc": "2.0", "id": request_id, "result": {"joined": True}})
        payload += frame({"jsonrpc": "2.0", "method": "test/notification", "params": {"n": 1}})
        write_all(payload)
        return
    if method == "test/crash":
        os._exit(3)
        return
    if method == "test/malformed_json":
        body = b"this is not json"
        write_all(f"Content-Length: {len(body)}\r\n\r\n".encode("ascii") + body)
        return
    if method == "test/bad_header":
        write_all(b"Content-Length: nope\r\n\r\n{}")
        return
    if method == "test/server_requests":
        state["server_requests"] = []
        state["server_answers"] = {}
        state["server_answer_event"] = asyncio.Event()
        for server_id, name, request_params in SERVER_REQUESTS:
            state["server_requests"].append({"id": server_id, "method": name, "response": None})
            entry = {"jsonrpc": "2.0", "id": server_id, "method": name}
            if request_params is not None:
                entry["params"] = request_params
            send(entry)
        send({"jsonrpc": "2.0", "id": request_id, "result": "sent"})
        return
    if method == "test/answers":
        asyncio.create_task(handle_answers(request_id))
        return
    if method == "test/notify_progress":
        notify("$/progress", {"token": "tok-1", "value": {"kind": "begin", "title": "indexing"}})
        notify("$/progress", {"token": "tok-1", "value": {"kind": "report", "message": "50%"}})
        notify("experimental/serverStatus", {"health": "ok", "quiescent": False})
        send({"jsonrpc": "2.0", "id": request_id, "result": "notified"})
        return
    if method == "test/end_progress":
        notify("$/progress", {"token": "tok-1", "value": {"kind": "end"}})
        send({"jsonrpc": "2.0", "id": request_id, "result": "ended"})
        return
    if method == "test/push":
        uri = (params or {}).get("uri")
        diags = [{
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 4}},
            "severity": 2,
            "message": "pushed diagnostic 😀",
        }]
        payload = frame({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
                         "params": {"uri": uri, "version": 2, "diagnostics": diags}})
        payload += frame({"jsonrpc": "2.0", "id": request_id, "result": "pushed"})
        write_all(payload)
        return
    if method == "test/documents":
        send({"jsonrpc": "2.0", "id": request_id, "result": list(state["documents"])})
        return
    if method == "test/stderr":
        os.write(2, b"y" * 4096)
        send({"jsonrpc": "2.0", "id": request_id, "result": "wrote"})
        return
    if method == "test/stop_reading":
        send({"jsonrpc": "2.0", "id": request_id, "result": "stopped"})
        reader = state["reader"]
        if reader is not None:
            reader.transport.pause_reading()
        return
    if method == "test/spawn_child":
        child = subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(60)"],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        state["children"].append(child)
        send({"jsonrpc": "2.0", "id": request_id, "result": {"pid": child.pid}})
        return
    if method == "test/large_then_notify":
        payload = frame({"jsonrpc": "2.0", "id": request_id, "result": {"data": "x" * 300_000}})
        payload += frame({"jsonrpc": "2.0", "method": "test/after_large", "params": {"n": 2}})
        write_all(payload)
        return
    if method == "test/ignore_exit":
        state["stubborn"] = True
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        send({"jsonrpc": "2.0", "id": request_id, "result": "stubborn"})
        return

    if request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "error": {
            "code": -32601,
            "message": f"fake server does not implement {method}",
        }})


class Reader(asyncio.Protocol):
    def connection_made(self, transport) -> None:
        self.transport = transport
        state["reader"] = self
        self.buf = bytearray()

    def data_received(self, data: bytes) -> None:
        self.buf.extend(data)
        while True:
            index = self.buf.find(b"\r\n\r\n")
            if index < 0:
                return
            header = bytes(self.buf[:index])
            length = None
            for line in header.split(b"\r\n"):
                key, sep, value = line.partition(b":")
                if sep and key.strip().lower() == b"content-length":
                    length = int(value.strip())
            if length is None:
                return
            end = index + 4 + length
            if len(self.buf) < end:
                return
            body = bytes(self.buf[index + 4:end])
            del self.buf[:end]
            handle(json.loads(body.decode("utf-8")))

    def eof_received(self):
        if state["stubborn"]:
            return False
        sys.stdout.flush()
        os._exit(0)


async def main() -> None:
    loop = asyncio.get_running_loop()
    await loop.connect_read_pipe(lambda: Reader(), sys.stdin.buffer)
    await asyncio.Future()


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except (KeyboardInterrupt, SystemExit):
        pass
