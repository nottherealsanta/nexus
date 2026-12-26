"""Runs `fixtures/browser_fixture.py` as a JSON-lines server, without the MCP SDK.

One request per line `{"id", "tool", "args"}`; one reply `{"id", "content"}`. The last argument is browser-use's flag.
"""
import importlib.util
import json
import sys
import types
from pathlib import Path


class Server:
    def __init__(self, *args):
        pass

    def tool(self):
        return lambda function: function


class Content:
    def __init__(self, **fields):
        self.__dict__.update(fields)


server = types.ModuleType("mcp.server")
server.MCPServer = Server
content = types.ModuleType("mcp_types")
content.TextContent = content.ImageContent = Content
sys.modules.update({"mcp": types.ModuleType("mcp"), "mcp.server": server, "mcp_types": content})
path = Path(__file__).parents[1] / "fixtures" / "browser_fixture.py"
spec = importlib.util.spec_from_file_location("browser_fixture", path)
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)

replies = sys.stdout
for line in sys.stdin:
    request = json.loads(line)
    args = request["args"]
    if request["tool"] == "browser_exec":
        out = fixture.browser_exec(args.get("code", ""))
    else:
        out = fixture.browser_screenshot(args.get("full", False))
    blocks = [{"type": "text", "text": out}] if isinstance(out, str) else [vars(block) for block in out]
    replies.write(json.dumps({"id": request["id"], "content": blocks}) + "\n")
    replies.flush()
