"""Setup and timed actions used by capture.py (CAPTURES[scene]["setup"] / ["actions"]).

An action runs in the capture process while the clients record: it does what a user or another process would do
(write a file, send a message from "another client", change config) against the scratch Core and workspace.
"""
import json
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
