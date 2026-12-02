"""A stand-in for browser-use 1.0.2's stdio server: browser_exec and browser_screenshot, no browser.

`FLAG` in the browser_exec namespace is the flag Nexus started it with (`--mcp` or `--cli-mcp`).
"""
import base64
import os
import sys

from mcp.server import MCPServer
from mcp_types import ImageContent, TextContent

server = MCPServer("browser-fixture")
HEADLESS = os.environ.get("NEXUS_BROWSER_HEADLESS")
TABS = ["user-tab"]  # a tab that was open before any session


INFO = {"user-tab": ("User tab", "https://user.example/")}
ACTIVATED: list[str] = []  # Target.activateTarget calls: a preview must never add to this
ATTACHED: list[str] = []


def cdp(method, session_id=None, _response_timeout=None, **params):
    if method == "Target.getTargets":
        return {"targetInfos": [{"targetId": t, "type": "page", "title": INFO.get(t, ("", ""))[0],
                                 "url": INFO.get(t, ("", ""))[1]} for t in TABS]
                + [{"targetId": "sw", "type": "service_worker"}]}
    if method == "Target.closeTarget":
        TABS.remove(params["targetId"])
        return {"success": True}
    if method == "Target.activateTarget":
        ACTIVATED.append(params["targetId"])
        return {}
    if method == "Target.attachToTarget":
        ATTACHED.append(params["targetId"])
        return {"sessionId": "sess-" + params["targetId"]}
    if method == "Target.detachFromTarget":
        return {}
    if method == "Page.captureScreenshot":
        if SLOW:
            import time
            time.sleep(SLOW)
        return {"data": base64.b64encode(b"\x89PNG\r\n\x1a\n" + session_id.encode()).decode()}


SLOW = 0.0


def new_tab(url):
    tab = f"tab-{len(TABS)}"
    TABS.append(tab)
    INFO[tab] = (f"Title of {url}", url)


def navigate(tab, url):
    INFO[tab] = (f"Title of {url}", url)


namespace: dict = {"FLAG": sys.argv[-1], "HEADLESS": HEADLESS, "new_tab": new_tab, "cdp": cdp, "TABS": TABS, "ACTIVATED": ACTIVATED, "ATTACHED": ATTACHED, "navigate": navigate,
                   "slow": lambda t: globals().__setitem__("SLOW", t),
                   "page_info": lambda: {"url": "https://example.com/", "title": "Example Domain"}}


@server.tool()
def browser_exec(code: str) -> str:
    """Run Python; the namespace persists."""
    import contextlib
    import io
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        exec(code, namespace)  # noqa: S102 - test fixture
    return out.getvalue()


@server.tool()
def browser_screenshot(full: bool = False) -> list[TextContent | ImageContent]:
    """Return a tiny PNG."""
    png = base64.b64encode(b"\x89PNG\r\n\x1a\n" + b"x" * 40).decode()
    return [ImageContent(type="image", data=png, mime_type="image/png")]


@server.tool()
def browser_login(force: bool = False) -> str:
    """Upstream still offers this; Nexus must not."""
    return "signed in"


if __name__ == "__main__":
    server.run("stdio")
