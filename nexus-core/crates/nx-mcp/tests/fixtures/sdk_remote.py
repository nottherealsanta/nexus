"""Serve `tests/fixtures/mcp_remote.py` (the Python SDK's server and OAuth provider) to the Rust tests.

argv[1] is the keyword arguments of `serve`. Prints `{"url"}`, then answers one JSON line per command on
stdin and stops at end of input.
"""
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parents[4] / "tests" / "fixtures"))
import mcp_remote

versions = []
config = mcp_remote.uvicorn.Config


def spying(app, **kwargs):
    async def spy(scope, receive, send):
        if scope["type"] == "http" and scope["path"].startswith("/mcp"):
            versions.append(dict(scope["headers"]).get(b"mcp-protocol-version", b"").decode())
        await app(scope, receive, send)

    return config(spy, **kwargs)


mcp_remote.uvicorn.Config = spying
remote = mcp_remote.serve(**json.loads(sys.argv[1]))
print(json.dumps({"url": remote.url}), flush=True)
for line in sys.stdin:
    command, provider = line.strip(), remote.provider
    if command == "expire":
        provider.access.clear()
    elif command == "revoke":
        provider.access.clear()
        provider.refresh.clear()
    elif command == "known":
        from mcp.shared.auth import OAuthClientInformationFull
        provider.clients["known"] = OAuthClientInformationFull(
            client_id="known", redirect_uris=["http://127.0.0.1:18791/callback"], token_endpoint_auth_method="none",
            scope="read", grant_types=["authorization_code", "refresh_token"], response_types=["code"])
    print(json.dumps({"registrations": getattr(provider, "registrations", 0),
                      "refreshes": getattr(provider, "refreshes", 0), "versions": versions}), flush=True)
remote.stop()
