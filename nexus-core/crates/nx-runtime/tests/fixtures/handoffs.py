"""Write handoffs.json: titles, `/btw`, manual/automatic/stopped handoffs as the Python Runtime
records them. The Rust test (`src/handoff_parity.rs`) plays the same scenarios and must produce the
same record.

Run from nexus-core: `uv run python crates/nx-runtime/tests/fixtures/handoffs.py`
"""
from __future__ import annotations

import asyncio
import json
import os
import re
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]
HERE = Path(__file__).resolve().parent

work = Path(tempfile.mkdtemp()).resolve()
os.environ["HOME"] = str(work / "user")
os.environ["NEXUS10_HOME"] = str(work / "home")
os.environ["NEXUS_RETRY_BASE_DELAY"] = "0"
os.environ["NEXUS10_DEV"] = "1"
(work / "user").mkdir()
(work / "home").mkdir(mode=0o700)
(work / "home" / "cache").mkdir(mode=0o700, exist_ok=True)
(work / "home" / "cache" / "models.dev.json").write_text(json.dumps({
    "anthropic": {"models": {"m": {
        "name": "Test M", "tool_call": True, "reasoning": True,
        "modalities": {"input": ["text"], "output": ["text"]},
        "limit": {"context": 1000, "output": 100},
        "cost": {"input": 1.0, "output": 2.0, "cache_read": 0.5},
    }}},
}))
sys.path.insert(0, str(ROOT))

import nexus.runtime as runtime_module  # noqa: E402
from nexus.bus import Bus  # noqa: E402
from nexus.llmhub.types import Done, PartDone, Text, TextDelta, Usage  # noqa: E402
from nexus.store import Store  # noqa: E402

ID_RE = re.compile(r"\b(ses|msg|trn|req|att|hnd|btw|prj|call)_[0-9a-f]{6,}")
HANDOFF_EVENTS = ("session.handoff_started", "session.handoff_stopping", "session.handoff_stopped",
                  "session.handoff_failed", "session.handoff_removed", "session.handoff", "oneshot")
SCENARIOS = [
    {"name": "title", "kind": "title",
     "requests": [{"text": "Title: Fix The Login Bug."}]},
    {"name": "btw", "kind": "btw",
     "requests": [{"text": "parent answer"}, {"text": "hello from btw"}]},
    {"name": "manual", "kind": "handoff_manual",
     "requests": [{"text": "done"},
                  {"text": "## Goal\nContinue\n\nCarry sub agents: none"},
                  {"text": "continued"}]},
    {"name": "auto", "kind": "handoff_auto", "background": True,
     "requests": [{"text": "first answer", "usage": 350000},
                  {"text": "## Goal\nContinue the work"},
                  {"text": "continued answer", "usage": 5}]},
    {"name": "stopped", "kind": "handoff_stopped",
     "requests": [{"text": "done"}, {"text": "never", "gate": True}]},
]


class Scripted:
    name = "scripted"

    def __init__(self, requests):
        self.requests = list(requests)
        self.seen: list[dict] = []
        self.first_instructions: str | None = None
        self.first_tools: int | None = None
        self.entered = asyncio.Event()
        self.release = asyncio.Event()

    def body(self, request):
        return {}

    async def stream(self, request):
        self.seen.append(request_facts(request, self))
        step = self.requests.pop(0)
        if step.get("gate"):
            self.entered.set()
            await self.release.wait()
        text = step["text"]
        yield TextDelta(text)
        yield PartDone(Text(text))
        if step.get("usage") is not None:
            yield Usage(input_tokens=step["usage"], output_tokens=5)
        yield Done("end_turn")


def norm(value):
    if isinstance(value, str):
        return ID_RE.sub(lambda m: f"<{m.group(1)}>", value)
    if isinstance(value, list):
        return [norm(v) for v in value]
    if isinstance(value, dict):
        return {k: norm(v) for k, v in value.items()}
    return value


def parts_facts(parts):
    return norm([p.get("text") if p.get("type") == "text" else p for p in parts])


def message_facts(stored):
    return {
        "role": stored.message.role,
        "parts": parts_facts(runtime_module.message_to_json(stored.message)["parts"]),
        "delivery": stored.delivery,
        "origin": stored.origin,
        "notices": norm(list(stored.notices)),
    }


def messages_facts(messages):
    return [message_facts(m) for m in messages]


def request_facts(request, provider):
    last_user = None
    for message in request.messages:
        if message.role == "user":
            last_user = "".join(p.text for p in message.parts if isinstance(p, Text))
    instructions_same = (provider.first_instructions is None
                         or provider.first_instructions == request.instructions)
    if provider.first_instructions is None:
        provider.first_instructions = request.instructions
    tools_same = provider.first_tools is None or provider.first_tools == len(request.tools)
    if provider.first_tools is None:
        provider.first_tools = len(request.tools)
    return {
        "model": request.model,
        "instructions_matches_first": instructions_same,
        "tools": len(request.tools),
        "tools_matches_first": tools_same,
        "message_count": len(request.messages),
        "last_user": norm(last_user) if last_user is not None else None,
    }


def session_facts(j):
    fork = j.get("fork")
    return norm({
        "title": j["title"], "kind": j["kind"], "agent": j["agent"], "model": j["model"],
        "permission": j["permission"], "effort": j["effort"],
        "launched_by": j["launched_by"], "parent_id": j["parent_id"],
        "parent_call_id": j["parent_call_id"], "continued_from": j["continued_from"],
        "continued_to": j["continued_to"], "carried_to": j["carried_to"],
        "state": j["state"], "handing_off": j["handing_off"],
        "handoff": ({"reason": j["handoff"]["reason"], "status": j["handoff"]["status"]}
                    if j.get("handoff") else None),
        "stopped_handoffs": [{"id": row["id"]} for row in j.get("stopped_handoffs") or []],
        "fork": ({"parent_id": fork["parent_id"], "inherited": fork["inherited"],
                  "btw": fork.get("btw"), "calls": fork.get("calls"), "max_steps": fork.get("max_steps"),
                  "has_cache_key": bool(fork.get("cache_key"))} if fork else None),
        "directory_same_as_starting": j["directory"] == j["starting_directory"],
    })


def handoff_row_facts(row):
    if row is None:
        return None
    return norm({
        "id": row["id"], "session_id": row["session_id"], "reason": row["reason"], "status": row["status"],
        "to_session_id": row.get("to_session_id"), "error": row.get("error"),
    })


def error_facts(exc):
    return {"code": getattr(exc, "code", None), "message": str(exc)}


def clean(kind, data):
    if kind.startswith(("session.attention", "attention.", "checks.")):
        return None
    if kind == "message.added":
        return [kind, data["role"], parts_facts(data["parts"]), data.get("delivery"),
                data.get("origin"), norm(data.get("notices") or [])]
    if kind == "session.status":
        return [kind, data["status"]]
    if kind == "session.error":
        return [kind, data["kind"], norm(data["message"])]
    if kind == "turn.summary":
        return [kind, data["status"]]
    if kind == "oneshot":
        return [kind, data["kind"], norm(data["text"]), data.get("model"), data.get("usage"),
                norm(data["request"])]
    if kind == "btw.started":
        return [kind, norm(data["question"]), data["request_id"], data["inherited"]]
    if kind == "session.handoff_started":
        return [kind, data["reason"]]
    if kind == "session.handoff":
        return [kind, data["reason"]]
    if kind == "session.handoff_failed":
        return [kind, data["reason"], norm(data["error"])]
    if kind in ("session.handoff_stopping", "session.handoff_stopped", "session.handoff_removed"):
        return [kind]
    if kind.startswith("input."):
        return [kind, data.get("mode"), data.get("state")]
    return [kind]


async def idle(rt):
    async def done():
        while rt.turns:
            await asyncio.sleep(0.005)
    await asyncio.wait_for(done(), 20)


def observe(events, handoff_ids):
    def seen(kind, data):
        if kind == "session.handoff_started":
            handoff_ids.append(data["handoff_id"])
        item = clean(kind, data)
        if item is not None:
            events.append(item)
    return seen


async def play(scenario, project_dir):
    provider = Scripted(scenario["requests"])
    runtime_module.provider_for = lambda ref: (provider, ref.partition("/")[2])
    store = Store(work / f"{scenario['name']}.db")
    bus = Bus()
    events: list = []
    handoff_ids: list[str] = []
    bus.observers.append(observe(events, handoff_ids))
    runtime = runtime_module.Runtime(store, bus)
    runtime.background_requests = bool(scenario.get("background", False))
    project = runtime.open_project(str(project_dir))
    kind = scenario["kind"]
    project_json = None
    if kind == "title":
        session = runtime.create_session(project, title="New chat", model="claude/m", permission="allow")
        events.clear()
        await runtime._retitle(session.id, "Fix the login bug in the auth flow", "New chat")
        record = {
            "kind": kind,
            "title": runtime.session(session.id).title,
            "seen": provider.seen,
            "events": list(events),
        }
    elif kind == "btw":
        parent = runtime.create_session(project, title="Parent", model="claude/m", permission="allow")
        runtime.prompt(parent.id, "hello")
        await idle(runtime)
        before = messages_facts(store.messages(parent.id))
        events.clear()
        result = await runtime.btw(parent.id, "what does the readme say?", request_id="btw_fixed")
        await idle(runtime)
        child = runtime.session(result["session"])
        record = {
            "kind": kind,
            "result": norm({"request_id": result["request_id"], "inherited": result["inherited"],
                            "inherited_context": result["inherited_context"]}),
            "parent_same": messages_facts(store.messages(parent.id)) == before,
            "parent_messages": before,
            "child": session_facts(runtime.session_json(child)),
            "child_messages": messages_facts(store.messages(child.id)),
            "seen": provider.seen,
            "events": list(events),
        }
    elif kind == "handoff_manual":
        session = runtime.create_session(project, title="Work", model="claude/m", permission="allow")
        runtime.prompt(session.id, "go")
        await idle(runtime)
        events.clear()
        result = await runtime.handoff(session.id, reason="user")
        await idle(runtime)
        new_id = result["to"]
        row_id = result["handoff_id"]
        record = {
            "kind": kind,
            "result": norm({k: result[k] for k in ("from", "to", "reason", "usage", "handoff_id", "summary")}),
            "old": session_facts(runtime.session_json(runtime.session(session.id))),
            "new": session_facts(runtime.session_json(runtime.session(new_id))),
            "old_messages": messages_facts(store.messages(session.id)),
            "new_messages": messages_facts(store.messages(new_id)),
            "row": handoff_row_facts(store.handoff(row_id)),
            "seen": provider.seen,
            "events": list(events),
        }
    elif kind == "handoff_auto":
        parent = runtime.create_session(project, title="Parent", model="claude/m", permission="allow")
        child = runtime.create_session(project, title="Child", model="claude/m", permission="allow",
                                       parent=parent)
        runtime.prompt(child.id, "go")
        await idle(runtime)
        old_json = runtime.session_json(runtime.session(child.id))
        new_id = old_json["continued_to"]
        record = {
            "kind": kind,
            "parent": session_facts(runtime.session_json(runtime.session(parent.id))),
            "old": session_facts(old_json),
            "new": session_facts(runtime.session_json(runtime.session(new_id))),
            "old_messages": messages_facts(store.messages(child.id)),
            "new_messages": messages_facts(store.messages(new_id)),
            "row": handoff_row_facts(store.handoff(handoff_ids[0])),
            "handoff_events": [e for e in events if e[0] in HANDOFF_EVENTS],
            "events_sorted": sorted(json.dumps(e, sort_keys=True, separators=(",", ":")) for e in events),
            "seen": provider.seen,
        }
    elif kind == "handoff_stopped":
        session = runtime.create_session(project, title="Work", model="claude/m", permission="allow")
        runtime.prompt(session.id, "go")
        await idle(runtime)
        events.clear()
        task = asyncio.ensure_future(runtime.handoff(session.id, reason="user"))
        await asyncio.wait_for(provider.entered.wait(), 10)
        active = store.active_handoff(session.id)
        hid = active["id"]
        stop = await runtime.stop_handoff(session.id, hid)
        try:
            await task
            task_error = None
        except BaseException as exc:  # noqa: B036
            task_error = error_facts(exc)
        after_stop = session_facts(runtime.session_json(runtime.session(session.id)))
        row_stopped = handoff_row_facts(store.handoff(hid))
        remove = runtime.remove_handoff(session.id, hid)
        row_removed = handoff_row_facts(store.handoff(hid))
        after_remove = session_facts(runtime.session_json(runtime.session(session.id)))
        stop_again = await runtime.stop_handoff(session.id, hid)
        remove_again = runtime.remove_handoff(session.id, hid)
        record = {
            "kind": kind,
            "active": norm({"reason": active["reason"], "status": active["status"]}),
            "stop": norm(stop),
            "task_error": task_error,
            "after_stop": after_stop,
            "row_stopped": row_stopped,
            "remove": norm(remove),
            "row_removed": row_removed,
            "after_remove": after_remove,
            "stop_again": norm(stop_again),
            "remove_again": norm(remove_again),
            "seen": provider.seen,
            "events": list(events),
        }
    else:
        raise AssertionError(kind)
    await runtime.shutdown()
    return record


async def main():
    out = []
    for scenario in SCENARIOS:
        project_dir = work / scenario["name"]
        project_dir.mkdir()
        (project_dir / "a.txt").write_text("alpha\n")
        out.append({**scenario, "expected": await play(scenario, project_dir)})
    (HERE / "handoffs.json").write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n")


asyncio.run(main())
