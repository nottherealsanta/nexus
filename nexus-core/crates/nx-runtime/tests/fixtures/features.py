"""Write features.json: child, MCP and skill scenarios against the real Python Runtime.

Run from nexus-core: `uv run python crates/nx-runtime/tests/fixtures/features.py`
The Rust test (src/features_parity.rs) plays the same scenarios and must produce the same record.
"""
from __future__ import annotations

import asyncio
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]
HERE = Path(__file__).resolve().parent
MCP_SERVER = str(HERE / "mcp_server.py")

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
from nexus.llmhub.types import Done, PartDone, Text, TextDelta, ToolCall  # noqa: E402
from nexus.store import Store  # noqa: E402


def call(call_id, tool_name, **args):
    return {"call": {"id": call_id, "name": tool_name, "arguments": json.dumps(args)}}


HELPER = "---\ndescription: Helps\nmodel: mock/child\ncontrol: [session]\n---\nYou help.\n"
SKILL = {
    "name": "deploy",
    "description": "Ship the app. Use when deploying.",
    "body": "# Deploy\nRun it.\n",
    "files": {"references/env.md": "ENV DOC"},
}

SCENARIOS = [
    {
        "name": "waited_child",
        "agent": "orchestrate",
        "helper": True,
        "scripts": {
            "parent": [
                call("c1", "session", agent="helper", prompt="find the answer", title="Find it", wait=True),
                {"text": "parent done"},
            ],
            "child": [{"text": "42"}],
        },
        "actions": [],
    },
    {
        "name": "background_child",
        "agent": "orchestrate",
        "helper": True,
        "scripts": {
            "parent": [
                call("c1", "session", agent="helper", prompt="look", title="Worker", wait=False),
                {"text": "started"},
                {"text": "thanks"},
            ],
            "child": [{"text": "found it", "gate": True}],
        },
        "actions": [
            {"wait_child_gate": True},
            {"wait_parent_idle": True},
            {"release_child": True},
        ],
    },
    {
        "name": "message_idle_child",
        "agent": "orchestrate",
        "helper": True,
        "scripts": {
            "parent": [
                call("c1", "session", agent="helper", prompt="first", title="Helper", wait=True),
                {"text": "first done"},
                call("m1", "message_session", session="{{child}}", message="now the second thing"),
                {"text": "waiting"},
                {"text": "thanks"},
            ],
            "child": [{"text": "answer one"}, {"text": "answer two", "gate": True}],
        },
        "actions": [
            {"settle": True},
            {"prompt_parent": "follow up"},
            {"wait_child_gate": True},
            {"wait_parent_idle": True},
            {"release_child": True},
        ],
    },
    {
        "name": "message_running_child",
        "agent": "orchestrate",
        "helper": True,
        "scripts": {
            "parent": [
                call("c1", "session", agent="helper", prompt="work", title="Worker", wait=False),
                {"text": "started"},
                call("m1", "message_session", session="{{child}}", message="change course"),
                {"text": "waiting"},
                {"text": "thanks"},
            ],
            "child": [{"text": "first", "gate": True}, {"text": "after steer"}],
        },
        "actions": [
            {"wait_child_gate": True},
            {"wait_parent_idle": True},
            {"prompt_parent": "message"},
            {"wait_parent_idle": True},
            {"release_child": True},
        ],
    },
    {
        "name": "fork",
        "agent": "build",
        "helper": False,
        "scripts": {
            "parent": [
                call("c1", "fork", prompt="check the readme"),
                {"text": "fork report"},
                {"text": "parent done"},
            ],
        },
        "actions": [],
    },
    {
        "name": "interrupted_child",
        "agent": "orchestrate",
        "helper": True,
        "scripts": {
            "parent": [
                call("c1", "session", agent="helper", prompt="slow", title="Slow", wait=True),
                {"text": "noted"},
            ],
            "child": [{"text": "never", "gate": True}],
        },
        "actions": [
            {"wait_child_gate": True},
            {"interrupt_child": True},
        ],
    },
    {
        "name": "mcp_call",
        "agent": "build",
        "helper": False,
        "mcp": True,
        "scripts": {
            "parent": [
                call("s1", "mcp_tool_search", query="echo text"),
                call("s2", "mcp_call", tool="fx/echo", arguments={"text": "hello"}),
                {"text": "done"},
            ],
        },
        "actions": [],
    },
    {
        "name": "skill_load",
        "agent": "build",
        "helper": False,
        "skills": [SKILL],
        "scripts": {
            "parent": [
                call("k1", "skill", name="deploy"),
                call("k2", "skill", name="deploy", resource="references/env.md"),
                {"text": "done"},
            ],
        },
        "actions": [],
    },
]


def first_child(runtime, root_id):
    children = runtime.store.children(root_id)
    if not children:
        raise AssertionError("the parent has no child session yet")
    return children[0].id


class Scripted:
    name = "scripted"

    def __init__(self, scripts, runtime, root_cell, key):
        self.scripts = list(scripts)
        self.runtime = runtime
        self.root_cell = root_cell
        self.key = key
        self.entered = asyncio.Event()
        self.release = asyncio.Event()

    def resolve(self, text):
        root_id = self.root_cell.get("root")
        if root_id is None:
            raise AssertionError("root session id is not set yet")
        if "{{child}}" in text:
            text = text.replace("{{child}}", first_child(self.runtime, root_id))
        return text.replace("{{root}}", root_id)

    async def stream(self, request):
        script = self.scripts.pop(0)
        if script.get("gate"):
            self.entered.set()
            await self.release.wait()
        if "call" in script:
            spec = script["call"]
            call_ = ToolCall(spec["id"], spec["name"], self.resolve(spec["arguments"]))
            yield PartDone(call_)
            yield Done("tool_calls")
            return
        text = self.resolve(script["text"])
        yield TextDelta(text)
        yield PartDone(Text(text))
        yield Done("end_turn")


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


def clean_notice(notice, replacements, work_path):
    return {key: replace_ids(value, replacements, work_path) for key, value in notice.items() if key != "duration"}


def clean_event(kind, data, replacements, work_path):
    if kind.startswith(("session.attention", "attention.", "checks.")):
        return None
    if kind == "message.added":
        row = [kind, data.get("role"), data.get("parts")]
    elif kind == "session.status":
        row = [kind, data.get("status")]
    elif kind == "session.error":
        row = [kind, data.get("kind"), data.get("message")]
    elif kind == "permission.replied":
        row = [kind, data.get("allow")]
    elif kind.startswith("input."):
        row = [kind, data.get("mode"), data.get("state")]
    elif kind == "turn.summary":
        row = [kind, data.get("status")]
    elif kind == "artifact.added":
        row = [kind, data.get("mime"), data.get("name"), data.get("bytes"), data.get("source")]
    else:
        row = [kind]
    return replace_ids(row, replacements, work_path)


def build_record(runtime, runtime_store, root_id, work_path):
    root = runtime_store.session(root_id)
    sessions = [root] + sorted(
        (runtime_store.session(sid) for sid in runtime_store.tree_ids(root_id) if sid != root_id),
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
        for stored in runtime_store.messages(session.id):
            payload = runtime_module.message_to_json(stored.message)
            item = {"role": payload["role"], "parts": replace_ids(payload["parts"], replacements, work_path),
                    "delivery": stored.delivery, "origin": stored.origin}
            notices = [clean_notice(notice, replacements, work_path) for notice in stored.notices]
            if notices:
                item["notices"] = notices
            messages.append(item)
        turns = []
        for turn in runtime_store.turns_for_session(session.id):
            error = turn["error"]
            kind = error.get("kind") if isinstance(error, dict) else error
            turns.append([turn["status"], kind])
        session_events = []
        for row in runtime_store.events(session.id, limit=5000):
            cleaned = clean_event(row["type"], row["data"], replacements, work_path)
            if cleaned is not None:
                session_events.append(cleaned)
        sessions_out.append({"role": labels[session.id], "messages": messages, "turns": turns,
                             "events": session_events})
    return {"sessions": sessions_out}


async def wait_all(runtime, root_id, settle=0.25, timeout=20.0):
    loop = asyncio.get_running_loop()
    deadline, empty_since = loop.time() + timeout, None
    while loop.time() < deadline:
        ids = runtime.store.tree_ids(root_id)
        busy = any(sid in runtime.turns for sid in ids)
        if busy:
            empty_since = None
        elif empty_since is None:
            empty_since = loop.time()
        elif loop.time() - empty_since >= settle:
            return
        await asyncio.sleep(0.01)
    raise AssertionError(f"turns did not settle: {list(runtime.turns)}")


async def wait_parent_idle(runtime, root_id, timeout=20.0):
    loop = asyncio.get_running_loop()
    deadline = loop.time() + timeout
    while root_id in runtime.turns:
        if loop.time() >= deadline:
            raise AssertionError("the parent turn did not end")
        await asyncio.sleep(0.01)


def write_file(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def setup_scenario(scenario, project_dir):
    config = work / "home" / "config.toml"
    if config.exists():
        config.unlink()
    skills_root = work / "user" / ".agents" / "skills"
    if skills_root.exists():
        shutil.rmtree(skills_root)
    write_file(project_dir / "README.md", "hello\n")
    if scenario.get("helper"):
        write_file(project_dir / ".agents" / "agents" / "helper.md", HELPER)
    if scenario.get("mcp"):
        config.write_text(
            f'[mcp.servers.fx]\ncommand = {json.dumps(sys.executable)}\nargs = [{json.dumps(MCP_SERVER)}]\n'
        )
    for skill in scenario.get("skills", []):
        folder = skills_root / skill["name"]
        write_file(folder / "SKILL.md",
                   f"---\nname: {skill['name']}\ndescription: {skill['description']}\n---\n\n{skill['body']}")
        for relative, content in skill.get("files", {}).items():
            write_file(folder / relative, content)


async def play(scenario, project_dir):
    setup_scenario(scenario, project_dir)
    store = Store(work / f"{scenario['name']}.db")
    bus = Bus()
    runtime = runtime_module.Runtime(store, bus)
    runtime.background_requests = False
    root_cell = {}
    providers = {
        key: Scripted(scripts, runtime, root_cell, key)
        for key, scripts in scenario["scripts"].items()
    }
    runtime_module.provider_for = lambda ref: (providers[ref.partition("/")[2]], ref.partition("/")[2])
    project = runtime.open_project(str(project_dir))
    session = await runtime.create_session_ready(
        project, inline=True, title="t", model="mock/parent", permission="allow", agent=scenario["agent"],
    )
    root_id = session.id
    root_cell.update({"root": root_id})
    runtime.prompt(root_id, "go")
    for action in scenario["actions"]:
        if action.get("settle"):
            await wait_all(runtime, root_id)
        elif action.get("wait_child_gate"):
            await providers["child"].entered.wait()
        elif action.get("wait_parent_idle"):
            await wait_parent_idle(runtime, root_id)
        elif action.get("release_child"):
            providers["child"].release.set()
        elif "prompt_parent" in action:
            runtime.prompt(root_id, action["prompt_parent"])
        elif action.get("interrupt_child"):
            child_id = first_child(runtime, root_id)
            await runtime.interrupt(child_id)
    await wait_all(runtime, root_id)
    record = build_record(runtime, store, root_id, str(work))
    await runtime.shutdown()
    return record


async def main():
    out = []
    for scenario in SCENARIOS:
        project_dir = work / scenario["name"]
        project_dir.mkdir()
        expected = await play(scenario, project_dir)
        out.append({**scenario, "expected": expected})
    (HERE / "features.json").write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n")


asyncio.run(main())
