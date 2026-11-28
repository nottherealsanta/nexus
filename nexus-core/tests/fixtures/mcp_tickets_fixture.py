"""A stdio MCP server for automation tests: `tickets` returns the JSON in $TICKETS_FILE, `fail` returns an error."""
import os
from pathlib import Path

from mcp.server import MCPServer
from mcp_types import ToolAnnotations

server = MCPServer("tickets")


@server.tool(annotations=ToolAnnotations(read_only_hint=True))
def tickets(assignee: str = "me") -> str:
    """The open tickets for an assignee, as JSON."""
    return Path(os.environ["TICKETS_FILE"]).read_text()


@server.tool(annotations=ToolAnnotations(read_only_hint=True))
def fail() -> str:
    """Always fails."""
    raise RuntimeError("the ticket service is down")


if __name__ == "__main__":
    server.run("stdio")
