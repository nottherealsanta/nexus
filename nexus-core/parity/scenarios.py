"""Scenarios: each drives one Core over HTTP. What `Ctx` records is compared between Cores.

Keep them deterministic: script every model reply, wait for a state before the next step, never sleep for a result.
"""
from __future__ import annotations

import hashlib
import json
import shutil
import subprocess
import sys
import threading
from pathlib import Path

from fake_provider import Reply
from harness import CHAT, HERE, MESSAGES, RESPONSES, SCRATCH_PARENT, Ctx

SCENARIOS: dict = {}


def scenario(fn=None, *, env: dict[str, str] | None = None):
    def register(f):
        f.env = env
        SCENARIOS[f.__name__] = f
        return f

    return register(fn) if fn else register


def call(name: str, /, **args) -> tuple[str, dict]:
    return name, args


def tool_turn(c: Ctx, sid: str, text: str, *calls, then: str = "done") -> None:
    c.prompt(sid, text, Reply(tools=list(calls)), Reply(text=then))


def git(path: Path, *args: str, c: Ctx) -> None:
    subprocess.run(["git", *args], cwd=path, env=c.core.env, check=True, capture_output=True)


def repository(c: Ctx) -> None:
    git(c.work, "init", "-q", c=c)
    git(c.work, "add", "-A", c=c)
    git(c.work, "commit", "-qm", "initial", c=c)


def project(c: Ctx) -> str:
    return c.post("/api/project", {"path": str(c.work), "name": "work"})["id"]


def skills_noticed(c: Ctx, count: int) -> None:
    """Wait for the `count`th `skills.changed`: the watcher's arrives on its own clock."""
    c.wait("the changed skills to be noticed", lambda: sum(e.get("event") == "skills.changed" for e in c.main.items) >= count)
    c.main.quiet()


def pending(c: Ctx, path: str) -> list:
    return c.wait(path, lambda: c.raw("GET", path).json())


@scenario
def info(c: Ctx) -> None:
    def checkpointed() -> bool:
        """The database file holds every page: the Core's checkpoint, on its own one second clock, has run."""
        storage = c.raw("GET", "/api/info").json()["retention_status"]["storage"]
        return storage["file_bytes"] == storage["page_count"] * storage["page_size"]

    c.wait("the database checkpoint", checkpointed)
    c.get("/api/info")
    for headers in ({"authorization": ""}, {"authorization": "Bearer wrong"}):
        for path in ("/api/info", "/api/session", "/api/event"):
            c.get(path, headers=headers)
    c.get("/api/nothing")
    c.delete("/api/info")
    c.get("/api/session/ses_0000000000000000000")
    c.post("/api/session", content=b"{not json", headers={"content-type": "application/json"})
    c.post("/api/session", [1])
    c.get("/inspector", show=False)
    c.get("/api/debug/perf", show=False)
    c.get("/api/services")
    c.get("/api/search/service", show=False)
    c.get("/api/lsp")
    c.get("/api/extension")


@scenario
def misc(c: Ctx) -> None:
    repository(c)
    pid = project(c)
    sid = c.session()
    c.get(f"/api/session/{sid}/git")
    c.get(f"/api/session/{sid}/switch-cost?model={CHAT}")
    c.get(f"/api/draft/agent?project={pid}&agent=build")
    c.post(f"/api/session/{sid}/shell", {"command": "echo from-the-user"})
    c.idle(sid)
    c.post(f"/api/session/{sid}/input/next", {})
    c.post(f"/api/session/{sid}/diagnostics", {"keep": True})
    c.get(f"/api/session/{sid}/inspect/record?kind=turn&id=none")
    c.get("/api/artifact/none")
    c.get("/api/bash/none")
    c.delete("/api/bash/none")
    c.get("/api/usage", show=False)
    c.get("/api/push/vapid", show=False)
    subscription = {"endpoint": "https://push.example.invalid/1", "keys": {"p256dh": "x", "auth": "y"}}
    c.post("/api/push/subscriptions", subscription)
    c.delete("/api/push/subscriptions", json=subscription)
    c.get("/api/voice/playback", show=False)
    c.get("/api/wake/listener", show=False)
    c.post("/api/manager/session", {}, show=False)
    server = c.root / "mcp_server.py"
    server.write_text(MCP_SERVER)
    entry = {"command": "python3", "args": [str(server)]}
    c.post("/api/mcp", {"name": "echo", "entry": entry})
    c.put("/api/mcp/echo", {"entry": entry})
    c.post("/api/mcp/echo/restart", {})
    c.main.quiet()
    base = f"/api/project/{pid}/mcp"
    c.post(base, {"name": "local", "entry": entry})
    for what in ("resources", "resource?uri=mem://a", "prompts", "prompt?name=greet"):
        c.get(f"{base}/local/{what}")
        c.main.quiet()
    c.put(f"{base}/local", {"entry": entry})
    c.patch(f"{base}/local", {"entry": {"env": {"A": "1"}}})
    c.post(f"{base}/local/restart", {})


@scenario
def projects(c: Ctx) -> None:
    other = c.root / "other"
    other.mkdir()
    first = project(c)
    second = c.post("/api/project", {"path": str(other)})["id"]
    c.post("/api/project", {"path": str(c.root / "missing")})
    c.get("/api/project")
    c.get(f"/api/project/{first}")
    c.patch(f"/api/project/{first}", {"name": "renamed"})
    c.post(f"/api/project/{second}/move", {"before": first})
    c.get("/api/project")
    c.post(f"/api/project/{second}/remove", {})
    c.delete(f"/api/project/{first}")
    c.get("/api/project")


@scenario
def sessions(c: Ctx) -> None:
    pid = project(c)
    sid = c.session(title="first")
    other = c.post("/api/session", {"project": pid, "permission": "ask", "effort": "high", "model": CHAT})["id"]
    c.get("/api/session")
    c.get(f"/api/session?project={pid}")
    c.get(f"/api/session/{sid}")
    c.patch(f"/api/session/{sid}", {"title": "renamed", "effort": "low", "permission": "allow"})
    c.post(f"/api/session/{sid}/model", {"model": MESSAGES})
    c.post(f"/api/session/{sid}/agent", {"agent": "nope"})
    c.post(f"/api/session/{sid}/seen")
    c.post(f"/api/session/{sid}/workspace-tools")
    c.post(f"/api/session/{sid}/archive", {})
    c.get("/api/session")
    c.get("/api/session?archived=only")
    c.post(f"/api/session/{sid}/unarchive", {})
    c.delete(f"/api/session/{other}")
    c.get("/api/session")
    c.get("/api/snapshot")
    c.get("/api/attention")
    c.post("/api/attention/seen", {})
    c.get("/api/search?q=renamed")
    c.get(f"/api/session/{sid}/usage")
    c.get(f"/api/session/{sid}/turn")
    c.get(f"/api/session/{sid}/input")
    c.get(f"/api/session/{sid}/grant")
    c.get(f"/api/session/{sid}/artifact")
    c.get(f"/api/session/{sid}/diagnostics")
    c.get(f"/api/session/{sid}/snapshot")
    c.get(f"/api/session/{sid}/context")
    c.get(f"/api/session/{sid}/open")
    c.get(f"/api/session/{sid}/inspect")
    c.get(f"/api/session/{sid}/inspect/head")
    c.post("/api/draft/context", {"project": pid})
    for stream in ("none", c.main.items[0]["data"]["stream_id"]):
        c.post("/api/client/view", {"client_id": "c1", "stream_id": stream, "project": pid, "session": sid, "panel": None})
    c.post("/api/presence", {"client": "c1", "active": True})


@scenario
def config(c: Ctx) -> None:
    current = c.get("/api/config")
    changed = c.patch("/api/config", {"expected_revision": current["revision"],
                                      "set": {"ui.detail": "high", "defaults.permission": "ask"}})
    c.patch("/api/config", {"expected_revision": current["revision"], "set": {"ui.detail": "low"}})
    c.patch("/api/config", {"expected_revision": changed["revision"], "set": {"ui.detail": 7}})
    c.patch("/api/config", {"expected_revision": changed["revision"], "unset": ["ui.detail"]})
    c.get("/api/config")
    c.note("config.toml", (c.home / "config.toml").read_text())


@scenario
def catalog_listing(c: Ctx) -> None:
    c.get("/api/agent")
    c.get("/api/agent/build")
    c.get("/api/agent/nope")
    c.post("/api/agent/build/customize", {})
    c.post("/api/agent/build/reset", {})
    c.get("/api/model")
    c.get("/api/model?provider=openai")
    c.post("/api/model/last", {"agent": "build", "model": RESPONSES, "effort": "low"})
    c.get("/api/model/last")
    c.get("/api/provider")


def plain(c: Ctx, model: str) -> None:
    sid = c.session(model, effort="high")
    c.prompt(sid, "hello", Reply(text="Hello there.", reasoning="Think about it."))
    c.prompt(sid, "again", Reply(text="Again."))
    c.transcript(sid)
    c.get(f"/api/session/{sid}")
    c.get(f"/api/session/{sid}/event")
    c.get(f"/api/session/{sid}/turn")
    c.get(f"/api/session/{sid}/usage")


@scenario
def turn_responses(c: Ctx) -> None:
    plain(c, RESPONSES)


@scenario
def turn_chat(c: Ctx) -> None:
    plain(c, CHAT)


@scenario
def turn_messages(c: Ctx) -> None:
    plain(c, MESSAGES)


def file_tools(c: Ctx, model: str) -> None:
    sid = c.session(model)
    tool_turn(c, sid, "read", call("read", path="hello.txt"))
    tool_turn(c, sid, "list", call("read", path="."))
    tool_turn(c, sid, "write", call("write", path="new.txt", content="one\ntwo\n"))
    tool_turn(c, sid, "edit", call("edit", path="new.txt", old_string="two", new_string="three"))
    tool_turn(c, sid, "patch", call("patch", patch="*** Begin Patch\n*** Update File: new.txt\n@@\n-one\n+uno\n*** Add File: added.txt\n+x\n*** End Patch"))
    tool_turn(c, sid, "bash", call("bash", command="printf 'out\\n'; echo err >&2; exit 3"))
    tool_turn(c, sid, "grep", call("grep", pattern="needle"))
    tool_turn(c, sid, "glob", call("glob", pattern="**/*.py"))
    tool_turn(c, sid, "code", call("code", code="r = await read(path='hello.txt')\nprint(r)\nlen(r)"))
    c.transcript(sid)
    c.get(f"/api/session/{sid}/turn")
    c.get(f"/api/session/{sid}/checks")
    c.get("/api/bash")
    for kernel in c.get("/api/kernel?summary=1"):
        c.get(f"/api/kernel/{kernel['id']}", show=False)
        c.delete(f"/api/kernel/{kernel['id']}")


@scenario
def tools_responses(c: Ctx) -> None:
    file_tools(c, RESPONSES)


@scenario
def tools_messages(c: Ctx) -> None:
    sid = c.session(MESSAGES)
    tool_turn(c, sid, "read", call("read", path="hello.txt"))
    tool_turn(c, sid, "bash", call("bash", command="echo hi"))
    c.transcript(sid)


@scenario
def tools_chat(c: Ctx) -> None:
    sid = c.session(CHAT)
    tool_turn(c, sid, "read", call("read", path="hello.txt"))
    tool_turn(c, sid, "bash", call("bash", command="echo hi"))
    c.transcript(sid)


@scenario
def parallel_and_errors(c: Ctx) -> None:
    sid = c.session()
    tool_turn(c, sid, "parallel", call("read", path="hello.txt"), call("grep", pattern="needle"), call("glob", pattern="*.txt"))
    tool_turn(c, sid, "errors", call("read", path="nope.txt"), call("nonexistent_tool"), ("bash", "{broken"),
              call("edit", path="hello.txt", old_string="zzz", new_string="y"))
    c.transcript(sid)


@scenario
def approvals(c: Ctx) -> None:
    sid = c.session(permission="ask")
    for reply in ({"reply": "allow"}, {"reply": "deny", "note": "not that"}, {"reply": "allow", "scope": "session"}):
        c.fake.add(Reply(tools=[call("bash", command="echo approved")]), Reply(text="done"))
        c.post(f"/api/session/{sid}/prompt", {"text": "run"})
        request = pending(c, f"/api/session/{sid}/permission")[0]
        c.get(f"/api/session/{sid}/permission")
        c.post(f"/api/session/{sid}/permission/{request['id']}", reply)
        c.idle(sid)
    c.post(f"/api/session/{sid}/permission/{request['id']}", {"reply": "allow"})
    c.get(f"/api/session/{sid}/grant")
    c.delete(f"/api/session/{sid}/grant")
    c.transcript(sid)


@scenario
def questions(c: Ctx) -> None:
    sid = c.session()
    question = {"id": "color", "question": "Which?", "options": [{"id": "r", "label": "Red"}, {"id": "b", "label": "Blue"}]}
    c.fake.add(Reply(tools=[call("ask", questions=[question])]), Reply(text="done"))
    c.post(f"/api/session/{sid}/prompt", {"text": "ask me"})
    request = pending(c, f"/api/session/{sid}/question")[0]
    c.get("/api/question")
    c.post(f"/api/session/{sid}/question/{request['id']}", {"answers": []})
    c.post(f"/api/session/{sid}/question/{request['id']}", {"answers": [{"question_id": "color", "selected": ["r"]}]})
    c.wait("answer", lambda: not c.raw("GET", f"/api/session/{sid}/question").json() or None)
    c.idle(sid)
    c.transcript(sid)


@scenario
def steer_and_queue(c: Ctx) -> None:
    sid = c.session()
    hold = threading.Event()
    c.fake.add(Reply(text="working on it", hold=hold), Reply(text="steered"), Reply(text="queued"))
    c.post(f"/api/session/{sid}/prompt", {"text": "start"})
    # The held reply has sent response.created, output_item.added and its first delta by the time it blocks; wait for the
    # Core's live delta event so the earlier turn events are published before "busy send" is posted.
    c.wait("delta", lambda: any(e.get("event", "").endswith("delta") for e in c.main.items))
    c.post(f"/api/session/{sid}/prompt", {"text": "busy send"})
    first = c.post(f"/api/session/{sid}/prompt", {"text": "queued one", "mode": "queue"})
    second = c.post(f"/api/session/{sid}/prompt", {"text": "queued two", "mode": "queue"})
    c.post(f"/api/session/{sid}/prompt", {"text": "look here", "mode": "steer"})
    c.get(f"/api/session/{sid}/input")
    c.patch(f"/api/session/{sid}/input/{first['input_id']}", {"text": "queued one edited"})
    c.post(f"/api/session/{sid}/input/{second['input_id']}/move", {"before": first["input_id"]})
    c.delete(f"/api/session/{sid}/input/{second['input_id']}")
    hold.set()
    c.wait("queue", lambda: len(c.fake.requests) >= 3)
    c.idle(sid)
    c.transcript(sid)


@scenario
def interrupt(c: Ctx) -> None:
    sid = c.session()
    hold = threading.Event()
    c.fake.add(Reply(text="partial answer that stops", hold=hold))
    c.post(f"/api/session/{sid}/prompt", {"text": "start"})
    c.wait("delta", lambda: any(e.get("event", "").endswith("delta") for e in c.main.items))
    c.post(f"/api/session/{sid}/interrupt")
    c.idle(sid)
    hold.set()
    c.transcript(sid)
    c.post(f"/api/session/{sid}/interrupt")
    c.fake.add(Reply(tools=[call("bash", command="sleep 30")]))
    c.post(f"/api/session/{sid}/prompt", {"text": "long tool"})
    c.wait("tool", lambda: c.raw("GET", "/api/bash").json() or len(c.fake.requests) == 2)
    c.main.quiet(1.0)
    c.prompt(sid, "instead", Reply(text="switched"), mode="interrupt")
    c.transcript(sid)


@scenario
def retry(c: Ctx) -> None:
    sid = c.session()
    c.prompt(sid, "server error", Reply(status=500, headers={"retry-after": "0"}), Reply(text="recovered"))
    c.prompt(sid, "rate limit", Reply(status=429, headers={"retry-after": "0"}), Reply(text="recovered"))
    c.prompt(sid, "dropped", Reply(text="this stream is cut", drop=True), Reply(text="whole"))
    c.prompt(sid, "fatal", Reply(status=400, error="bad request from provider"))
    c.post(f"/api/session/{sid}/continue", {})
    c.idle(sid)
    c.transcript(sid)
    c.get(f"/api/session/{sid}/turn")
    c.get("/api/attention")


@scenario
def children(c: Ctx) -> None:
    sid = c.session()
    c.fake.add(Reply(tools=[call("session", agent="scout", prompt="CHILDTASK look around", wait=True)], match="delegate please"),
               Reply(text="child report"), Reply(text="parent done"))
    c.post(f"/api/session/{sid}/prompt", {"text": "delegate please"})
    c.wait("replies", lambda: len(c.fake.requests) >= 3)
    c.idle(sid)
    for child in c.get(f"/api/session/{sid}/children"):
        c.transcript(child["id"])
    c.get(f"/api/session?parent={sid}")
    c.get(f"/api/session/{sid}/tree")
    c.get(f"/api/session/{sid}/subagent-usage")
    c.transcript(sid)
    c.post("/api/session", {"parent": sid, "title": "manual child"})


@scenario
def fork_handoff(c: Ctx) -> None:
    sid = c.session()
    c.prompt(sid, "remember this", Reply(text="noted"))
    messages = c.get(f"/api/session/{sid}/message")
    message = next(m["id"] for m in (messages if isinstance(messages, list) else messages["messages"]) if m.get("role") == "user")
    c.post(f"/api/session/{sid}/fork", {"message_id": message})
    c.post(f"/api/session/{sid}/fork", {"message_id": message}, headers={"idempotency-key": "fork-1"})
    c.post(f"/api/session/{sid}/fork", {"message_id": message}, headers={"idempotency-key": "fork-1"})
    c.fake.add(Reply(text="answer aside"))
    aside = c.post(f"/api/session/{sid}/btw", {"question": "what was it?", "request_id": "b1"})
    c.idle(aside["session"])
    c.post(f"/api/session/{aside['session']}/prompt", {"text": "and then?"})
    c.idle(aside["session"])
    c.get(f"/api/session/{aside['session']}/btw")
    c.fake.add(Reply(tools=[call("fork", prompt="check it", wait=True)], match="fork now"), Reply(text="fork report"), Reply(text="after fork"))
    c.post(f"/api/session/{sid}/prompt", {"text": "fork now"})
    c.wait("replies", lambda: len(c.fake.requests) >= 5)
    c.idle(sid)
    c.fake.add(Reply(text="Summary: the user asked to remember this."), Reply(text="continued"))
    made = c.post(f"/api/session/{sid}/handoff", {})
    c.main.quiet(2.0)
    c.get("/api/session")
    if isinstance(made, dict) and made.get("id", "").startswith("ses_"):
        c.idle(made["id"])
        c.transcript(made["id"])
    c.post(f"/api/session/{sid}/handoff/none/stop", {})
    c.post(f"/api/session/{sid}/handoff/none/remove", {})


@scenario
def export(c: Ctx) -> None:
    sid = c.session(title="exported")
    tool_turn(c, sid, "read it", call("read", path="hello.txt"))
    for fmt in ("markdown", "json"):
        for scope in ("session", "tree"):
            c.get(f"/api/session/{sid}/export?format={fmt}&scope={scope}")
    c.get(f"/api/session/{sid}/export?format=pdf")


@scenario
def events_resume(c: Ctx) -> None:
    sid = c.session()
    c.prompt(sid, "one", Reply(text="1"))
    hello = c.main.items[0]["data"]
    for label, path, headers in (("cursor", f"/api/event?cursor={hello['generation']}:0", None),
                                 ("session", f"/api/event?session={sid}&cursor={hello['generation']}:3", None),
                                 ("last-event-id", "/api/event", {"last-event-id": f"{hello['generation']}:5"})):
        stream = c.subscribe(path, headers)
        stream.quiet(1.0)
        c.note(label, {"status": stream.status, "type": stream.headers.get("content-type"), "events": stream.items})
        stream.close()
    c.get("/api/event?cursor=garbage")
    c.get(f"/api/event?cursor={hello['generation']}:999999")
    c.get("/api/event?cursor=other:1")
    c.get("/api/event?session=ses_0000000000000000000")


def restart_during(c: Ctx, *, crash: bool) -> None:
    sid = c.session()
    hold = threading.Event()
    c.prompt(sid, "before", Reply(text="fine"))
    c.fake.add(Reply(text="interrupted by a restart", hold=hold))
    c.post(f"/api/session/{sid}/prompt", {"text": "during"})
    c.wait("delta", lambda: sum(e.get("event", "").endswith("delta") for e in c.main.items) >= 2)
    c.main.quiet(1.0)
    c.restart(crash=crash)
    hold.set()
    c.idle(sid)
    c.transcript(sid)
    c.get(f"/api/session/{sid}")
    c.prompt(sid, "after", Reply(text="back"))
    c.transcript(sid)


@scenario
def restart(c: Ctx) -> None:
    restart_during(c, crash=False)


@scenario
def crash(c: Ctx) -> None:
    restart_during(c, crash=True)


@scenario
def crash_in_tool(c: Ctx) -> None:
    sid = c.session()
    c.fake.add(Reply(tools=[call("bash", command="echo started > marker; sleep 30")]))
    c.post(f"/api/session/{sid}/prompt", {"text": "long"})
    c.wait("marker", lambda: (c.work / "marker").exists())
    c.main.quiet(1.5)
    c.restart(crash=True)
    c.idle(sid)
    c.transcript(sid)
    c.prompt(sid, "after", Reply(text="back"))


@scenario
def files(c: Ctx) -> None:
    repository(c)
    pid = project(c)
    sid = c.session()
    (c.work / "hello.txt").write_text("alpha\nBETA\ngamma\n")
    (c.work / "untracked.txt").write_text("new\n")
    base = f"/api/project/{pid}"
    c.get(f"{base}/files")
    c.get(f"{base}/file?path=hello.txt")
    c.get(f"{base}/file/raw?path=hello.txt")
    c.post(f"{base}/files/exists", {"paths": ["hello.txt", "nope"], "session": sid})
    c.get(f"{base}/files/search?q=main")
    c.get(f"{base}/files/grep?q=needle")
    loaded = c.get(f"{base}/file?path=src/main.py")
    c.put(f"{base}/file?path=src/main.py", {"content": "changed\n", "expected_revision": loaded.get("revision")})
    c.put(f"{base}/file?path=src/main.py", {"content": "again\n", "expected_revision": "stale"})
    c.post(f"{base}/files", {"action": "create_file", "path": "made.txt"})
    c.post(f"{base}/files", {"action": "rename", "path": "made.txt", "to": "moved.txt"})
    for route in ("git", "git/diff?path=hello.txt", "git/file?path=hello.txt&ref=HEAD", "git/live", "git/log",
                  "git/blame?path=src/main.py", "git/stash", "git/output", "prompts"):
        c.get(f"{base}/{route}")
    commit = c.get(f"{base}/git/log?limit=1", show=False)
    sha = (commit.get("commits") or [{}])[0].get("sha") or (commit.get("commits") or [{}])[0].get("hash")
    c.get(f"{base}/git/commit?sha={sha}")
    c.get(f"{base}/git/commit/diff?sha={sha}&path=hello.txt")
    c.post(f"{base}/git/action", {"action": "stage", "paths": ["hello.txt"]}, headers={"idempotency-key": "git-1"})
    c.post(f"{base}/git/action", {"action": "commit", "value": "second", "confirmed_live": []}, headers={"idempotency-key": "git-2"})
    c.get(f"{base}/git")
    c.get(f"/api/session/{sid}/git/diff?path=untracked.txt")
    path = str(c.work / "hello.txt")
    c.get(f"/api/fs/stat?path={path}")
    c.get(f"/api/fs/list?path={c.work}/src")
    loaded = c.get(f"/api/fs/file?path={path}")
    c.put("/api/fs/file", {"path": path, "content": "rewritten\n", "revision": loaded.get("revision")})
    c.get(f"/api/fs/raw?path={path}")
    c.post("/api/fs/mutate", {"action": "rename", "path": path, "to": str(c.work / "renamed.txt")})
    c.post("/api/recent-files", {"path": str(c.work / "renamed.txt"), "project_id": pid, "directory": str(c.work)})
    c.get("/api/recent-files")
    c.post(f"{base}/watch", {"client_id": "c1", "action": "renew"})


@scenario
def worktrees(c: Ctx) -> None:
    repository(c)
    pid = project(c)
    sid = c.session()
    target = str(c.root / "tree-one")
    c.post(f"/api/session/{sid}/worktrees", {"action": "create", "path": target, "branch": "topic"})
    c.get(f"/api/session/{sid}/worktrees")
    c.get(f"/api/project/{pid}/worktrees")
    (Path(target) / "change.txt").write_text("from the worktree\n")
    git(Path(target), "add", "-A", c=c)
    git(Path(target), "commit", "-qm", "topic work", c=c)
    review = c.get(f"/api/project/{pid}/worktree/review?worktree={target}&base=main")
    c.post(f"/api/project/{pid}/worktree/integrate", {"worktree": target, "base": "main", "mode": "merge",
                                                      "expected_head": (review or {}).get("head"), "message": "merge topic", "remove": False},
           headers={"idempotency-key": "integrate-1"})
    c.post(f"/api/session/{sid}/directory", {"directory": target})
    c.post(f"/api/session/{sid}/directory", {"directory": str(c.work)})
    c.post(f"/api/session/{sid}/worktrees", {"action": "delete", "path": target})
    c.post("/api/session", {"directory": str(c.work), "worktree": True, "model": RESPONSES})


@scenario
def terminals(c: Ctx) -> None:
    pid = project(c)
    sid = c.session()
    made = c.post("/api/terminal", {"project_id": pid, "session_id": sid, "workspace": str(c.work), "cols": 80, "rows": 24, "client_id": "c1"},
                  show=False)
    c.get(f"/api/terminal?project_id={pid}", show=False)
    tid = made.get("id") if isinstance(made, dict) else None
    if not tid:
        c.note("create failed", made)
        return
    c.patch(f"/api/terminal/{tid}", {"name": "mine"}, show=False)
    attached = c.post(f"/api/terminal/{tid}/attach", {"client_id": "c1"}, show=False)
    c.note("attach keys", sorted(attached))
    aid = attached["attachment_id"]
    c.ids.append(("terminal", tid))
    c.ids.append(("attachment", aid))
    c.post(f"/api/terminal/{tid}/control", {"attachment_id": aid, "action": "take"}, show=False)
    c.post(f"/api/terminal/{tid}/resize", {"attachment_id": aid, "cols": 100, "rows": 30}, show=False)
    c.get(f"/api/terminal/{tid}", show=False)
    c.delete(f"/api/terminal/{tid}", show=False)
    c.get("/api/terminal/term_missing")


@scenario
def skills(c: Ctx) -> None:
    folder = c.work / ".agents" / "skills" / "greet"
    folder.mkdir(parents=True)
    (folder / "SKILL.md").write_text("---\nname: greet\ndescription: How to greet.\n---\nSay hello politely.\n")
    pid = project(c)
    skills_noticed(c, 1)
    sid = c.session()
    c.get(f"/api/skill?project={pid}")
    c.get(f"/api/skill/greet?project={pid}")
    c.get("/api/skill/nope")
    tool_turn(c, sid, "use the skill", call("skill", name="greet"))
    source = c.root / "source" / "wave"
    source.mkdir(parents=True)
    (source / "SKILL.md").write_text("---\nname: wave\ndescription: How to wave.\n---\nWave.\n")
    preview = c.post("/api/skill/preview", {"source": str(source), "scope": "global"})
    c.ids.append(("fetch", preview["fetch_id"]))
    c.post("/api/skill/install", {"source": str(source), "fetch_id": preview.get("fetch_id"), "skills": ["wave"], "scope": "global"})
    skills_noticed(c, 3)  # the install's own, then the watcher's
    c.get("/api/skill")
    c.transcript(sid)


@scenario
def hooks(c: Ctx) -> None:
    script = c.root / "hook.py"
    script.write_text("import json,sys\ndata=json.load(sys.stdin)\ncommand=data.get('tool_input',{}).get('command','')\n"
                      "if 'forbidden' in command: print(json.dumps({'decision':'block','message':'no'}))\n"
                      "else: print(json.dumps({'decision':'allow','context':'hook saw it'}))\n")

    def configure() -> None:
        with (c.home / "config.toml").open("a") as config:
            for event in ("SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "TurnEnd"):
                config.write(f"\n[[hooks.{event}]]\nname = \"{event}\"\ncommand = {json.dumps(["python3", str(script)])}\n")

    # A running Core announces the change only if its watcher is quicker than the restart.
    c.restart(between=configure)
    sid = c.session()
    tool_turn(c, sid, "run", call("bash", command="echo fine"))
    tool_turn(c, sid, "run", call("bash", command="echo forbidden"))
    c.transcript(sid)


MCP_SERVER = '''import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    method, p = m["method"], m.get("params") or {}
    if method == "initialize":
        r = {"protocolVersion": p["protocolVersion"], "capabilities": {"tools": {}, "resources": {}, "prompts": {}},
             "serverInfo": {"name": "echo", "version": "1"}}
    elif method == "tools/list":
        r = {"tools": [{"name": "echo", "description": "Echo text.", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}}]}
    elif method == "tools/call":
        r = {"content": [{"type": "text", "text": "echo: " + p["arguments"].get("text", "")}]}
    elif method == "resources/list":
        r = {"resources": [{"uri": "mem://a", "name": "a"}]}
    elif method == "resources/read":
        r = {"contents": [{"uri": p["uri"], "text": "resource a"}]}
    elif method == "prompts/list":
        r = {"prompts": [{"name": "greet"}]}
    elif method == "prompts/get":
        r = {"messages": [{"role": "user", "content": {"type": "text", "text": "greet"}}]}
    else:
        r = None
    reply = {"result": r} if r is not None else {"error": {"code": -32601, "message": "no"}}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], **reply}), flush=True)
'''


@scenario
def mcp(c: Ctx) -> None:
    server = c.root / "mcp_server.py"
    server.write_text(MCP_SERVER)
    pid = project(c)
    entry = {"command": "python3", "args": [str(server)]}
    c.get("/api/mcp")
    c.post("/api/mcp", {"name": "echo", "entry": entry})
    c.get("/api/mcp")
    c.get("/api/mcp/echo")
    c.get("/api/mcp/echo/resources")
    c.get("/api/mcp/echo/resource?uri=mem://a")
    c.get("/api/mcp/echo/prompts")
    c.get("/api/mcp/echo/prompt?name=greet")
    sid = c.session()
    tool_turn(c, sid, "use mcp", call("mcp_tool_search", query="echo"),
              call("mcp_call", tool="echo/echo", arguments={"text": "hi"}))
    c.transcript(sid)
    c.patch("/api/mcp/echo", {"entry": {"env": {"A": "1"}}})
    c.delete("/api/mcp/echo")
    c.post(f"/api/project/{pid}/mcp", {"name": "local", "entry": entry})
    c.get(f"/api/project/{pid}/mcp")
    c.get(f"/api/project/{pid}/mcp/local")
    c.delete(f"/api/project/{pid}/mcp/local")


@scenario
def automations(c: Ctx) -> None:
    pid = project(c)
    content = f"---\nevery: 24h\nmodel: {RESPONSES}\n---\nDo the nightly thing.\n"
    made = c.post("/api/automation", {"name": "nightly", "scope": "project", "project": pid, "content": content})
    c.get("/api/automation")
    aid = made.get("id") if isinstance(made, dict) else None
    if aid:
        c.get(f"/api/automation/{aid}")
        c.put(f"/api/automation/{aid}", {"content": content.replace("thing", "task")})
        c.post(f"/api/automation/{aid}/pause", {})
        c.post(f"/api/automation/{aid}/resume", {})
        c.fake.add(Reply(text="nightly done"))
        c.post(f"/api/automation/{aid}/run", {})
        c.wait("run", lambda: c.fake.requests)
        c.main.quiet(1.5)
        c.get(f"/api/automation/{aid}")
        c.delete(f"/api/automation/{aid}")
    later = {"text": "send me later", "project": pid, "model": RESPONSES, "deliver_at": "2035-01-01T00:00:00Z"}
    first = c.post("/api/scheduled-sends", later)
    second = c.post("/api/scheduled-sends", {**later, "text": "cancel me", "deliver_at": "2036-01-01T00:00:00Z"})
    c.get("/api/scheduled-sends")
    c.delete(f"/api/scheduled-sends/{second['scheduled_send']['id']}")
    c.fake.add(Reply(text="delivered"))
    before = len(c.fake.requests)
    c.post(f"/api/scheduled-sends/{first['scheduled_send']['id']}/send-now", {})
    c.wait("send", lambda: len(c.fake.requests) > before)
    c.main.quiet(1.5)
    c.get("/api/scheduled-sends?all=1")


@scenario
def manager(c: Ctx) -> None:
    current = c.get("/api/config", show=False)
    c.patch("/api/config", {"expected_revision": current["revision"],
                            "set": {"manager.enabled": True, "manager.model": RESPONSES}}, show=False)
    status = c.get("/api/manager")
    version = (status.get("consent") or {}).get("version")
    c.post("/api/manager/consent", {"accept": True, "version": version})
    stream = c.main.items[0]["data"]["stream_id"]
    c.post("/api/manager/start", {"stream_id": stream, "client_id": "c1", "audio": False})
    # Paced past the preview throttle, so that a slow machine publishes the same previews as a fast one.
    c.fake.add(Reply(text="Nothing is running.", delay=PACED))
    c.post("/api/manager/say", {"stream_id": stream, "text": "what is going on?", "source": "typed"})
    c.wait("reply", lambda: c.fake.requests)
    c.main.quiet(2.0)
    c.get("/api/manager")
    c.get("/api/manager/episode")
    c.get("/api/manager/context")
    c.get("/api/manager/audit")
    c.get("/api/manager/session")
    soul = c.get("/api/manager/soul")
    c.put("/api/manager/soul", {"text": "Be brief.", "revision": soul.get("revision")})
    memory = c.get("/api/manager/memory")
    c.put("/api/manager/memory", {"text": "User likes tests.", "revision": memory.get("revision")})
    c.post("/api/manager/activity", {"stream_id": stream, "speaking": False, "listening": True})
    c.post("/api/manager/cancel", {"stream_id": stream})
    c.post("/api/manager/stop", {"stream_id": stream})


@scenario
def context(c: Ctx) -> None:
    """What the next request holds and how full the window is: before, during and after a session's work."""
    (c.work / "AGENTS.md").write_text("# House rules\n\nRun the tests. Ünïcode 😀.\n")
    skill = c.work / ".agents/skills/greet/SKILL.md"
    skill.parent.mkdir(parents=True)
    skill.write_text("---\nname: greet\ndescription: Say hello.\n---\nSay hello.\n")

    def look(sid: str, *queries: str) -> None:
        for query in queries or ("?summary=1", "?summary=1&breakdown=true"):
            c.get(f"/api/session/{sid}/context{query}")

    pid = project(c)
    skills_noticed(c, 1)
    c.post("/api/draft/context", {"project": pid, "model": MESSAGES})
    for model in (RESPONSES, MESSAGES, CHAT):
        sid = c.session(model)
        look(sid)
        tool_turn(c, sid, "read it 😀", call("read", path="hello.txt"), call("skill", name="greet"))
        look(sid)
        look(sid, "?breakdown=1")
    # Another model's window; what was measured belongs to the old one.
    c.patch(f"/api/session/{sid}", {"model": RESPONSES})
    look(sid)
    c.prompt(sid, "again", Reply(text="fine", usage=(90_000, 10, 80_000)))
    look(sid)
    tool_turn(c, sid, "delegate", call("session", agent="scout", prompt="look", wait=True), then="child done")
    c.get(f"/api/session/{sid}/usage")
    c.get(f"/api/session/{sid}/subagent-usage")
    c.get("/api/session/ses_000000000000000000/context")
    c.restart()
    look(sid)


@scenario
def lsp(c: Ctx) -> None:
    server = c.root / "fake_lsp.py"
    shutil.copy(HERE / "fake_lsp.py", server)
    (c.work / "ty.toml").write_text("")
    (c.work / "lib.py").write_text("def helper():\n    return '😀', helper\n\ndef boom():\n    return 1\n")
    (c.work / "use.py").write_text("from lib import helper\nx = '😀é'; y = helper()\nBAD = 1\n")
    sid = c.session()

    def lookups(text: str, *requests: dict) -> None:
        code = (f"import json\nfor request in json.loads({json.dumps(requests)!r}):\n    try:\n        print(json.dumps(await lsp(**request)))\n"
                "    except Exception as error:\n        print(type(error).__name__, error)")
        tool_turn(c, sid, text, call("code", code=code))

    lookups("while it is off", {"action": "definition", "path": "use.py", "symbol": "helper"})
    with (c.home / "config.toml").open("a") as config:
        config.write("\n[lsp]\nenabled = true\n[lsp.servers.python]\ncommand = " + json.dumps(["python3", str(server)])
                     + "\n[lsp.servers.rust]\ncommand = [\"no-such-server\"]\n[lsp.servers.broken]\ncommand = [\"false\"]\n"
                     + "extensions = [\".broken\"]\nroot_markers = [\"ty.toml\"]\n")
    c.wait("the changed config to be noticed", lambda: any(e.get("event") == "config.changed" for e in c.main.items))
    lookups("names", {"action": "symbols", "path": "lib.py"}, {"action": "symbols", "query": "help"},
            {"action": "definition", "path": "use.py", "symbol": "helper"},
            {"action": "definition", "path": "use.py", "symbol": "helper", "line": 2},
            {"action": "definition", "path": "use.py", "symbol": "absent"}, {"action": "definition", "symbol": "helper"},
            {"action": "references", "path": "lib.py", "symbol": "helper"},
            {"action": "references", "path": "lib.py", "symbol": "helper", "limit": 1})
    lookups("the rest", {"action": "hover", "path": "use.py", "symbol": "helper"},
            {"action": "implementations", "path": "lib.py", "symbol": "helper"},
            {"action": "diagnostics", "path": "use.py"}, {"action": "diagnostics", "path": "lib.py"})
    (c.work / "use.py").write_text("from lib import helper\n\nz = helper\n")
    lookups("after an edit", {"action": "diagnostics", "path": "use.py"}, {"action": "references", "path": "lib.py", "symbol": "helper"})
    lookups("wrong", {"action": "rename"}, {"action": "definition", "path": "use.py"},
            {"action": "hover", "path": "none.py", "symbol": "x"}, {"action": "definition", "path": "../core.log", "symbol": "x"},
            {"action": "definition", "path": "hello.txt", "symbol": "alpha"})
    (c.work / "a.rs").write_text("fn main() {}\n")
    lookups("not installed", {"action": "definition", "path": "a.rs", "symbol": "main"})
    c.patch("/api/lsp/python", {"enabled": False})
    lookups("switched off", {"action": "definition", "path": "use.py", "symbol": "helper"})
    c.patch("/api/lsp/python", {"enabled": True})
    c.patch("/api/lsp/cobol", {"enabled": True})
    c.patch("/api/lsp/python", {"enabled": "yes"})
    lookups("on again", {"action": "definition", "path": "use.py", "symbol": "helper"})
    lookups("it crashes, then answers", {"action": "hover", "path": "lib.py", "symbol": "boom"},
            {"action": "definition", "path": "use.py", "symbol": "helper"})
    c.post("/api/lsp/python/stop")
    c.post("/api/lsp/cobol/stop")
    c.transcript(sid)


BROWSER_BIN = str(SCRATCH_PARENT / "browser" / "bin")  # the scenario's directory: `harness.scratch`


@scenario(env={"PATH": f"{BROWSER_BIN}:/usr/bin:/bin:/usr/sbin:/sbin"})
def browser(c: Ctx) -> None:
    """The user's browser, with `uvx browser-use` replaced; what Nexus's own needs is a real browser engine."""
    sid = c.session()
    mine = {"browser": "user", "reason": "to check the page"}
    c.get(f"/api/session/{sid}/browser")
    c.get("/api/browser/tabs")

    def answered(sid: str, code: str, reply: dict) -> None:
        path = f"/api/session/{sid}/permission"
        c.fake.add(Reply(tools=[call("browser_exec", code=code, **mine)]), Reply(text="done"))
        c.post(f"/api/session/{sid}/prompt", {"text": "open it"})
        request = pending(c, path)[0]
        c.get(path)
        c.post(f"{path}/{request['id']}", reply)
        c.idle(sid)

    answered(sid, "print('nothing installed')", {"reply": "allow"})
    script = Path(BROWSER_BIN, "uvx")
    script.parent.mkdir(exist_ok=True)
    script.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{HERE}/fake_browser_use.py" "$@"\n')
    script.chmod(0o755)
    running, profile = c.root / "My Browser", c.root / "profile"
    running.write_text("")
    profile.mkdir()
    (profile / "DevToolsActivePort").write_text("9222\n/devtools/browser/stand-in\n")
    c.patch("/api/config", {"expected_revision": c.get("/api/config", show=False)["revision"], "set": {
        "browser.user_browser": "Custom", "browser.user_browser_path": str(running), "browser.user_browser_profile": str(profile)}})
    answered(sid, "print('not running')", {"reply": "allow"})
    process = subprocess.Popen([str(running), "600"], executable="/bin/sleep")  # Core looks for it in `ps`
    try:
        drive_browser(c, sid, answered, mine)
    finally:
        process.kill()
        process.wait()


def drive_browser(c: Ctx, sid: str, answered, mine: dict) -> None:
    tool_turn(c, sid, "no reason", call("browser_exec", code="print(1)", browser="user"))
    for reply in ({"reply": "deny", "note": "not my browser"}, {"reply": "allow", "scope": "session"}):
        answered(sid, "print(new_tab('https://a.example/'))", reply)
    tool_turn(c, sid, "look", call("browser_exec", code="print(page_info())\nprint([t['url'] for t in list_tabs()])", **mine),
              call("browser_exec", code="1 / 0", **mine), call("browser_screenshot", **mine))
    tool_turn(c, sid, "the user's tab", call("browser_exec", code="switch_tab('user-tab')\nprint(current_tab())", **mine))
    c.get(f"/api/session/{sid}/browser")
    # Refusals alone would match on both Cores and prove little.
    assert "a.example" in json.dumps(c.get("/api/browser/tabs")), "the stand-in was not used"
    other = c.session()
    answered(other, "switch_tab('tab-1')\nprint(page_info())", {"reply": "allow", "scope": "session"})
    c.prompt(sid, "what happened", Reply(text="it was taken"))
    c.get("/api/browser/tabs/tab-1/screenshot")
    c.get("/api/browser/tabs/none/screenshot")
    c.post("/api/browser/tabs/none/front")
    c.delete("/api/browser/tabs/tab-1")
    c.delete("/api/browser/tabs/none")
    c.get("/api/browser/tabs")
    c.transcript(sid)
    c.transcript(other)
    c.restart()
    answered(sid, "print(page_info())", {"reply": "allow", "scope": "session"})  # the grant ended with the Core
    c.get(f"/api/session/{sid}/browser")
    c.delete(f"/api/session/{sid}/browser/user")
    c.get(f"/api/session/{sid}/browser")


@scenario
def recorder(c: Ctx) -> None:
    stream = c.main.items[0]["data"]["stream_id"]
    c.post("/api/client/view", {"client_id": "c1", "stream_id": stream, "project": None, "session": None, "panel": None})
    owner = {"x-recorder-recovery": "r" * 48, "idempotency-key": "rec-1"}
    body = {"stream_id": stream, "client_id": "c1", "title": "memo"}
    made = c.post("/api/recordings", body, headers=owner)
    c.post("/api/recordings", body, headers=owner)
    rid = (made.get("recording") or made).get("id")
    lease = made.get("lease") or made.get("lease_token")
    if not rid or not lease:
        c.note("create failed", made)
        return
    c.ids += [("recording", rid), ("lease", lease)]
    live = {"x-recorder-lease": lease, "x-recorder-stream": stream, "x-recorder-client": "c1"}
    c.put(f"/api/recordings/{rid}/chunks/0", content=b"\0\0" * 16000,
          headers={**live, "content-type": "application/octet-stream", "x-sample-start": "0"})
    c.post(f"/api/recordings/{rid}/heartbeat", {"stream_id": stream, "client_id": "c1"}, headers=live)
    c.post(f"/api/recordings/{rid}/stop", {"final_sample_count": 16000}, headers=live)
    c.main.quiet(2.0)
    c.get(f"/api/recordings/{rid}")
    c.get("/api/recordings")
    c.patch(f"/api/recordings/{rid}", {"title": "renamed"})
    c.get(f"/api/recordings/{rid}/peaks?buckets=4")
    c.get(f"/api/recordings/{rid}/audio.wav")
    c.get(f"/api/recordings/{rid}/transcript")
    c.get(f"/api/recordings/{rid}/transcript.txt")
    c.delete(f"/api/recordings/{rid}")
    c.get("/api/voice", show=False)


# A proxied request is not from this machine: the routes that open something on it refuse before doing anything.
PROXIED = {"x-forwarded-for": "203.0.113.9"}
# Holding the wake listener warms the Manager's voice model, whose default address is a machine on the network.
UNREACHABLE_BRAIN = {"manager.cascade_url": "http://127.0.0.1:9/v1"}


@scenario
def open_on_machine(c: Ctx) -> None:
    """Skill reveal, folder picker, file open and fs open, refusals only: a success would open an app or a dialog."""
    folder = c.work / ".agents" / "skills" / "greet"
    folder.mkdir(parents=True)
    (folder / "SKILL.md").write_text("---\nname: greet\ndescription: How to greet.\n---\nSay hello.\n")
    pid = project(c)
    skills_noticed(c, 1)
    c.post(f"/api/skill/greet/reveal?project={pid}", headers=PROXIED)
    c.post(f"/api/skill/nope/reveal?project={pid}")
    c.post("/api/project/pick", {"directory": 1})
    c.post("/api/project/pick", content=b"{not json", headers={"content-type": "application/json"})
    base = f"/api/project/{pid}/file/open"
    c.post(f"{base}?path=hello.txt", headers=PROXIED)
    for query in ("path=missing.txt", "path=missing.txt&reveal=1", "path=../outside", "path=%2Fetc%2Fhosts&reveal=true"):
        c.post(f"{base}?{query}")
    c.post("/api/project/prj_0000000000000000000/file/open?path=hello.txt")
    c.post("/api/fs/open", {"path": str(c.work / "hello.txt"), "action": "open"}, headers=PROXIED)
    c.post("/api/fs/open", {"path": str(c.work / "hello.txt"), "action": "delete"})
    c.post("/api/fs/open", {"action": "open"})
    for path in (str(c.work / "missing.txt"), "relative.txt"):
        c.post("/api/fs/open", {"path": path, "action": "reveal"})


@scenario
def accounts(c: Ctx) -> None:
    """Sign-in refusals, an extra account's life and signing out of the fake key. Nothing signs in, and Claude is
    left alone because its sign-out can reach the system keychain."""
    c.get("/api/provider/openai/login")
    c.post("/api/provider/openai/login", {"method": "carrier-pigeon"})
    for method in ("GET", "POST", "DELETE"):
        c.call(method, "/api/provider/nobody/login")
    c.post("/api/provider/nobody/account", {"label": "x"})
    c.post("/api/provider/mock/account", {"label": "x"})
    c.post("/api/provider/openai/account", {"label": 1})
    made = c.post("/api/provider/openai/account", {"label": "second"})
    account = made["id"]
    c.post(f"/api/provider/{account}/account", {})
    c.patch(f"/api/provider/{account}/account", {"label": "renamed"})
    c.patch(f"/api/provider/{account}/account", {})
    c.patch("/api/provider/openai/account", {"label": "x"})
    c.get(f"/api/provider/{account}/login")
    c.post(f"/api/provider/{account}/login", {"method": "carrier-pigeon"})
    c.delete(f"/api/provider/{account}/account")
    c.delete(f"/api/provider/{account}/account")
    c.delete("/api/provider/openai/login")
    c.get("/api/provider/openai/login")
    c.post("/api/usage", {}, show=False)


@scenario(env={"HF_HUB_OFFLINE": "1", "HF_ENDPOINT": "http://127.0.0.1:9"})
def voice(c: Ctx) -> None:
    """Voice without the extra and without any model: nothing is loaded, fetched or played."""
    c.post("/api/voice/transcribe", content=b"not a wav", headers={"content-type": "audio/wav"})
    c.post("/api/voice/stt/prepare", {})
    c.delete("/api/voice/nothing")
    for target in ("stt", "tts"):
        c.delete(f"/api/voice/{target}")
    sid = c.session()
    c.post("/api/voice/speak", {"session_id": sid})
    c.post("/api/voice/speak", {"session_id": "ses_0000000000000000000"})
    c.post("/api/voice/speak", {"text": "hello", "stream_id": "nobody"})
    c.post("/api/voice/speak/stop", {})
    c.post("/api/push/test", {})


@scenario
def wake(c: Ctx) -> None:
    current = c.get("/api/config", show=False)
    c.patch("/api/config", {"expected_revision": current["revision"], "set": {"wake.acknowledgements": [], **UNREACHABLE_BRAIN}}, show=False)
    stream = c.main.items[0]["data"]["stream_id"]
    holder = {"client_id": "c1", "stream_id": stream}
    c.post("/api/wake/listener", holder)
    c.post("/api/wake/listener", {"client_id": "c1", "stream_id": "stream_gone"})
    c.post("/api/client/view", {**holder, "project": None, "session": None, "panel": None})
    c.post("/api/wake/listener", {"client_id": "other", "stream_id": stream})
    token = c.post("/api/wake/listener", holder)["token"]
    c.ids.append(("wake", token))
    c.get("/api/wake/listener")
    for body in ({"token": "wrong"}, {}, {"token": token}):
        c.post("/api/wake/listener/heartbeat", body)
    c.post("/api/wake", {"token": token, "phrase": "hey_nexus", "score": 0.9, "at": 1})
    c.post("/api/wake", {"token": token, "phrase": 1})
    c.post("/api/wake", {"token": "wrong", "phrase": "hey_nexus", "score": 0.9, "at": 1})
    c.post("/api/wake/acknowledge", {})
    c.post("/api/wake/acknowledge", {"token": token})
    c.post("/api/wake/acknowledge", {"token": "wrong"})
    c.post("/api/voice/playback", {**holder, "playing": "yes"})
    c.post("/api/voice/playback", {**holder, "playing": True})
    c.get("/api/voice/playback")
    c.post("/api/voice/playback", {**holder, "playing": False})
    c.post("/api/wake/listener/release", {"token": "wrong"})
    c.post("/api/wake/listener/release", {"token": token})
    c.get("/api/wake/listener")


@scenario
def recording_recovery(c: Ctx) -> None:
    """A recording moved to another event stream, then stopped short and completed from the client's spool."""
    def view(stream: str) -> None:
        c.post("/api/client/view", {"client_id": "c1", "stream_id": stream, "project": None, "session": None, "panel": None})

    def transcribed(samples: int) -> None:
        """Transcription (unavailable here) says how far it got on its own clock."""
        def reached() -> bool:
            state = c.raw("GET", f"/api/recordings/{rid}").json()
            return state.get("transcription_progress", {}).get("processed_through") == samples

        c.wait(f"transcription of {samples} samples", reached)
        c.main.quiet(1.0)  # progress is published at most every half second

    stream = c.main.items[0]["data"]["stream_id"]
    view(stream)
    recovery = {"x-recorder-recovery": "r" * 48}
    made = c.post("/api/recordings", {"stream_id": stream, "client_id": "c1", "title": "memo"},
                  headers={**recovery, "idempotency-key": "rec-1"})
    rid = (made.get("recording") or made).get("id")
    lease = made.get("lease") or made.get("lease_token")
    c.ids += [("recording", rid), ("lease", lease)]
    transcribed(0)  # or the first progress lands on either side of the first chunk
    second = c.subscribe("/api/event")
    other = second.items[0]["data"]["stream_id"]
    view(other)
    rebind = f"/api/recordings/{rid}/rebind"
    c.post(rebind, {"stream_id": other, "client_id": "c1"}, headers={"x-recorder-lease": "wrong" * 10})
    c.post(rebind, {"stream_id": "stream_gone", "client_id": "c1"}, headers={"x-recorder-lease": lease})
    c.post(rebind, {"stream_id": other, "client_id": "c1"}, headers={"x-recorder-lease": lease})
    octets = {"content-type": "application/octet-stream"}
    audio = b"\0\0" * 16000
    octets["x-content-sha256"] = hashlib.sha256(audio).hexdigest()
    c.put(f"/api/recordings/{rid}/chunks/0", content=audio, headers={
        **octets, "x-recorder-lease": lease, "x-recorder-stream": other, "x-recorder-client": "c1", "x-sample-start": "0"})
    recover, chunk = f"/api/recordings/{rid}/recover", f"/api/recordings/{rid}/recover/chunks/1"
    spool = {**recovery, **octets, "x-recorder-client": "c1", "x-sample-start": "16000"}
    c.put(chunk, content=b"\0\0" * 16000, headers=spool)  # still recording
    transcribed(16000)
    c.post(f"/api/recordings/{rid}/stop", {"final_sample_count": 32000}, headers={"x-recorder-lease": lease})
    c.main.quiet(1.0)
    second.close()
    c.post(recover, {"client_id": "c1", "final_sample_count": 32000}, headers={"x-recorder-recovery": "w" * 48})
    c.post(recover, {"client_id": "c1"}, headers={})
    c.post(recover, {"client_id": "c1", "final_sample_count": 32000}, headers=recovery)
    c.put(chunk, content=b"\0\0" * 16000, headers={**spool, "x-recorder-recovery": "w" * 48})
    c.put(chunk, content=b"\0\0" * 16000, headers=spool)
    c.put(chunk, content=b"\0\0" * 16000, headers=spool)
    transcribed(32000)
    c.get(f"/api/recordings/{rid}")
    c.get(f"/api/recordings/{rid}/transcript.json")
    c.post(f"/api/recordings/{rid}/transcript/retry", {"scope": "nonsense"})
    missing = "0" * 32
    c.post(f"/api/recordings/{missing}/transcript/retry", {})
    c.get(f"/api/recordings/{missing}/transcript.json")


@scenario
def terminal_stream(c: Ctx) -> None:
    c.get("/api/terminal/term_missing/stream")
    c.get("/api/terminal/term_missing/stream?attachment_id=none")
    pid = project(c)
    made = c.post("/api/terminal", {"project_id": pid, "workspace": str(c.work), "cols": 80, "rows": 24, "client_id": "c1"},
                  show=False)
    tid = made["id"]
    c.ids.append(("terminal", tid))
    c.get(f"/api/terminal/{tid}/stream")
    c.get(f"/api/terminal/{tid}/stream?attachment_id=none")
    attached = c.post(f"/api/terminal/{tid}/attach", {"client_id": "c1"}, show=False)
    aid = attached["attachment_id"]
    c.ids.append(("attachment", aid))
    # What the shell prints varies, so only the answer's head is compared.
    stream = c.subscribe(f"/api/terminal/{tid}/stream?attachment_id={aid}")
    c.note("stream", {"status": stream.status, "type": stream.headers.get("content-type")})
    c.delete(f"/api/terminal/{tid}", show=False)


@scenario
def image(c: Ctx) -> None:
    """An image a message names by path, and every refusal."""
    (c.work / "dot.png").write_bytes(b"\x89PNG\r\n\x1a\n" + b"\0" * 16)
    (c.work / "note.txt").write_text("x")
    sid = c.session()
    c.prompt(sid, "show me", Reply(text="![a](dot.png) ![b](note.txt) ![c](gone.png)"))
    base = f"/api/session/{sid}/image"
    for query in ("", "?src=dot.png", "?src=note.txt", "?src=gone.png", "?src=other.png", "?src=https://a.example/x.png"):
        c.get(base + query)


@scenario(env={"PATH": "/usr/bin:/bin:/usr/sbin:/sbin"})
def services_refused(c: Ctx) -> None:
    """The configured search URL is not local, so starting is refused before any container runtime is asked."""
    c.post("/api/search/service/start", {})
    c.post("/api/services/search/start", {})
    c.post("/api/services/nothing/start", {})


@scenario
def mcp_login(c: Ctx) -> None:
    """Sign-in state and refusals. No OAuth flow starts: it would open a browser."""
    pid = project(c)
    server = c.root / "mcp_server.py"
    server.write_text(MCP_SERVER)
    # Disabled: when a server connects, and so where its events land, varies.
    entry = {"command": "python3", "args": [str(server)], "enabled": False}
    c.post("/api/mcp", {"name": "echo", "entry": entry})
    c.post(f"/api/project/{pid}/mcp", {"name": "local", "entry": entry})
    c.main.quiet()
    for base in ("/api/mcp/echo", f"/api/project/{pid}/mcp/local", "/api/mcp/nothing", f"/api/project/{pid}/mcp/nothing"):
        c.get(f"{base}/login")
        c.post(f"{base}/login", {})
        c.delete(f"{base}/login")
        c.main.quiet()
        c.get(f"{base}/login")


@scenario
def browser_refused(c: Ctx) -> None:
    """The Nexus browser is never started: what each route says without it, and without the extension's token."""
    sid = c.session()
    c.get("/api/browser", show=False)
    c.post("/api/browser/clear", {})
    c.post("/api/browser/show", {"tab": 1})
    c.post("/api/browser/show", {"tab": "none"})
    c.post("/api/browser/show", {})
    c.post("/api/browser/hide", {})
    c.get("/api/browser/viewer")
    c.get("/api/browser/viewer", headers=PROXIED)
    stream = c.main.items[0]["data"]["stream_id"]
    c.post("/api/browser/client", {})
    c.post("/api/browser/client", {"stream_id": "stream_gone"})
    c.post("/api/browser/client", {"stream_id": stream}, headers=PROXIED)
    c.post("/api/browser/client", {"stream_id": stream})
    for headers in ({}, {"authorization": "Bearer wrong"}):
        c.get("/api/browser/ext/state", headers=headers)  # the main token is not accepted here
        c.post("/api/browser/ext/comment", {}, headers=headers)
        c.post("/api/browser/ext/transcribe", content=b"x", headers=headers)
    c.websocket("/api/browser/ext/connect")
    for body in ({}, {"session_id": sid, "url": "file:///etc/hosts"}, {"session_id": "ses_0000000000000000000", "url": "https://a.example/"}):
        c.post("/api/browser/tabs", body)
    tab = "/api/browser/tabs/none"
    c.post(f"{tab}/input", {})
    c.post(f"{tab}/comment", {"pins": []})
    c.post(f"{tab}/inspect", {})
    c.post(f"{tab}/hit-test/point", {"x": 1, "y": 2})
    c.post(f"{tab}/hit-test/point", {"x": "a"})
    c.post(f"{tab}/hit-test/rect", {"x": 1, "y": 2, "w": 3, "h": 4})
    c.post(f"{tab}/hit-test/rect", {"x": 1, "y": 2, "w": 0, "h": 4})
    c.post(f"{tab}/selection", {})
    c.post(f"{tab}/selection", {"start": {"x": 1, "y": 1}})
    c.post(f"{tab}/animations", {"action": "pause"})
    c.post(f"{tab}/animations", {"action": "rewind"})
    for path in ("input", "inspect", "hit-test/point"):
        c.post(f"{tab}/{path}", {"x": 1, "y": 2}, headers=PROXIED)


PACED = 0.3


@scenario
def manager_call(c: Ctx) -> None:
    """Wake, live voice refusals, a choices card picked and dismissed, a navigation answer and a refused restart."""
    stream = c.main.items[0]["data"]["stream_id"]
    holder = {"stream_id": stream, "client_id": "c1"}
    current = c.get("/api/config", show=False)
    c.patch("/api/config", {"expected_revision": current["revision"], "set": UNREACHABLE_BRAIN}, show=False)
    c.post("/api/manager/wake", {})
    c.post("/api/manager/wake", holder)  # enables the Manager; consent is still missing
    current = c.get("/api/config", show=False)
    c.patch("/api/config", {"expected_revision": current["revision"], "set": {"manager.model": RESPONSES}}, show=False)
    status = c.get("/api/manager")
    c.post("/api/manager/consent", {"accept": True, "version": (status.get("consent") or {}).get("version")})
    c.post("/api/manager/live/start", {"stream_id": stream})  # no call yet
    c.post("/api/manager/live/stop", {"stream_id": stream})
    c.websocket(f"/api/manager/live/audio?stream_id={stream}&token=wrong")
    c.websocket(f"/api/manager/live/audio?stream_id={stream}&token={c.core.token}")
    c.post("/api/manager/start", {**holder, "audio": False})
    c.post("/api/manager/live/start", {})
    c.post("/api/manager/live/stop", {"stream_id": "stream_gone"})
    c.post("/api/manager/live/stop", {"stream_id": stream})
    c.websocket(f"/api/manager/live/audio?stream_id={stream}&token={c.core.token}")  # no voice open
    # The Manager publishes a preview of streamed text at most every 150 ms: paced, every chunk is one.
    c.fake.add(Reply(tools=[call("show", type="choices", prompt="Which one?", options=["left", "right"])], delay=PACED),
               Reply(text="Pick one.", delay=PACED))
    c.post("/api/manager/say", {"stream_id": stream, "text": "offer me a choice", "source": "typed"})

    def shown() -> str | None:
        status = c.raw("GET", "/api/manager").json()
        card = status.get("card") or (status.get("call") or {}).get("card") or {}
        return card.get("id") if card.get("type") == "choices" else None

    card = c.wait("card", shown)
    c.ids.append(("card", card))
    c.wait("reply", lambda: len(c.fake.requests) == 2)
    c.main.quiet(2.0)
    c.get("/api/manager")
    c.post("/api/manager/card/choose", {"card_id": "none", "option": "left"})
    c.post("/api/manager/card/choose", {"card_id": card, "option": "middle"})
    c.post("/api/manager/card/dismiss", {})
    c.post("/api/manager/card/dismiss", {"card_id": "none", "stream_id": stream})
    c.fake.add(Reply(text="Left it is.", delay=PACED))
    c.post("/api/manager/card/choose", {"card_id": card, "option": "left"})
    c.wait("answer", lambda: len(c.fake.requests) == 3)
    c.main.quiet(2.0)
    c.post("/api/manager/card/dismiss", {"card_id": card, "stream_id": stream})
    result = {"stream_id": stream, "request_id": "nav_unknown", "ok": True}
    c.post("/api/manager/navigate/result", result)
    c.post("/api/manager/navigate/result", {**result, "ok": "yes"})
    c.post("/api/manager/navigate/result", {**result, "stream_id": "stream_gone"})
    c.post("/api/manager/stop", {"stream_id": stream})


@scenario
def restart_refused(c: Ctx) -> None:
    """`/api/restart` while a turn waits for permission: refused. A restart itself would detach a new process."""
    sid = c.session(permission="ask")
    c.fake.add(Reply(tools=[call("bash", command="echo held")]), Reply(text="done"))
    c.post(f"/api/session/{sid}/prompt", {"text": "go"})
    request = pending(c, f"/api/session/{sid}/permission")[0]
    c.post("/api/restart", {})
    c.post(f"/api/session/{sid}/permission/{request['id']}", {"reply": "allow"})
    c.idle(sid)
