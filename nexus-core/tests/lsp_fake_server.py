"""A scripted LSP server over stdio for the client tests.

Run with `python lsp_fake_server.py`. It implements initialize/shutdown plus
test-only methods that exercise framing, cancellation, crashes, malformed
output, server requests, diagnostics, document sync and stderr.
"""
from __future__ import annotations

import asyncio
import json
import os
import re
import signal
import subprocess
import sys
from pathlib import Path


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
    "open_docs": {},
    "doc_versions": {},
    "watched": [],
    "initialize_count": 0,
    "children": [],
    "initialize": None,
    "documents": [],
    "cancels": [],
    "lookups": [],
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


def offset_from_position(text: str, line: int, character: int) -> int:
    lines = text.split("\n")
    if line < 0:
        return 0
    if line >= len(lines):
        return len(text)
    start = sum(len(part) + 1 for part in lines[:line])
    line_text = lines[line]
    units = 0
    index = 0
    while index < len(line_text):
        size = 2 if ord(line_text[index]) > 0xFFFF else 1
        if units + size > character:
            break
        units += size
        index += 1
    return start + index


def apply_change(text: str, range_obj, new_text: str) -> str:
    if not range_obj:
        return new_text
    start = offset_from_position(text, range_obj["start"]["line"], range_obj["start"]["character"])
    end = offset_from_position(text, range_obj["end"]["line"], range_obj["end"]["character"])
    return text[:start] + new_text + text[end:]


# --- symbol lookups (only with FAKE_LOOKUP) ----------------------------------------------------------------------

LOOKUP_METHODS = {
    "textDocument/documentSymbol": "documentSymbolProvider",
    "workspace/symbol": "workspaceSymbolProvider",
    "textDocument/definition": "definitionProvider",
    "textDocument/references": "referencesProvider",
    "textDocument/implementation": "implementationProvider",
    "textDocument/hover": "hoverProvider",
}
DECLARATION = re.compile(r"^([ \t]*)(def|class)\s+(\w+)", re.MULTILINE)


def encoding() -> str:
    return os.environ.get("FAKE_POSITION_ENCODING") or "utf-16"


def sources() -> dict[str, str]:
    found = {path.resolve().as_uri(): path.read_text(encoding="utf-8")
             for path in sorted(Path.cwd().rglob("*.py"))}
    found.update(state["open_docs"])
    return found


def units(text: str) -> int:
    return len(text.encode("utf-8")) if encoding() == "utf-8" else len(text.encode("utf-16-le")) // 2


def span(text: str, start: int, end: int) -> dict:
    def position(offset: int) -> dict:
        line_start = text.rfind("\n", 0, offset) + 1
        return {"line": text.count("\n", 0, offset), "character": units(text[line_start:offset])}
    return {"start": position(start), "end": position(end)}


def word_at(params: dict) -> str | None:
    text = sources()[params["textDocument"]["uri"]]
    position = params["position"]
    line = text.split("\n")[position["line"]]
    for match in re.finditer(r"\w+", line):
        if units(line[:match.start()]) <= position["character"] < units(line[:match.end()]):
            return match.group()
    return None


def declarations(uri: str, text: str) -> list[dict]:
    """Flat SymbolInformation whose range is the whole declaration, like ty."""
    found = []
    for match in DECLARATION.finditer(text):
        indent = len(match[1])
        newline = text.find("\n", match.end())
        body = len(text) if newline < 0 else newline
        end = body
        for line in re.compile(r"^([ \t]*)\S.*$", re.MULTILINE).finditer(text, body + 1):
            if len(line[1]) <= indent:
                break
            end = line.end()
        kind = 5 if match[2] == "class" else 6 if indent else 12
        found.append({"name": match[3], "kind": kind,
                      "location": {"uri": uri, "range": span(text, match.start(2), end)}})
    return found


def occurrences(word: str, *, declared: bool | None = None) -> list[dict]:
    found = []
    for uri, text in sources().items():
        for match in re.finditer(rf"\b{word}\b", text):
            is_declaration = bool(re.search(r"\b(def|class)\s+$", text[:match.start()]))
            if declared is None or declared == is_declaration:
                found.append({"uri": uri, "range": span(text, match.start(), match.end())})
    return found


def lookup_result(method: str, params: dict):
    if method == "textDocument/documentSymbol":
        uri = params["textDocument"]["uri"]
        return declarations(uri, sources()[uri])
    if method == "workspace/symbol":
        query = params["query"].lower()
        return [item for uri, text in sources().items() for item in declarations(uri, text)
                if query in item["name"].lower()]
    word = word_at(params)
    if word is None:
        return None
    if method == "textDocument/definition":
        return occurrences(word, declared=True)
    if method == "textDocument/references":
        include = params["context"]["includeDeclaration"]
        return occurrences(word, declared=None if include else False)
    if method == "textDocument/implementation":
        return occurrences(word, declared=True)
    return {"contents": {"kind": "markdown", "value": f"type of {word}"}}


def handle_lookup(method: str, request_id, params) -> None:
    state["lookups"].append({"method": method, "params": params})
    script_path = os.environ.get("FAKE_LOOKUP_SCRIPT")
    script = {}
    if script_path and os.path.exists(script_path):
        script = json.loads(Path(script_path).read_text()).get(method, {})
    count = sum(1 for entry in state["lookups"] if entry["method"] == method)
    if script and count <= script.get("times", 10**9):
        if script.get("crash"):
            os._exit(3)
        if script.get("hang"):
            return
        if "error" in script:
            send({"jsonrpc": "2.0", "id": request_id, "error": script["error"]})
            return
        if "result" in script:
            send({"jsonrpc": "2.0", "id": request_id, "result": script["result"]})
            return
    send({"jsonrpc": "2.0", "id": request_id, "result": lookup_result(method, params)})


def after_initialized():
    if os.environ.get("FAKE_NEVER_READY"):
        notify("experimental/serverStatus", {"health": "ok", "quiescent": False})
        return
    if os.environ.get("FAKE_LOCK_WARNING"):
        notify("experimental/serverStatus", {
            "health": "warning", "quiescent": True,
            "message": "Failed to run build scripts: error: cannot update the lock file because --locked was passed to prevent this",
        })
        return
    if os.environ.get("FAKE_STATUS_DELAY"):
        async def delayed_status():
            notify("experimental/serverStatus", {"health": "ok", "quiescent": False})
            await asyncio.sleep(float(os.environ.get("FAKE_STATUS_DELAY", "0.1")))
            notify("experimental/serverStatus", {"health": "ok", "quiescent": True})
        asyncio.create_task(delayed_status())
        return
    if os.environ.get("FAKE_STATUS_OK"):
        notify("experimental/serverStatus", {"health": "ok", "quiescent": True})
        return
    if os.environ.get("FAKE_PROGRESS_DELAY"):
        async def delayed_progress():
            await asyncio.sleep(0.05)
            notify("$/progress", {"token": "tok-1", "value": {"kind": "begin", "title": "indexing"}})
            await asyncio.sleep(float(os.environ.get("FAKE_PROGRESS_DELAY", "0.1")))
            notify("$/progress", {"token": "tok-1", "value": {"kind": "end"}})
        asyncio.create_task(delayed_progress())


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
        if os.environ.get("FAKE_CRASH_INIT"):
            os._exit(7)
        state["initialize_count"] += 1
        state["initialize"] = params
        capabilities = {}
        encoding = os.environ.get("FAKE_POSITION_ENCODING")
        if encoding:
            capabilities["positionEncoding"] = encoding
        if os.environ.get("FAKE_LOOKUP"):
            missing = os.environ.get("FAKE_MISSING", "").split(",")
            for name in (*LOOKUP_METHODS.values(), "diagnosticProvider"):
                if name not in missing:
                    capabilities[name] = True
        result = {"jsonrpc": "2.0", "id": request_id, "result": {
            "capabilities": capabilities,
            "serverInfo": {"name": "fake-lsp", "version": "1.0"},
        }}
        delay = float(os.environ.get("FAKE_INIT_DELAY", "0") or 0)
        if delay:
            async def delayed_initialize():
                await asyncio.sleep(delay)
                send(result)
            asyncio.create_task(delayed_initialize())
        else:
            send(result)
        return
    if method == "initialized":
        after_initialized()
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
        document = params["textDocument"]
        if os.environ.get("FAKE_PUSH_DIAGNOSTICS"):
            notify("textDocument/publishDiagnostics", {
                "uri": document["uri"], "version": document["version"],
                "diagnostics": [{"range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 1}},
                                 "severity": 2, "message": "pushed on open"}]})
        state["open_docs"][document["uri"]] = document["text"]
        state["doc_versions"][document["uri"]] = document["version"]
        return
    if method == "textDocument/didChange":
        state["documents"].append({"method": method, "params": params})
        document = params["textDocument"]
        text = state["open_docs"].get(document["uri"], "")
        for change in params.get("contentChanges", []):
            text = apply_change(text, change.get("range"), change.get("text", ""))
        state["open_docs"][document["uri"]] = text
        state["doc_versions"][document["uri"]] = document["version"]
        return
    if method == "textDocument/didClose":
        state["documents"].append({"method": method, "params": params})
        state["open_docs"].pop(params["textDocument"]["uri"], None)
        return
    if method == "workspace/didChangeWatchedFiles":
        state["watched"].extend(params.get("changes", []))
        return
    if method == "workspace/didChangeConfiguration":
        state["documents"].append({"method": method, "params": params})
        return

    if method in LOOKUP_METHODS and os.environ.get("FAKE_LOOKUP"):
        handle_lookup(method, request_id, params)
        return
    if method == "test/lookups":
        send({"jsonrpc": "2.0", "id": request_id, "result": state["lookups"]})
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
    if method == "test/get_document":
        uri = (params or {}).get("uri")
        send({"jsonrpc": "2.0", "id": request_id, "result": {
            "text": state["open_docs"].get(uri),
            "version": state["doc_versions"].get(uri),
        }})
        return
    if method == "test/watched":
        send({"jsonrpc": "2.0", "id": request_id, "result": list(state["watched"])})
        return
    if method == "test/initialize_count":
        send({"jsonrpc": "2.0", "id": request_id, "result": state["initialize_count"]})
        return
    if method == "test/initialize":
        send({"jsonrpc": "2.0", "id": request_id, "result": state["initialize"]})
        return
    if method == "test/env":
        name = (params or {}).get("name")
        send({"jsonrpc": "2.0", "id": request_id, "result": os.environ.get(name)})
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
    if "--version" in sys.argv:
        print("fake-lsp 1.0.0")
        sys.exit(0)
    try:
        asyncio.run(main())
    except (KeyboardInterrupt, SystemExit):
        pass
