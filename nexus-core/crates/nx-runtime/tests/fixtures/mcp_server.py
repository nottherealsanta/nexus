"""A tiny newline-delimited JSON-RPC MCP server for the runtime parity fixture."""
import json
import sys

TOOLS = [
    {
        "name": "echo",
        "description": "Echo the text back, upper-cased.",
        "annotations": {"readOnlyHint": True},
        "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
    },
    {
        "name": "write_note",
        "description": "Save a note somewhere (changes state).",
        "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
    },
]


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


for line in sys.stdin:
    try:
        request = json.loads(line)
    except ValueError:
        continue
    method, ident, params = request.get("method"), request.get("id"), request.get("params") or {}
    if ident is None or method is None:
        continue
    if method == "initialize":
        result = {
            "protocolVersion": params.get("protocolVersion", "2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fixture", "version": "1"},
        }
    elif method == "ping":
        result = {}
    elif method == "tools/list":
        result = {"tools": TOOLS}
    elif method == "tools/call":
        name = params.get("name")
        arguments = params.get("arguments") or {}
        text = arguments.get("text", "")
        if name == "echo":
            result = {"content": [{"type": "text", "text": text.upper()}]}
        elif name == "write_note":
            result = {"content": [{"type": "text", "text": f"saved {text}"}]}
        else:
            send({"jsonrpc": "2.0", "id": ident, "error": {"code": -32601, "message": f"no tool {name}"}})
            continue
    else:
        send({"jsonrpc": "2.0", "id": ident, "error": {"code": -32601, "message": "Method not found"}})
        continue
    send({"jsonrpc": "2.0", "id": ident, "result": result})
