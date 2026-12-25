"""A minimal MCP server on stdio for the tests (no SDK)."""
import json
import os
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


print("starting", file=sys.stderr, flush=True)
for line in sys.stdin:
    request = json.loads(line)
    method, ident, params = request.get("method"), request.get("id"), request.get("params") or {}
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
        if params["name"] == "count":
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
