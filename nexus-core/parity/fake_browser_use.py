"""browser-use's stdio server for the `browser` scenario: tabs in a dict, no browser. The scenario installs it as `uvx`."""
import base64
import contextlib
import io
import json
import sys

TABS = {"user-tab": ("User tab", "https://user.example/")}
CURRENT = ["user-tab"]


def cdp(method, session_id=None, _response_timeout=None, **params):
    if method == "Target.getTargets":
        return {"targetInfos": [{"targetId": t, "type": "page", "title": title, "url": url} for t, (title, url) in TABS.items()]}
    if method == "Target.closeTarget":
        TABS.pop(params["targetId"])
        return {"success": True}
    if method == "Target.attachToTarget":
        return {"sessionId": "session-" + params["targetId"]}
    if method == "Page.captureScreenshot":
        return {"data": base64.b64encode(b"\x89PNG\r\n\x1a\n" + session_id.encode()).decode()}
    return {}


def new_tab(url):
    CURRENT[0] = f"tab-{len(TABS)}"
    TABS[CURRENT[0]] = (f"Title of {url}", url)
    return CURRENT[0]


def goto_url(url):
    TABS[CURRENT[0]] = (f"Title of {url}", url)


def switch_tab(tab):
    CURRENT[0] = tab


def current_tab():
    title, url = TABS[CURRENT[0]]
    return {"targetId": CURRENT[0], "title": title, "url": url}


def page_info():
    title, url = TABS[CURRENT[0]]
    return {"title": title, "url": url}


def js(expression, target_id=None):
    return 1000 if "window.innerWidth" in expression else None


NAMESPACE = {f.__name__: f for f in (cdp, new_tab, goto_url, switch_tab, current_tab, page_info, js)}
NAMESPACE |= {"list_tabs": lambda: [{"targetId": t, "title": title, "url": url} for t, (title, url) in TABS.items()],
              "click_at_xy": lambda x, y, **_: None, "type_text": lambda text: None}
TOOLS = [
    {"name": "browser_exec", "description": "Run Python in the browser.",
     "inputSchema": {"type": "object", "properties": {"code": {"type": "string"}}, "required": ["code"]}},
    {"name": "browser_screenshot", "description": "Take a screenshot.",
     "inputSchema": {"type": "object", "properties": {"full": {"type": "boolean"}, "max_dim": {"type": "integer"}}}},
]


def run(code: str) -> str:
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        try:
            exec(code, NAMESPACE)  # noqa: S102 - test stand-in
        except Exception as error:  # noqa: BLE001 - browser-use prints it into the output
            print(f"{type(error).__name__}: {error}")
    return out.getvalue()


def answer(method: str, p: dict) -> dict | None:
    if method == "initialize":
        return {"protocolVersion": p["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "browser-use", "version": "1"}}
    if method == "tools/list":
        return {"tools": TOOLS}
    if method != "tools/call":
        return None
    if p["name"] == "browser_exec":
        return {"content": [{"type": "text", "text": run(p["arguments"]["code"])}]}
    png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="
    return {"content": [{"type": "image", "data": png, "mimeType": "image/png"}]}


for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message or "method" not in message:
        continue
    result = answer(message["method"], message.get("params") or {})
    reply = {"result": result} if result is not None else {"error": {"code": -32601, "message": "no"}}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], **reply}), file=sys.__stdout__, flush=True)
