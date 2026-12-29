"""A language server for the `lsp` scenario: Python functions found by text, no analysis. `boom` kills it."""
import json
import os
import re
import sys
import time
from pathlib import Path
from urllib.parse import unquote, urlparse

ROOT = Path()
DOCUMENTS: dict[str, str] = {}


def read() -> dict | None:
    length = 0
    while line := sys.stdin.buffer.readline().strip():
        name, _, value = line.partition(b":")
        if name.lower() == b"content-length":
            length = int(value)
    return json.loads(sys.stdin.buffer.read(length)) if length else None


def send(message: dict) -> None:
    body = json.dumps({"jsonrpc": "2.0", **message}).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()


def units(text: str) -> int:
    return len(text.encode("utf-16-le")) // 2


def span(line: int, text: str, start: int, end: int) -> dict:
    return {"start": {"line": line, "character": units(text[:start])}, "end": {"line": line, "character": units(text[:end])}}


def texts() -> dict[str, str]:
    return {p.as_uri(): DOCUMENTS.get(p.as_uri(), p.read_text()) for p in sorted(ROOT.glob("**/*.py"))}


def uses(name: str) -> list[dict]:
    return [{"uri": uri, "range": span(i, line, m.start(), m.end())} for uri, text in texts().items()
            for i, line in enumerate(text.split("\n")) for m in re.finditer(rf"\b{re.escape(name)}\b", line)]


def functions(text: str) -> list[dict]:
    return [{"name": m[1], "kind": 12, "range": span(i, line, 0, len(line)), "selectionRange": span(i, line, m.start(1), m.end(1))}
            for i, line in enumerate(text.split("\n")) if (m := re.match(r"def (\w+)", line))]


def word(params: dict) -> str:
    line = texts()[params["textDocument"]["uri"]].split("\n")[params["position"]["line"]]
    at = params["position"]["character"]
    return next((m[0] for m in re.finditer(r"\w+", line) if units(line[:m.start()]) <= at <= units(line[:m.end()])), "")


def is_definition(place: dict) -> bool:
    line = texts()[place["uri"]].split("\n")[place["range"]["start"]["line"]]
    return line.startswith("def ") and place["range"]["start"]["character"] == 4


def answer(method: str, p: dict) -> object:
    global ROOT
    if method == "initialize":
        ROOT = Path(unquote(urlparse(p["rootUri"]).path))
        return {"serverInfo": {"name": "fake-lsp", "version": "1"}, "capabilities": {
            "positionEncoding": "utf-16", "textDocumentSync": 1, "definitionProvider": True, "referencesProvider": True,
            "hoverProvider": True, "documentSymbolProvider": True, "workspaceSymbolProvider": True,
            "diagnosticProvider": {"interFileDependencies": False, "workspaceDiagnostics": False}}}
    if method == "textDocument/documentSymbol":
        return functions(texts()[p["textDocument"]["uri"]])
    if method == "workspace/symbol":
        return [{"name": f["name"], "kind": 12, "location": {"uri": uri, "range": f["selectionRange"]}}
                for uri, text in texts().items() for f in functions(text) if p["query"].lower() in f["name"].lower()]
    if method == "textDocument/diagnostic":
        return {"kind": "full", "items": [
            {"range": span(i, line, line.index("BAD"), line.index("BAD") + 3), "severity": 1, "code": "bad", "source": "fake", "message": "BAD is not allowed"}
            for i, line in enumerate(texts()[p["textDocument"]["uri"]].split("\n")) if "BAD" in line]}
    if method not in ("textDocument/definition", "textDocument/references", "textDocument/hover"):
        return None
    name = word(p)
    if name == "boom":
        # Exit code 3 without closing stdout immediately: a short-lived child in its own process group keeps the
        # write end open. Then the exit notification wins the EOF/exit race deterministically.
        if os.fork() == 0:
            os.setsid()
            time.sleep(0.5)
            os._exit(0)
        sys.exit(3)
    if method == "textDocument/hover":
        return {"contents": {"kind": "markdown", "value": f"```python\ndef {name}()\n```"}}
    found = uses(name)
    if method == "textDocument/definition":
        return [place for place in found if is_definition(place)]
    return [place for place in found if p["context"]["includeDeclaration"] or not is_definition(place)]


while (message := read()) is not None:
    method, params = message.get("method"), message.get("params") or {}
    if method == "exit":
        break
    if method == "textDocument/didOpen":
        DOCUMENTS[params["textDocument"]["uri"]] = params["textDocument"]["text"]
    elif method == "textDocument/didChange":
        DOCUMENTS[params["textDocument"]["uri"]] = params["contentChanges"][-1]["text"]
    elif method == "textDocument/didClose":
        DOCUMENTS.pop(params["textDocument"]["uri"], None)
    elif method and "id" in message:
        send({"id": message["id"], "result": answer(method, params)})
