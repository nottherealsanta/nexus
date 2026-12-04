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
CURRENT = ["user-tab"]
EMULATION: dict[str, dict] = {}
CLEARED: list[str] = []
WINDOW_STATE = ["minimized"]


def cdp(method, session_id=None, _response_timeout=None, **params):
    if method == "Target.getTargets":
        return {"targetInfos": [{"targetId": t, "type": "page", "title": INFO.get(t, ("", ""))[0],
                                 "url": INFO.get(t, ("", ""))[1]} for t in TABS]
                + [{"targetId": "sw", "type": "service_worker"}]}
    if method == "Target.createTarget":
        tab = f"tab-{len(TABS)}"
        TABS.append(tab)
        INFO[tab] = ("", params.get("url") or "about:blank")
        return {"targetId": tab}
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
    if method == "Emulation.setDeviceMetricsOverride":
        EMULATION[session_id or "current"] = dict(params)
        return {}
    if method == "Emulation.clearDeviceMetricsOverride":
        EMULATION.pop(session_id or "current", None)
        CLEARED.append(session_id or "current")
        return {}
    if method in ("Emulation.setTouchEmulationEnabled", "Emulation.setEmulatedMedia"):
        return {}
    if method == "Browser.getWindowForTarget":
        return {"windowId": 1, "bounds": {"left": 0, "top": 0, "width": 1000, "height": 700,
                                          "windowState": WINDOW_STATE[0]}}
    if method == "Browser.setWindowBounds":
        WINDOW_STATE[0] = params["bounds"]["windowState"]
        return {}
    if method == "Page.bringToFront":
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


def goto_url(url):
    navigate(CURRENT[0], url)


PINNED: list[str] = []


def switch_tab(tab):
    CURRENT[0] = tab
    PINNED.append(tab)


def current_tab():
    return {"targetId": CURRENT[0], "url": INFO.get(CURRENT[0], ("", ""))[1], "title": INFO.get(CURRENT[0], ("", ""))[0]}


def list_tabs():
    return [{"targetId": t, "title": INFO.get(t, ("", ""))[0], "url": INFO.get(t, ("", ""))[1]} for t in TABS]


JS_CALLS: list[str] = []  # what js() evaluated: the agent overlay's `nexus-agent` events show up here
CLICKS: list[tuple] = []


REFUSE: list[bool] = []  # non-empty: the page cancels `nexus-agent` events (the user has control)


def js(expression, target_id=None):
    JS_CALLS.append(expression)
    if REFUSE and "nexus-agent" in expression:
        return False
    if "window.innerWidth" in expression and EMULATION:
        return next(iter(EMULATION.values())).get("width", 1000)
    if "window.innerWidth" in expression:
        return 1000


def click_at_xy(x, y, button="left", clicks=1):
    """The real helper: CDP mouse events."""
    CLICKS.append((x, y))


def type_text(text):
    CLICKS.append(("type", text))


namespace: dict = {"REFUSE": REFUSE, "js": js, "click_at_xy": click_at_xy, "type_text": type_text, "JS_CALLS": JS_CALLS, "CLICKS": CLICKS, "list_tabs": list_tabs, "switch_tab": switch_tab, "current_tab": current_tab, "PINNED": PINNED, "FLAG": sys.argv[-1], "HEADLESS": HEADLESS, "new_tab": new_tab, "goto_url": goto_url, "cdp": cdp, "TABS": TABS, "ACTIVATED": ACTIVATED, "ATTACHED": ATTACHED, "navigate": navigate, "EMULATION": EMULATION, "CLEARED": CLEARED, "WINDOW_STATE": WINDOW_STATE, "INFO": INFO,
                   "slow": lambda t: globals().__setitem__("SLOW", t),
                   "page_info": lambda: {"url": "https://example.com/", "title": "Example Domain"}}


@server.tool()
def browser_exec(code: str) -> str | list[TextContent]:
    """Run Python; the namespace persists."""
    import contextlib
    import io
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        try:
            exec(code, namespace)  # noqa: S102 - test fixture
        except Exception as exc:  # noqa: BLE001 - browser-use prints the exception into its output
            print(f"{type(exc).__name__}: {exc}")
    if os.environ.get("FIXTURE_NOTE"):  # browser-use's trailing note about which browser it reached
        return [TextContent(type="text", text=out.getvalue()), TextContent(type="text", text=os.environ["FIXTURE_NOTE"])]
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
