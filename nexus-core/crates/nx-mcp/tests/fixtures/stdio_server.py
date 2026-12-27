"""A minimal MCP server on stdio for the tests (no SDK)."""
import json
import os
import subprocess
import sys

TOOLS = [
    {"name": "echo", "description": "Echo the text back", "annotations": {"readOnlyHint": True},
     "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}},
    {"name": "count", "description": "A number that must be one", "inputSchema": {"type": "object"},
     "outputSchema": {"type": "object", "properties": {"n": {"type": "integer"}}, "required": ["n"]}},
    {"name": "die", "description": "Exit", "inputSchema": {"type": "object"}},
]


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


if os.environ.get("MODE") == "stuck":
    TOOLS += [{"name": "sleep", "inputSchema": {"type": "object"}}, {"name": "spawn", "inputSchema": {"type": "object"}}]

print("starting", file=sys.stderr, flush=True)
for line in sys.stdin:
    request = json.loads(line)
    method, ident, params = request.get("method"), request.get("id"), request.get("params") or {}
    if method == "notifications/cancelled":
        print("cancelled", params.get("requestId"), file=sys.stderr, flush=True)
    if ident is None or method is None:
        continue
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": "s1", "method": "ping"})
        result = {"protocolVersion": params["protocolVersion"], "capabilities": {"tools": {}},
                  "serverInfo": {"name": "t", "version": "1"}, "instructions": "Test\u200b server"}
    elif method == "tools/list":
        cursor = params.get("cursor")
        result = {"tools": TOOLS[1:]} if cursor else {"tools": TOOLS[:1], "nextCursor": "2"}
    elif method == "tools/call":
        if params["name"] == "die":
            os._exit(1)
        if params["name"] == "sleep":
            continue
        if params["name"] == "spawn":
            # A grandchild that keeps running unless the whole process group is signalled.
            child = subprocess.Popen(["sleep", "60"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
            result = {"content": [{"type": "text", "text": f"pid={child.pid};"}]}
        elif params["name"] == "count":
            result = {"content": [], "structuredContent": {"n": params["arguments"].get("n", 1)}}
        else:
            text = params["arguments"]["text"] + " " + os.environ.get("GREETING", "") + str("HOME_SECRET" in os.environ)
            result = {"content": [{"type": "text", "text": text}, {"type": "image", "data": "AAAA", "mimeType": "image/png"}]}
    elif method == "resources/list":
        result = {"resources": [{"uri": "mem://a", "name": "a"}]}
    else:
        send({"jsonrpc": "2.0", "id": ident, "error": {"code": -32601, "message": "Method not found"}})
        continue
    send({"jsonrpc": "2.0", "id": ident, "result": result})
