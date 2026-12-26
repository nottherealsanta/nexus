"""Write workers.json: external-worker scenarios against the real Python Runtime.

Run from nexus-core: `uv run python crates/nx-runtime/tests/fixtures/workers.py`
The Rust test (src/workers_parity.rs) plays the same scenarios and must produce the same record.
No real Claude, Codex or other agent CLI is started: the only CLI is the fake ACP script beside this file.
"""
from __future__ import annotations

import asyncio
import inspect
import json
import os
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[5]
HERE = Path(__file__).resolve().parent
FIXTURE = HERE / "fake_worker_acp.py"

work = Path(tempfile.mkdtemp()).resolve()
os.environ["HOME"] = str(work / "user")
os.environ["NEXUS10_HOME"] = str(work / "home")
os.environ["NEXUS_RETRY_BASE_DELAY"] = "0"
os.environ["NEXUS10_DEV"] = "1"
(work / "user").mkdir()
(work / "home").mkdir(mode=0o700)
launcher = work / "fake-agy"
launcher.write_text(f"#!{sys.executable}\nimport runpy\nrunpy.run_path({str(FIXTURE)!r}, run_name='__main__')\n")
launcher.chmod(0o700)
os.environ["NEXUS10_AGY_CLI"] = str(launcher)
sys.path.insert(0, str(ROOT))

import nexus.runtime as runtime_module  # noqa: E402
from nexus.bus import Bus  # noqa: E402
from nexus.config import ConfigFile  # noqa: E402
from nexus.llmhub.hub import provider_for as real_provider_for  # noqa: E402
from nexus.llmhub.types import Done, PartDone, Text, TextDelta, ToolCall  # noqa: E402
from nexus.store import Store  # noqa: E402

MODEL = "agy/gemini-test"
HELPER = "---\ndescription: Worker helper\nmodel: agy/gemini-test\ncontrol: [session]\n---\nYou help.\n"
WORKER_AGENT = "---\ndescription: Worker agent\nmodel: agy/gemini-test\n---\nYou work.\n"


def configure(workers: bool) -> None:
    config = ConfigFile()
    config.path.parent.mkdir(parents=True, exist_ok=True)
    config.patch(config.read()["revision"], {"workers.antigravity": workers}, [])


class Scripted:
    name = "scripted"

    def __init__(self, scripts):
        self.scripts = list(scripts)

    async def stream(self, request):
        script = self.scripts.pop(0)
        if "call" in script:
            spec = script["call"]
            yield PartDone(ToolCall(spec["id"], spec["name"], json.dumps(spec["arguments"])))
            yield Done("tool_calls")
            return
        text = script["text"]
        yield TextDelta(text)
        yield PartDone(Text(text))
        yield Done("end_turn")


async def idle(rt) -> None:
    for _ in range(1000):
        if not rt.turns:
            return
        await asyncio.sleep(0.01)
    raise AssertionError("turns did not finish")


async def until(check, timeout=10):
    async with asyncio.timeout(timeout):
        while not (value := check()):
            await asyncio.sleep(0.01)
    return value


def replace_ids(value, replacements, work_path):
    if isinstance(value, str):
        for old, new in replacements:
            value = value.replace(old, new)
        return value.replace(work_path, "<WORK>")
    if isinstance(value, list):
        return [replace_ids(item, replacements, work_path) for item in value]
    if isinstance(value, dict):
        return {key: replace_ids(item, replacements, work_path) for key, item in value.items()}
    return value


WORKER_KEYS = ("provider", "label", "transport", "status", "error", "usage", "model", "directory",
               "permission_mode", "effort", "session_id", "context_complete", "disclosure", "not_applied",
               "settings", "mcp", "denied_actions", "notes")


def clean_worker(worker):
    if not isinstance(worker, dict):
        return worker
    out = {key: worker[key] for key in WORKER_KEYS if key in worker}
    if "policy_fingerprint" in worker:
        out["has_policy_fingerprint"] = bool(worker["policy_fingerprint"])
    if "pid" in worker:
        out["has_pid"] = isinstance(worker["pid"], int) and worker["pid"] > 0
    return out


def clean_event(kind, data, replacements, work_path):
    if kind.startswith(("session.attention", "attention.", "checks.")) or kind in (
            "session.created", "session.snapshot", "session.updated", "turn.started", "request.started",
            "turn_request"):
        return None
    if kind == "session.worker":
        row = [kind, clean_worker(data)]
    elif kind == "message.added":
        row = [kind, data.get("role"), data.get("parts")]
    elif kind == "session.status":
        row = [kind, data.get("status")]
    elif kind == "session.error":
        row = [kind, data.get("kind"), data.get("message")]
    elif kind == "permission.asked":
        row = [kind, data.get("tool")]
    elif kind == "permission.replied":
        row = [kind, data.get("allow"), data.get("outcome")]
    elif kind.startswith("input."):
        row = [kind, data.get("mode"), data.get("state")]
    elif kind == "turn.summary":
        error = data.get("error")
        row = [kind, data.get("status"), error.get("kind") if isinstance(error, dict) else error]
    elif kind == "session.escalated":
        row = [kind, data.get("needed"), data.get("why")]
    elif kind == "session.notified":
        notice = data.get("notice") or {}
        if isinstance(notice, dict):
            notice = {key: notice.get(key) for key in ("kind", "state", "session_id", "agent", "title", "model",
                                                       "effort")}
        row = [kind, data.get("from"), notice]
    else:
        row = [kind]
    return replace_ids(row, replacements, work_path)


def build_record(rt, store, root_id, work_path, probes=None):
    root = store.session(root_id)
    sessions = [root] + sorted(
        (store.session(sid) for sid in store.tree_ids(root_id) if sid != root_id),
        key=lambda s: (s.created, s.parent_call_id or ""),
    )
    labels = {root.id: "root"}
    for index, session in enumerate(sessions[1:]):
        labels[session.id] = f"child{index}"
    replacements = sorted(((sid, f"<{label}>") for sid, label in labels.items()),
                          key=lambda item: len(item[0]), reverse=True)
    sessions_out = []
    for session in sessions:
        messages = []
        for stored in store.messages(session.id):
            payload = runtime_module.message_to_json(stored.message)
            item = {"role": payload["role"], "parts": replace_ids(payload["parts"], replacements, work_path),
                    "delivery": stored.delivery, "origin": stored.origin}
            notices = [{key: replace_ids(value, replacements, work_path) for key, value in notice.items()
                        if key != "duration"} for notice in stored.notices]
            if notices:
                item["notices"] = notices
            messages.append(item)
        turns = []
        for turn in store.turns_for_session(session.id):
            error = turn["error"]
            kind = error.get("kind") if isinstance(error, dict) else error
            turns.append([turn["status"], kind])
        events = []
        for row in store.events(session.id, limit=5000):
            cleaned = clean_event(row["type"], row["data"], replacements, work_path)
            if cleaned is not None:
                events.append(cleaned)
        view = rt.session_json(session)
        view = {
            "agent": view.get("agent"), "model": view.get("model"), "effort": view.get("effort"),
            "permission": view.get("permission"), "tools": view.get("tools"),
            "worker": clean_worker(view.get("worker")),
            "tokens": view.get("tokens") if session.parent_id else "<root>",
        }
        sessions_out.append({
            "role": labels[session.id], "messages": messages, "turns": turns, "events": events,
            "view": replace_ids(view, replacements, work_path),
        })
    record = {"sessions": sessions_out}
    if probes is not None:
        record["probes"] = replace_ids(probes, replacements, work_path)
    return record


def new_case(name, scenario=None, helper=False, worker_agent=False, workers=True, scripts=None):
    project_dir = work / name
    project_dir.mkdir()
    if scenario is not None:
        (project_dir / "acp-scenario.txt").write_text(scenario, encoding="utf-8")
    if helper:
        folder = project_dir / ".agents" / "agents"
        folder.mkdir(parents=True)
        (folder / "helper.md").write_text(HELPER)
    if worker_agent:
        folder = project_dir / ".agents" / "agents"
        folder.mkdir(parents=True, exist_ok=True)
        (folder / "worker-agent.md").write_text(WORKER_AGENT)
    configure(workers)
    store = Store(work / f"{name}.db")
    bus = Bus()
    rt = runtime_module.Runtime(store, bus)
    rt.background_requests = False
    providers = {key: Scripted(value) for key, value in (scripts or {"parent": []}).items()}
    runtime_module.provider_for = (
        lambda ref: (providers[ref.partition("/")[2]], ref.partition("/")[2])
        if ref.startswith("mock/") else real_provider_for(ref)
    )
    project = rt.open_project(str(project_dir))
    return rt, store, project, project_dir, providers


async def case_text_finish():
    rt, store, project, _, _ = new_case("text_finish", "text")
    root = rt.create_session(project, title=None, model="mock/parent", permission=None)
    child = rt.create_session(project, title=None, model=MODEL, permission="allow", parent=root)
    rt.prompt(child.id, "finish this")
    await idle(rt)
    record = build_record(rt, store, root.id, str(work))
    await rt.shutdown()
    return record


async def case_fail():
    rt, store, project, _, _ = new_case("fail", "fail")
    root = rt.create_session(project, title=None, model="mock/parent", permission=None)
    child = rt.create_session(project, title=None, model=MODEL, permission="allow", parent=root)
    rt.prompt(child.id, "break")
    await idle(rt)
    record = build_record(rt, store, root.id, str(work))
    await rt.shutdown()
    return record


async def case_needs_attention():
    rt, store, project, _, _ = new_case("needs_attention", "auth")
    root = rt.create_session(project, title=None, model="mock/parent", permission=None)
    child = rt.create_session(project, title=None, model=MODEL, permission="allow", parent=root)
    rt.prompt(child.id, "sign in")
    await idle(rt)
    record = build_record(rt, store, root.id, str(work))
    await rt.shutdown()
    return record


async def case_queued_followup():
    rt, store, project, _, _ = new_case("queued_followup", "permission")
    root = rt.create_session(project, title=None, model="mock/parent", permission=None)
    child = rt.create_session(project, title=None, model=MODEL, permission="ask", parent=root)
    rt.prompt(child.id, "first request")
    [pending] = await until(lambda: rt.pending_approvals(child.id))
    queued = rt.prompt(child.id, "follow-up", mode="queue")
    probes = {}
    for name, operation in [
        ("interrupt_prompt", lambda: rt.interrupt_prompt(child.id, "replace")),
        ("interrupt_input", lambda: rt.interrupt_input(child.id, queued["input_id"])),
        ("message_interrupt", lambda: rt._message_child(root.id, {
            "session": child.id, "message": "change", "mode": "interrupt"})),
    ]:
        try:
            value = operation()
            if inspect.isawaitable(value):
                value = await value
            probes[name] = {"ok": value}
        except Exception as exc:
            probes[name] = {"error": str(exc)}
    rt.reply(child.id, pending["id"], True)
    await idle(rt)
    record = build_record(rt, store, root.id, str(work), probes)
    await rt.shutdown()
    return record


async def case_cancelled():
    rt, store, project, project_dir, _ = new_case("cancelled", "cancel")
    root = rt.create_session(project, title=None, model="mock/parent", permission=None)
    child = rt.create_session(project, title=None, model=MODEL, permission="allow", parent=root)
    rt.prompt(child.id, "slow")
    marker = project_dir / "acp-marker.txt"
    await until(lambda: marker.exists() and marker.read_text(encoding="utf-8") == "started")
    await rt.interrupt(child.id)
    await idle(rt)
    record = build_record(rt, store, root.id, str(work))
    await rt.shutdown()
    return record


async def case_report_label():
    scripts = {
        "parent": [
            {"call": {"id": "c1", "name": "session",
                      "arguments": {"agent": "helper", "prompt": "work", "title": "Worker", "wait": True}}},
            {"text": "parent done"},
        ],
    }
    rt, store, project, _, _ = new_case("report_label", "text", helper=True, scripts=scripts)
    root = rt.create_session(project, title=None, model="mock/parent", permission="allow", agent="orchestrate")
    rt.prompt(root.id, "go")
    await idle(rt)
    record = build_record(rt, store, root.id, str(work))
    await rt.shutdown()
    return record


async def case_refusals():
    rt, store, project, project_dir, _ = new_case("refusals", "text", worker_agent=True)
    root = rt.create_session(project, title=None, model="mock/parent", permission=None)
    child = rt.create_session(project, title=None, model=MODEL, permission="allow", parent=root)
    normal = rt.create_session(project, title=None, model=None, permission="allow", parent=root)
    other = project_dir / "other"
    other.mkdir()

    async def probe(name, operation):
        try:
            value = operation()
            if inspect.isawaitable(value):
                value = await value
            probes[name] = {"ok": value is not None}
        except Exception as exc:
            probes[name] = {"error": str(exc)}

    probes = {}
    await probe("remember_model_root", lambda: rt.remember_model("build", MODEL))
    await probe("create_root_external", lambda: rt.create_session(
        project, title=None, model=MODEL, permission=None))
    await probe("create_child_claude", lambda: rt.create_session(
        project, title=None, model="claude-code/claude-sonnet-5-5", permission="allow", parent=root))
    await probe("update_root_external", lambda: rt.update_session(root.id, model=MODEL))
    await probe("update_worker_model", lambda: rt.update_session(child.id, model="mock/other"))
    await probe("update_worker_agent", lambda: rt.update_session(child.id, agent="build"))
    await probe("update_worker_directory", lambda: rt.update_session(child.id, directory=str(other)))
    await probe("update_worker_permission", lambda: rt.update_session(child.id, permission="ask"))
    await probe("update_worker_effort", lambda: rt.update_session(child.id, effort="high"))
    await probe("update_worker_disabled", lambda: rt.update_session(child.id, disabled_tools=[]))
    await probe("update_normal_to_worker_agent", lambda: rt.update_session(normal.id, agent="worker-agent"))
    await probe("change_directory_worker", lambda: rt.change_directory(child.id, str(other), source="api"))
    await probe("oneshot_worker", lambda: rt._oneshot_request(rt.session(child.id), "title"))
    await probe("btw_worker", lambda: rt.btw(child.id, "side"))
    await probe("handoff_worker", lambda: rt.handoff(child.id))
    await probe("fork_worker", lambda: rt._fork(rt.session(child.id), "side", title=None, call_id=None))
    await probe("continue_worker", lambda: rt.continue_session(child.id))
    await probe("images_worker", lambda: rt.prompt(
        child.id, "look", images=[{"name": "a.png", "data_url": "data:image/png;base64,AA=="}]))

    def agent_root():
        with rt.store.db:
            rt.store.db.execute("update session set model = ? where id = ?", (MODEL, root.id))
        try:
            return rt._agent(rt.session(root.id))
        finally:
            with rt.store.db:
                rt.store.db.execute("update session set model = ? where id = ?", ("mock/parent", root.id))

    await probe("agent_root_external", agent_root)
    configure(False)
    await probe("prompt_disabled", lambda: rt.prompt(child.id, "off"))
    configure(True)
    record = build_record(rt, store, root.id, str(work), probes)
    await rt.shutdown()
    return record


CASES = [
    ("text_finish", case_text_finish),
    ("fail", case_fail),
    ("needs_attention", case_needs_attention),
    ("queued_followup", case_queued_followup),
    ("cancelled", case_cancelled),
    ("report_label", case_report_label),
    ("refusals", case_refusals),
]


async def main():
    out = []
    for name, run in CASES:
        expected = await run()
        out.append({"name": name, "expected": expected})
    (HERE / "workers.json").write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n")


asyncio.run(main())
