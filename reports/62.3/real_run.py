"""62.3 real run (no model): one session drives Nexus Chromium and a stand-in "user's Chrome" at the same time.

Run from nexus-core:  NEXUS10_HOME=<scratch> uv run python ../reports/62.3/real_run.py
The stand-in Chrome is Chrome for Testing from the 62.1 spike with a temp profile and --remote-debugging-port;
the user's real Chrome is never touched. The Chrome approval is answered programmatically through Runtime.reply.
"""
import asyncio
import json
import os
import subprocess
import tempfile
import time
from pathlib import Path

import httpx

from nexus import browser_launcher
from nexus import runtime as rt_module
from nexus.llmhub.types import ToolCall
from nexus.server import build_app, make_runtime
from nexus.store import Store

CFT = Path("/tmp/nexus-spike-62/downloads/cft/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing")
PORT = 9339


async def main() -> None:
    home = Path(os.environ["NEXUS10_HOME"])
    assert home.is_relative_to(Path(tempfile.gettempdir()).resolve()) or home.is_relative_to(Path(tempfile.gettempdir())), "use a scratch NEXUS10_HOME"
    work = Path(tempfile.mkdtemp(prefix="nexus-623-"))
    # The "user's Chrome": a separate Chromium with remote debugging, headless, temp profile.
    standin = subprocess.Popen([str(CFT), f"--user-data-dir={work/'user-profile'}", f"--remote-debugging-port={PORT}",
                                "--headless=new", "--no-first-run", "--no-startup-window", "about:blank"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(100):
        try:
            httpx.get(f"http://127.0.0.1:{PORT}/json/version", timeout=1).raise_for_status()
            break
        except Exception:
            await asyncio.sleep(0.2)
    # Nexus Chromium: Core launches the same binary itself (never the real /Applications Chrome), headless.
    browser_launcher.find_browser = lambda: ("Chrome for Testing (stand-in)", CFT, False)
    browser_launcher.headless = lambda: True

    rt = make_runtime(Store(work / "nexus.db"))
    app = build_app(rt, token="t", url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test", headers={"authorization": "Bearer t"})
    (work / "proj").mkdir()
    rt.browser.chrome.extra_env = {"BU_CDP_URL": f"http://127.0.0.1:{PORT}"}  # where `--cli-mcp` finds the stand-in Chrome
    sid = (await client.post("/api/session", json={"directory": str(work / "proj")})).json()["id"]
    print("session", sid, "permission", rt.session(sid).permission)

    async def run(args: dict) -> str:
        call = ToolCall("c", "browser_exec", json.dumps(args))
        approve = asyncio.create_task(rt._approve(sid, call, args))
        if args.get("browser") == "chrome" and not rt.chrome_allowed(sid):
            while not rt.pending_approvals(sid):
                await asyncio.sleep(0.05)
            pending = rt.pending_approvals(sid)[0]
            print("  permission.asked:", {k: pending[k] for k in ("tool", "title", "reason", "grant")})
            rt.reply(sid, pending["id"], True, scope="session")
        assert await approve is True
        return await rt._browser_call(sid, "browser_exec", args)

    page = ("import json\nnew_tab('data:text/html,<title>{t}</title><h1>{t}</h1>')\nwait_for_load()\n"
            "print('{t}', json.dumps(js('document.title')))")
    started = time.monotonic()
    nexus, chrome = await asyncio.gather(
        run({"code": page.format(t="NEXUS-PAGE")}),
        run({"code": page.format(t="USER-CHROME-PAGE"), "browser": "chrome", "reason": "check the stand-in Chrome"}))
    print("elapsed", round(time.monotonic() - started, 1))
    print("nexus :", nexus[-400:].replace("\n", " | "))
    print("chrome:", chrome[-400:].replace("\n", " | "))
    assert "NEXUS-PAGE" in nexus and "USER-CHROME-PAGE" not in nexus
    assert "USER-CHROME-PAGE" in chrome and "NEXUS-PAGE" not in chrome
    await asyncio.gather(run({"code": "new_tab('about:blank#second-nexus')"}),
                         run({"code": "new_tab('about:blank#second-chrome')", "browser": "chrome", "reason": "again"}))
    tabs = (await client.get("/api/browser/tabs")).json()["tabs"]
    print("tabs", [(t["browser"], t["mode"], t["session"] == sid, t["title"]) for t in tabs])
    # Takeover: a second session pins session 1's Nexus tab (idle), then is refused while 1 has a turn running.
    other = (await client.post("/api/session", json={"directory": str(work / "proj")})).json()["id"]
    tab = next(t for t in tabs if t["browser"] == "nexus")["id"]
    rt.turns[sid] = type("T", (), {"done": lambda self: False})()
    try:
        await rt._browser_call(other, "browser_exec", {"code": "t = [x['targetId'] for x in list_tabs() if x['targetId'].startswith('" + tab[:8] + "')][0]\nswitch_tab(t)\nprint('PINNED-IT')"})
        raise SystemExit("takeover while busy should have been refused")
    except rt_module.ToolError as exc:
        print("busy takeover refused:", exc)
    rt.turns.pop(sid)
    await rt._browser_call(other, "browser_exec", {"code": "t = [x['targetId'] for x in list_tabs() if x['targetId'].startswith('" + tab[:8] + "')][0]\nswitch_tab(t)\nprint(js('document.title'))"})
    print("owner after takeover:", [(t["session"] == other, t["browser"]) for t in (await client.get("/api/browser/tabs")).json()["tabs"] if t["id"] == tab])
    print("old owner notice:", [m["parts"][0].get("text", "")[:90] for m in (await client.get(f"/api/session/{sid}/message")).json() if "taken over" in str(m)])
    print("state", (await client.get(f"/api/session/{sid}/browser")).json())
    print("nexus owned", {k: len(v) for k, v in rt.browser.nexus.owned.items()}, "launched port", rt.browser.nexus.launched.port)
    print("nexus targets:", [(t["type"], t["title"]) for t in httpx.get(f"{rt.browser.nexus.launched.cdp_url}/json").json()])
    # Each browser holds only its own page.
    titles = {b: httpx.get(f"http://127.0.0.1:{p}/json").json() for b, p in (("stand-in", PORT),)}
    print("stand-in targets:", [(t["type"], t["title"]) for t in titles["stand-in"]])
    print("revoke", (await client.delete(f"/api/session/{sid}/browser/chrome")).status_code,
          (await client.get(f"/api/session/{sid}/browser")).json())
    await rt.shutdown()
    standin.terminate()


asyncio.run(main())
