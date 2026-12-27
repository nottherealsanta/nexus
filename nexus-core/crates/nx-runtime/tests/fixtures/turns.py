"""Write turns.json: what the Python Runtime stores and publishes for scripted turns.

The Rust test (src/tests.rs) plays the same scripts and must produce the same record.
Run from nexus-core: `uv run python crates/nx-runtime/tests/fixtures/turns.py`
"""
from __future__ import annotations

import asyncio
import json
import os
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
sys.path.insert(0, str(ROOT))

import nexus.runtime as runtime_module  # noqa: E402
from nexus.bus import Bus  # noqa: E402
from nexus.llmhub.types import (  # noqa: E402
    Done, PartDone, ProviderError, Text, TextDelta, ToolCall,
)
from nexus.store import Store  # noqa: E402

CALL = {"call": {"id": "c1", "name": "read", "arguments": '{"path": "a.txt"}'}}
BASH = {"call": {"id": "c1", "name": "bash", "arguments": '{"command": "echo hi"}'}}
SCENARIOS = [
    {"name": "text", "requests": [{"text": "hello"}]},
    {"name": "tool", "requests": [CALL, {"text": "done"}]},
    {"name": "allowed", "requests": [BASH, {"text": "done"}], "reply": True},
    {"name": "denied", "requests": [BASH, {"text": "ok"}], "reply": False},
    {"name": "interrupted", "requests": [{"text": "par", "hang": True}], "interrupt": True},
    {"name": "retry", "requests": [{"error": 503}, {"text": "ok"}]},
    {"name": "failed", "requests": [{"error": 400}]},
    {"name": "steer", "requests": [{**CALL, "gate": True}, {"text": "done"}], "add": "steer"},
    {"name": "queue", "requests": [{"text": "one", "gate": True}, {"text": "two"}], "add": "queue"},
]


class Scripted:
    name = "scripted"

    def __init__(self, requests):
        self.requests = list(requests)
        self.entered = asyncio.Event()
        self.release = asyncio.Event()

    def body(self, request):
        return {}

    async def stream(self, request):
        script = self.requests.pop(0)
        if "error" in script:
            raise ProviderError("boom", status=script["error"], phase="response")
        if script.get("gate"):
            self.entered.set()
            await self.release.wait()
        if "call" in script:
            yield PartDone(ToolCall(**script["call"]))
            yield Done("tool_calls")
            return
        yield TextDelta(script["text"])
        if script.get("hang"):
            self.entered.set()
            await asyncio.Event().wait()
        yield PartDone(Text(script["text"]))
        yield Done("end_turn")


def clean(kind, data):
    """The facts of an event that do not depend on ids or clocks."""
    if kind == "message.added":
        return [kind, data["role"], data["parts"]]
    if kind == "session.status":
        return [kind, data["status"]]
    if kind == "session.error":
        return [kind, data["kind"], data["message"]]
    if kind == "permission.replied":
        return [kind, data["allow"]]
    if kind.startswith("input."):
        return [kind, data.get("mode"), data.get("state")]
    if kind == "turn.summary":
        return [kind, data["status"]]
    return [kind]


async def play(scenario, project_dir):
    provider = Scripted(scenario["requests"])
    runtime_module.provider_for = lambda ref: (provider, ref.partition("/")[2])
    store = Store(work / f"{scenario['name']}.db")
    bus = Bus()
    events = []
    bus.observers.append(lambda kind, data: events.append((kind, data)))
    runtime = runtime_module.Runtime(store, bus)
    runtime.background_requests = False
    bus.observers.insert(0, lambda kind, data: None)
    project = runtime.open_project(str(project_dir))
    session = runtime.create_session(project, title="t", model="mock/scripted", permission="ask")
    events.clear()
    runtime.prompt(session.id, "go")

    async def idle():
        while runtime.turns:
            await asyncio.sleep(0.005)

    if "reply" in scenario:
        while not runtime.pending_approvals(session.id):
            await asyncio.sleep(0.005)
        approval = runtime.pending_approvals(session.id)[0]
        runtime.reply(session.id, approval["id"], scenario["reply"])
    if scenario.get("interrupt"):
        await provider.entered.wait()
        await asyncio.gather(runtime.interrupt(session.id), runtime.interrupt(session.id))
    if "add" in scenario:
        await provider.entered.wait()
        runtime.prompt(session.id, "also", mode=scenario["add"])
        provider.release.set()
    await asyncio.wait_for(idle(), 20)
    turns = store.turns_for_session(session.id)
    record = {
        "messages": [
            {"role": m.message.role, "parts": runtime_module.message_to_json(m.message)["parts"]}
            for m in store.messages(session.id)
        ],
        "events": [clean(k, d) for k, d in events if not k.startswith(("session.attention", "attention.", "checks."))],
        "turns": [[t["status"], (t["error"] or {}).get("kind") if isinstance(t["error"], dict) else t["error"]]
                  for t in turns],
    }
    await runtime.shutdown()
    return record


async def main():
    out = []
    for scenario in SCENARIOS:
        project_dir = work / scenario["name"]
        project_dir.mkdir()
        (project_dir / "a.txt").write_text("alpha\n")
        out.append({**scenario, "expected": await play(scenario, project_dir)})
    (HERE / "turns.json").write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n")


asyncio.run(main())
