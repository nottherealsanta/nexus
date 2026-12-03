"""62.4/62.5 real run (no model calls): Core + Chrome for Testing with the Nexus extension, driven over CDP.

Run from nexus-core:  NEXUS10_HOME=$(mktemp -d) uv run python ../reports/62.4/real_run.py
Core serves over real HTTP (the extension's service worker connects to it); the browser is the 62.1 spike's Chrome for
Testing standing in for Nexus Chromium; the user's own Chrome is never touched. The model is a scripted provider.
Everything the user would do in the extension (toolbar action, hovering, clicking, typing, Send) is done with CDP input.
"""
import asyncio
import base64
import http.server
import json
import os
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

import httpx
import uvicorn

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent.parent / "nexus-core" / "tests"))
from conftest import remembering  # noqa: E402
from test_mcp import Scripted  # noqa: E402

from nexus import browser_launcher  # noqa: E402
from nexus import runtime as rt_module  # noqa: E402
from nexus.llmhub.types import Text  # noqa: E402
from nexus.server import build_app, make_runtime  # noqa: E402
from nexus.store import Store  # noqa: E402

CFT = Path("/tmp/nexus-spike-62/downloads/cft/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing")
CORE_PORT, PAGE_PORT = 9341, 9342
PAGE = b"""<!doctype html><title>Checkout demo</title><body style="font:16px sans-serif;margin:40px">
<h1>Checkout</h1><p id=intro>Review your order before paying.</p>
<button id=pay style="padding:12px 24px;font-size:18px">Pay now</button>
<input name=email placeholder="Email address" style="padding:8px;margin-left:12px">
<p style="margin-top:120px">Footer text that is far from the button.</p>
<script>window.clicked=0;document.getElementById('pay').addEventListener('click',()=>{window.clicked++})</script></body>"""


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("content-type", "text/html")
        self.end_headers()
        self.wfile.write(PAGE)

    def log_message(self, *a):
        pass


def frontmost() -> str:
    try:
        return subprocess.run(["osascript", "-e", 'tell application "System Events" to get name of first process whose frontmost is true'],
                              capture_output=True, text=True, timeout=5).stdout.strip()
    except Exception as exc:  # noqa: BLE001
        return f"? ({exc})"


async def main() -> None:
    out = HERE
    home = Path(os.environ["NEXUS10_HOME"])
    assert str(home).startswith(("/tmp", "/var/folders", "/private")), "use a scratch NEXUS10_HOME"
    work = Path(tempfile.mkdtemp(prefix="nexus-624-"))
    threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", PAGE_PORT), Handler).serve_forever, daemon=True).start()
    headless = os.environ.get("MODE", "headless") == "headless"
    browser_launcher.headless = lambda: headless
    browser_launcher.find_browser = lambda: ("Chrome for Testing (stand-in)", CFT, True)  # True: loads the extension
    provider = Scripted()
    provider.replies = [[Text("noted")] for _ in range(5)]
    rt_module.provider_for = lambda ref: (provider, ref.partition("/")[2])
    rt = make_runtime(remembering(Store(work / "nexus.db"), "scripted/m"))
    url = f"http://127.0.0.1:{CORE_PORT}"
    app = build_app(rt, token="main-token", url=url)
    server = uvicorn.Server(uvicorn.Config(app, host="127.0.0.1", port=CORE_PORT, log_level="warning"))
    serving = asyncio.create_task(server.serve())
    await asyncio.sleep(1)
    client = httpx.AsyncClient(base_url=url, headers={"authorization": "Bearer main-token"}, timeout=30)
    (work / "proj").mkdir()
    sid = (await client.post("/api/session", json={"directory": str(work / "proj")})).json()["id"]
    await client.patch(f"/api/session/{sid}", json={"title": "Fix the checkout flow"})

    before = frontmost()
    first = await rt._browser_call(sid, "browser_exec", {"code": f"new_tab('http://127.0.0.1:{PAGE_PORT}/')\nwait_for_load()\nprint(js('document.title'))"})
    after = frontmost()
    print("frontmost before/after launch:", repr(before), "->", repr(after))
    nexus = rt.browser.nexus
    cdp = nexus.launched.cdp
    print("window", nexus.window_state, "headless", nexus.launched.headless, "extension", nexus.extension)
    config = json.loads((home / "browser" / "extension" / "config.json").read_text())
    print("config.json keys", sorted(config), "mode", oct((home / "browser" / "extension" / "config.json").stat().st_mode & 0o777),
          "token is main token:", config["token"] == "main-token")
    for _ in range(100):
        if rt.browser.ext.connected:
            break
        await asyncio.sleep(0.2)
    print("extension connected:", rt.browser.ext.connected, "| GET /api/browser extension_connected:",
          (await client.get("/api/browser")).json()["extension_connected"])

    async def session_of(target):
        s = (await cdp.send("Target.attachToTarget", {"targetId": target, "flatten": True}))["sessionId"]
        return s

    async def ev(target, expr, **kw):
        s = await session_of(target)
        try:
            r = await cdp.send("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True, **kw}, session_id=s)
        finally:
            await cdp.send("Target.detachFromTarget", {"sessionId": s})
        return r.get("result", {}).get("value")

    tabs = (await client.get("/api/browser/tabs")).json()["tabs"]
    owned = tabs[0]["id"]
    # an unowned page: created by Core itself, no session owns it
    unowned = (await cdp.send("Target.createTarget", {"url": f"http://127.0.0.1:{PAGE_PORT}/?unowned", "background": True}))["targetId"]
    await cdp.focus(unowned)
    await asyncio.sleep(2.5)
    print("show:", (await client.post("/api/browser/show", json={"tab": owned})).status_code, nexus.window_state)
    await asyncio.sleep(1)
    print("overlay host on owned tab  :", await ev(owned, "!!document.querySelector('nexus-overlay')"))
    print("overlay host on unowned tab:", await ev(unowned, "!!document.querySelector('nexus-overlay')"))

    async def shadow_text(target, cls):
        s = await session_of(target)
        try:
            tree = (await cdp.send("DOM.getDocument", {"depth": -1, "pierce": True}, session_id=s))["root"]

            def walk(n):
                attrs = dict(zip(n.get("attributes", [])[::2], n.get("attributes", [])[1::2]))
                if cls in attrs.get("class", "").split():
                    return n
                for c in [*n.get("children", []), *n.get("shadowRoots", [])]:
                    if (f := walk(c)):
                        return f
            node = walk(tree)
            if node is None:
                return None
            return (await cdp.send("DOM.getOuterHTML", {"nodeId": node["nodeId"]}, session_id=s))["outerHTML"]
        finally:
            await cdp.send("Target.detachFromTarget", {"sessionId": s})

    print("label:", await shadow_text(owned, "label"))
    await cdp.send("Page.bringToFront", session_id=await session_of(owned)) if False else None

    async def shot(target, name):
        s = await session_of(target)
        try:
            r = await cdp.send("Page.captureScreenshot", {"format": "png"}, session_id=s, timeout=10 if headless else 3)
        except TimeoutError:
            print("screenshot of a headed window timed out (a known limit of this machine's headed window; see report)")
            return
        finally:
            await cdp.send("Target.detachFromTarget", {"sessionId": s})
        (out / name).write_bytes(base64.b64decode(r["data"]))
        print("saved", name)

    await shot(owned, "overlay-label.png")
    # the agent clicks the button: the cursor and ripple show, and the page still gets exactly one click
    await rt._browser_call(sid, "browser_exec", {"code": "r = js(\"JSON.stringify(document.getElementById('pay').getBoundingClientRect())\")\nimport json\nb = json.loads(r)\nclick_at_xy(b['x'] + b['width']/2, b['y'] + b['height']/2)\nprint('clicked', js('window.clicked'))"})
    await asyncio.sleep(0.45)
    await shot(owned, "agent-cursor-ripple.png")
    print("page click count after agent click:", await ev(owned, "window.clicked"))
    print("globals left by Nexus in the agent namespace:", (await rt._browser_call(sid, "browser_exec", {"code": "print(sorted(k for k in globals() if k.startswith('_nexus')))"}))[-80:].strip())
    if headless:
        # browser_screenshot hides the overlay around the capture: save what the agent receives
        result = await rt._browser_call(sid, "browser_screenshot", {})
        arts = (await client.get(f"/api/session/{sid}/artifact")).json()
        arts = (await client.get(f"/api/session/{sid}/artifact")).json()
        arts = arts if isinstance(arts, list) else arts.get("artifacts", [])
        shot_art = next(a for a in arts if "screenshot" in json.dumps(a))
        got = await client.get(f"/api/artifact/{shot_art['id']}")
        (out / "browser-screenshot-no-overlay.png").write_bytes(got.content)
        print("browser_screenshot artifact saved:", got.status_code, len(got.content), "(the agent's screenshot; the label must be absent)")
    # overlay survives a cross-origin navigation (the target id is stable)
    await rt._browser_call(sid, "browser_exec", {"code": f"goto_url('http://localhost:{PAGE_PORT}/')\nwait_for_load()\nprint(js('location.origin'))"})
    await asyncio.sleep(2)
    print("overlay after cross-origin navigation:", await ev(owned, "!!document.querySelector('nexus-overlay')"))
    await rt._browser_call(sid, "browser_exec", {"code": f"goto_url('http://127.0.0.1:{PAGE_PORT}/')\nwait_for_load()"})
    await asyncio.sleep(2)

    # show / hide
    print("MODE", "headless" if headless else "headed (window checks only: a headed window's screenshots hang here)")
    print("hide:", (await client.post("/api/browser/hide")).status_code, nexus.window_state)
    print("show unowned tab:", (await client.post("/api/browser/show", json={"tab": unowned})).status_code)
    print("show:", (await client.post("/api/browser/show", json={"tab": owned})).status_code, nexus.window_state)
    await asyncio.sleep(1)
    if not headless:
        print("hide:", (await client.post("/api/browser/hide")).status_code, nexus.window_state)
        bounds = await cdp.send("Browser.getWindowForTarget", {"targetId": owned})
        print("window bounds state after hide:", bounds["bounds"]["windowState"])
        await rt.shutdown(); server.should_exit = True; await serving
        return

    # inspect mode, scripted with real input events
    await cdp.send("Target.activateTarget", {"targetId": owned})  # captureVisibleTab shows the window's active tab
    ws = None
    for t in (await cdp.send("Target.getTargets"))["targetInfos"]:
        if t["type"] != "service_worker":
            continue
        sess = (await cdp.send("Target.attachToTarget", {"targetId": t["targetId"], "flatten": True}))["sessionId"]
        name = (await cdp.send("Runtime.evaluate", {"expression": "chrome.runtime.getManifest().name"}, session_id=sess)).get("result", {}).get("value")
        if name == "Nexus":
            ws = sess
            break
    assert ws, "the Nexus extension's service worker"
    r = await cdp.send("Runtime.evaluate", {"expression": f"chrome.debugger.getTargets().then(async l => {{ const t = l.find(x => x.id === '{owned}'); await chrome.tabs.sendMessage(t.tabId, {{type: 'inspect', toggle: true}}); return [t.tabId, t.id === '{owned}'] }})",
                                        "awaitPromise": True, "returnByValue": True}, session_id=ws)
    r2 = await cdp.send("Runtime.evaluate", {"expression": f"chrome.debugger.getTargets().then(async l => {{ const t = l.find(x => x.id === '{owned}'); const tab = await chrome.tabs.get(t.tabId); try {{ const u = await chrome.tabs.captureVisibleTab(tab.windowId, {{format: 'png'}}); return 'ok ' + u.length }} catch (e) {{ return 'ERR ' + e.message + ' active=' + tab.active }} }})",
                                         "awaitPromise": True, "returnByValue": True}, session_id=ws)
    print("captureVisibleTab probe:", r2.get("result", {}).get("value"))
    print("toolbar action stand-in (worker -> content script):", r.get("result", {}).get("value"), r.get("exceptionDetails", {}).get("exception", {}).get("description", ""))
    await asyncio.sleep(0.5)
    page_session = await session_of(owned)
    await cdp.send("Emulation.setFocusEmulationEnabled", {"enabled": True}, session_id=page_session)
    cdp.listeners.append(lambda m: print("  PAGE", m["method"], json.dumps(m["params"])[:400]) if m["method"] in ("Runtime.exceptionThrown",) else (print("  CONSOLE", json.dumps(m["params"]["args"])[:300]) if m["method"] == "Runtime.consoleAPICalled" else None))
    await cdp.send("Runtime.enable", session_id=page_session)

    async def mouse(kind, x, y, **kw):
        await cdp.send("Input.dispatchMouseEvent", {"type": kind, "x": x, "y": y, "button": "left", "clickCount": 1, **kw}, session_id=page_session)

    b = json.loads(await ev(owned, "JSON.stringify(document.getElementById('pay').getBoundingClientRect())"))
    px, py = b["x"] + b["width"] / 2, b["y"] + b["height"] / 2
    await mouse("mouseMoved", px, py)
    await asyncio.sleep(0.2)
    await shot(owned, "inspect-hover.png")
    await mouse("mousePressed", px, py)
    await mouse("mouseReleased", px, py)
    # a dragged region over the intro text
    await mouse("mouseMoved", 30, 60)
    await mouse("mousePressed", 30, 60)
    for k in range(1, 6):
        await mouse("mouseMoved", 30 + k * 50, 60 + k * 10, buttons=1)
    await mouse("mouseReleased", 280, 110)
    await asyncio.sleep(0.3)
    await shot(owned, "inspect-pins.png")
    print("page click count (inspect must swallow clicks):", await ev(owned, "window.clicked"))

    async def shadow_node(cls, index=0):
        tree = (await cdp.send("DOM.getDocument", {"depth": -1, "pierce": True}, session_id=page_session))["root"]
        found = []

        def walk(n):
            attrs = dict(zip(n.get("attributes", [])[::2], n.get("attributes", [])[1::2]))
            if (cls == "input" and attrs.get("placeholder") == "What about this?") or (cls != "input" and cls in attrs.get("class", "").split()):
                found.append(n)
            for c in [*n.get("children", []), *n.get("shadowRoots", [])]:
                walk(c)
        walk(tree)
        return found[index]

    async def type_into(index, text):
        node = await shadow_node("input", index)
        await cdp.send("DOM.focus", {"nodeId": node["nodeId"]}, session_id=page_session)
        await cdp.send("Input.insertText", {"text": text}, session_id=page_session)

    await type_into(0, "Make this button green and label it Place order")
    await type_into(1, "Typo in this sentence")
    await shot(owned, "inspect-panel.png")
    go = await shadow_node("go")
    box = (await cdp.send("DOM.getBoxModel", {"nodeId": go["nodeId"]}, session_id=page_session))["model"]["content"]
    gx, gy = (box[0] + box[4]) / 2, (box[1] + box[5]) / 2
    await mouse("mouseMoved", gx, gy)
    await mouse("mousePressed", gx, gy)
    await mouse("mouseReleased", gx, gy)
    for _ in range(100):
        msgs = (await client.get(f"/api/session/{sid}/message")).json()
        if any(m.get("origin") == "browser" for m in msgs):
            break
        await asyncio.sleep(0.2)
    await asyncio.sleep(0.5)
    await shot(owned, "inspect-sent-toast.png")
    msgs = (await client.get(f"/api/session/{sid}/message")).json()
    for m in msgs:
        if m.get("origin") == "browser":
            print("USER MESSAGE origin=browser:")
            for part in m["parts"]:
                if part["type"] == "text":
                    print("  text:", part["text"].replace("\n", "\n        "))
                else:
                    print("  part:", {k: (str(v)[:80]) for k, v in part.items()})
                    ref = part.get("url") or part.get("path") or part.get("artifact") or ""
                    if ref:
                        got = await client.get(ref if str(ref).startswith("/") else f"/api/artifact/{ref}")
                        print("  fetched", ref, got.status_code, got.headers.get("content-type"), len(got.content))
                        if got.status_code == 200:
                            (out / "comment-crop.png").write_bytes(got.content)
    print("reply from scripted model:", [str(m.get("parts"))[:60] for m in msgs if m["role"] == "assistant"][:1])
    print("overlay label after send:", (await shadow_text(owned, "txt")))

    # ---- 62.6 take control ----
    ctl = []
    real_publish = rt.bus.publish

    def spy(kind, data=None, **kw):
        if kind in ("browser.control", "permission.asked", "permission.replied"):
            ctl.append((kind, data))
        return real_publish(kind, data, **kw)
    rt.bus.publish = spy

    async def click_node(cls, index):
        node = await shadow_node(cls, index)
        box = (await cdp.send("DOM.getBoxModel", {"nodeId": node["nodeId"]}, session_id=page_session))["model"]["content"]
        x, y = (box[0] + box[4]) / 2, (box[1] + box[5]) / 2
        await mouse("mouseMoved", x, y)
        await mouse("mousePressed", x, y)
        await mouse("mouseReleased", x, y)

    async def wait_for(cond, what, seconds=15):
        for _ in range(int(seconds * 20)):
            if cond():
                return
            await asyncio.sleep(0.05)
        raise SystemExit("timed out waiting for " + what)

    clicks_before = await ev(owned, "window.clicked")
    await click_node("btn", 1)  # "Take control" on the label, with a real mouse click
    await wait_for(lambda: rt.browser.control, "take control")
    await asyncio.sleep(1.2)
    print("took control via the extension click:", [(k, d["controller"]) for k, d in ctl if k == "browser.control"])
    print("page got that click?", await ev(owned, "window.clicked") != clicks_before, "(must be False: the label swallowed it)")
    print("banner:", await shadow_text(owned, "banner"))
    print("tabs API control:", [t["control"]["controller"] for t in (await client.get("/api/browser/tabs")).json()["tabs"] if t["id"] == owned])
    await shot(owned, "control-you-have-control.png")
    task = asyncio.create_task(rt._browser_call(sid, "browser_exec", {"code": "click_at_xy(50, 50)\nprint('agent ran')"}, "call_ctl"))
    await wait_for(lambda: rt.pending_approvals(sid), "the Hand the browser back? card")
    card = rt.pending_approvals(sid)[0]
    print("card:", {k: card[k] for k in ("title", "reason", "tool", "call_id", "grant", "grantable", "args")})
    await asyncio.sleep(1.5)
    print("agent call waiting:", not task.done(), "| banner:", await shadow_text(owned, "banner"))
    await shot(owned, "control-agent-wants-back.png")
    await click_node("btn", 2)  # "Hand back" in the banner, real mouse click
    result = await asyncio.wait_for(task, 20)
    print("call result starts:", result.strip().splitlines()[0][:160])
    print("agent ran:", "agent ran" in result, "| control now:", rt.browser.control)
    print("card replied:", [d for k, d in ctl if k == "permission.replied"][-1])
    # an agent action is refused while the user holds the tab (the pre-call wait is the main guard; this is the mid-call one)
    ctl.clear()
    await asyncio.sleep(2)  # a click within 1.5 s of an agent action counts as the agent's, by design
    await click_node("btn", 1)
    await wait_for(lambda: rt.browser.control, "take control again")
    await asyncio.sleep(1.2)
    refuse = await rt.browser.nexus.connections["shared"].call("browser_exec", {"code": "try:\n    click_at_xy(60, 60)\nexcept Exception as e:\n    print('REFUSED', e)"})
    from nexus import browser as B
    print("mid-call action while user controls:", B._output(refuse).strip()[:140])
    # idle: input keeps control, silence hands it back (short test timeouts)
    rt.browser.control_idle, rt.browser.control_countdown = 6.0, 4.0
    for _ in range(4):  # the user keeps working for ~8 s: control must stay
        await mouse("mouseMoved", 400 + _ * 20, 300)
        await asyncio.sleep(2)
    print("still the user's after 8 s of input (idle limit 6 s):", bool(rt.browser.control))
    task = asyncio.create_task(rt._browser_call(sid, "browser_exec", {"code": "print('agent ran after idle')"}, "call_idle"))
    await wait_for(lambda: rt.pending_approvals(sid), "the card (idle)")
    await asyncio.sleep(1.2)
    print("countdown banner:", await shadow_text(owned, "banner"))
    await shot(owned, "control-idle-countdown.png")
    result = await asyncio.wait_for(task, 20)
    print("call result starts:", result.strip().splitlines()[0][:170])
    print("card replied:", [d for k, d in ctl if k == "permission.replied"][-1], "| control now:", rt.browser.control)
    await asyncio.sleep(1.2)
    print("banner after idle release:", await shadow_text(owned, "banner"))
    print("hide:", (await client.post("/api/browser/hide")).status_code, nexus.window_state)
    await rt.shutdown()
    server.should_exit = True
    await serving


asyncio.run(main())
