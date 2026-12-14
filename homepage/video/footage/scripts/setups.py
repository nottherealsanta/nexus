"""Setup and timed actions used by capture.py (CAPTURES[scene]["setup"] / ["actions"]).

An action runs in the capture process while the clients record: it does what a user or another process would do
(write a file, send a message from "another client", change config) against the scratch Core and workspace.
"""
import json
import os
import subprocess
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable


@dataclass
class Ctx:
    home: Path
    ws: Path
    sid: str
    scene: str
    drive: Callable[..., str]
    api: Callable[..., Any]


def wait_idle(ctx: Ctx, timeout: float = 90.0) -> None:
    end = time.time() + timeout
    time.sleep(1.0)
    while time.time() < end:
        if ctx.api("GET", f"/api/session/{ctx.sid}")["status"] != "busy":
            return
        time.sleep(0.5)


def prompt(ctx: Ctx, text: str) -> None:
    ctx.api("POST", f"/api/session/{ctx.sid}/prompt", {"text": text})


def sh(ctx: Ctx, *cmd: str) -> None:
    subprocess.run(cmd, cwd=ctx.ws, check=True, capture_output=True)


def add_mcp(ctx: Ctx, name: str = "shop-db") -> None:
    """Connect the tiny local MCP server through the public API (what Settings > MCP > Add does)."""
    script = str(Path(__file__).resolve().parent / "demo_mcp.py")
    ctx.api("POST", "/api/mcp", {"name": name, "entry": {"command": "python3", "args": [script]}})


def send_start(ctx: Ctx) -> None:
    ctx.drive("start", ctx.sid, ctx.scene)


def setup_mcp(ctx: Ctx) -> None:
    """Add + connect the MCP server, then recreate the (empty) session so it starts with the server in its context."""
    add_mcp(ctx)
    ctx.api("POST", "/api/mcp/shop-db/restart", {})
    old = ctx.api("GET", f"/api/session/{ctx.sid}")
    new = ctx.api("POST", "/api/session", {"project": old["project_id"], "agent": old["agent"]})
    ctx.api("PATCH", f"/api/session/{new['id']}", {"title": old["title"]})
    ctx.api("DELETE", f"/api/session/{ctx.sid}")
    ctx.sid = new["id"]


def restart_mcp(ctx: Ctx, name: str = "shop-db") -> None:
    ctx.api("POST", f"/api/mcp/{name}/restart", {})


def add_skill(ctx: Ctx) -> None:
    """Drop a SKILL.md into the project while the session is open (the Core notices within ~2 s)."""
    import scenes
    folder = ctx.ws / ".agents" / "skills" / "release-notes"
    folder.mkdir(parents=True, exist_ok=True)
    (folder / "SKILL.md").write_text(scenes.SKILL_MD)


def home_skill_source(ctx: Ctx) -> None:
    """Put the project's team-skills folder in the scratch home for `/learn ~/team-skills`."""
    import shutil
    src = ctx.ws / "team-skills"
    dst = ctx.ws.parents[1] / "team-skills"
    if src.is_dir():
        shutil.copytree(src, dst, dirs_exist_ok=True)


def send_text(ctx: Ctx, text: str) -> None:
    prompt(ctx, text)


def git_init(ctx: Ctx) -> None:
    """Make the workspace a git repository with one commit (worktree scene)."""
    for c in (("git", "init", "-q", "-b", "main"), ("git", "add", "-A"), ("git", "commit", "-qm", "Initial commit")):
        sh(ctx, *c)


def answer_question(ctx: Ctx, option: str = "ttl") -> None:
    """Answer the pending `ask` question like a client would."""
    qs = ctx.api("GET", f"/api/session/{ctx.sid}/question")
    q = qs[0] if isinstance(qs, list) else qs["questions"][0]
    ctx.api("POST", f"/api/session/{ctx.sid}/question/{q['id']}",
            {"answers": [{"question_id": qq["id"], "selected": [option]} for qq in q["questions"]]})


def manager_consent(ctx: Ctx) -> None:
    """Accept the Manager's privacy notice (as a user already did), so the dropdown opens without the dialog."""
    state = ctx.api("GET", "/api/manager")
    ctx.api("POST", "/api/manager/consent", {"accept": True, "version": state["consent"]["version"]})

# ---------------------------------------------------------------- scene 6: browser + page comments

_page_servers: list = []


def serve_page(ctx: Ctx) -> None:
    """Serve the scratch workspace (the demo pricing page) on the fixed port the scripted model opens."""
    import atexit
    import scenes_browser
    # the MCP launcher the Core spawns for browser-use drops UV_* variables: under the scratch HOME uv must still find
    # its managed Python and package cache, so link the real ones in (read-only use; the user's browser data is untouched)
    uv_home = Path.home()
    for rel in (".local/share/uv", ".cache/uv"):
        link = Path("/tmp/nxbh") / rel
        link.parent.mkdir(parents=True, exist_ok=True)
        if not link.exists():
            link.symlink_to(uv_home / rel)
    import socket
    with socket.socket() as probe:
        if probe.connect_ex(("127.0.0.1", scenes_browser.BROWSER_PORT)) == 0:
            raise RuntimeError(f"port {scenes_browser.BROWSER_PORT} is in use (a leftover demo page server?)")
    p = subprocess.Popen(["python3", "-m", "http.server", str(scenes_browser.BROWSER_PORT), "--bind", "127.0.0.1"],
                         cwd=ctx.ws, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    _page_servers.append(p)
    if not os.environ.get("NEXUS_KEEP_PAGE"):
        atexit.register(p.kill)
    time.sleep(0.7)


def browser_comment(ctx: Ctx, text: str = "make this button bigger") -> None:
    """The user's point-and-comment on the Pro plan button, as Rune posts it: `POST /api/browser/tabs/{id}/comment`
    (the extension overlay posts the same pins to /api/browser/ext/comment). The element comes from the same
    hit-test endpoint the overlay uses; Core adds the page title/url and a cropped screenshot of the pinned area."""
    tab = next(t for t in ctx.api("GET", "/api/browser/tabs")["tabs"] if t["session"] == ctx.sid)
    found = None
    for y in range(470, 540, 6):  # the CEF engine's viewport is 1200x900: the button sits near (476..558, 492..513)
        for x in (500, 530):
            el = ctx.api("POST", f"/api/browser/tabs/{tab['id']}/hit-test/point", {"x": x, "y": y})["element"]
            if el["selector"] == "#choose-pro":
                found = el
                break
        if found:
            break
    if found is None:
        raise RuntimeError("the pricing button was not found by hit-test")
    ctx.api("POST", f"/api/browser/tabs/{tab['id']}/comment", {"pins": [{
        "kind": "element", "selector": found["selector"], "role": found["role"], "name": found["name"], "comment": text,
        "x": found["x"], "y": found["y"], "w": found["w"], "h": found["h"], "html": found["html"]}]})
