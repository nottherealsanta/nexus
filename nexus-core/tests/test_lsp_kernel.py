"""The kernel-only `lsp` function (plans/complete/25-release/16-lsp-kernel.md, 16.3). `nexus.lsp.lookup` is stubbed."""
import asyncio
import json
import sys
import types
from pathlib import Path

import httpx
import pytest
from conftest import remembering
from waiting import until

from nexus import runtime as runtime_module
from nexus.config import ConfigFile
from nexus.hooks import HookRunner, parse_hooks
from nexus.llmhub.types import Done, PartDone, Text, ToolCall
from nexus.server import build_app, make_runtime
from nexus.store import Store
from nexus.tools import ToolError
from nexus.tools.code import SPEC

TOKEN = "t0ken"
PARAGRAPH = SPEC.description.split("\n\n")[-1]


class Scripted:
    name = "scripted"

    def __init__(self):
        self.replies, self.requests, self.gate = [], [], None

    def body(self, req):
        return {"tools": [t.name for t in req.tools]}

    async def stream(self, req):
        self.requests.append(req)
        if self.gate is not None:
            await self.gate.wait()
        parts = self.replies.pop(0)
        for part in parts:
            yield PartDone(part)
        yield Done("tool_calls" if any(isinstance(p, ToolCall) for p in parts) else "end_turn")


class Lookup:
    """Stands in for `nexus.lsp.lookup.lookup`."""

    def __init__(self):
        self.calls, self.cancelled, self.hang, self.probe = [], 0, False, []

    async def __call__(self, manager, workspace, args, *, read_action):
        verdicts = {name: read_action(Path(workspace) / name) for name in self.probe}
        self.calls.append({"manager": manager, "workspace": Path(workspace), "args": args, "read": verdicts})
        if args.get("action") == "bad":
            raise ToolError("unknown action 'bad'")
        if self.hang:
            try:
                await asyncio.Event().wait()
            except asyncio.CancelledError:
                self.cancelled += 1
                raise
        return {"status": "ok", "server": "stub", "items": [{"name": "é"}], "total": 1, "note": ""}


@pytest.fixture
async def env(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    workspace = tmp_path / "proj"
    (workspace / ".agents" / "agents").mkdir(parents=True)
    (workspace / "sub").mkdir()
    (workspace / ".agents" / "agents" / "helper.md").write_text(
        '---\ndescription: Helps\nmodel: scripted/child\npermission:\n  "read(secret*)": deny\n---\nYou help.\n')
    providers = {"parent": Scripted(), "child": Scripted()}
    monkeypatch.setattr(runtime_module, "provider_for",
                        lambda ref: (providers[ref.partition("/")[2]], ref.partition("/")[2]))
    monkeypatch.setattr(runtime_module, "connected", lambda: ["codex"])
    lookup = Lookup()
    module = types.ModuleType("nexus.lsp.lookup")
    module.lookup = lookup
    monkeypatch.setitem(sys.modules, "nexus.lsp.lookup", module)
    store = Store(tmp_path / "nexus.db")
    rt = make_runtime(remembering(store, "scripted/parent"))
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=build_app(rt, token=TOKEN, url="http://test")),
                               base_url="http://test", headers={"authorization": f"Bearer {TOKEN}"})
    events = []
    publish = rt.bus.publish

    def record(kind, data, **kwargs):
        events.append((kind, data))
        return publish(kind, data, **kwargs)

    monkeypatch.setattr(rt.bus, "publish", record)
    yield types.SimpleNamespace(rt=rt, client=client, providers=providers, provider=providers["parent"],
                                workspace=workspace, lookup=lookup, events=events, store=store)
    await rt.shutdown()


def rules(**table):
    path = ConfigFile().path
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("[tools.permission]\n" + "".join(f"{json.dumps(k)} = {json.dumps(v)}\n" for k, v in table.items()))


async def session(env, **fields):
    body = {"directory": str(env.workspace), "permission": "allow", **fields}
    return (await env.client.post("/api/session", json=body)).json()["id"]


async def outputs(env, sid):
    messages = (await env.client.get(f"/api/session/{sid}/message")).json()
    return [p["output"] for m in messages for p in m["parts"] if p["type"] == "tool_result"]


async def turn(env, sid, answer=None):
    """Run one turn, answering every approval with `answer`; returns the approval requests."""
    asked = {}
    await env.client.post(f"/api/session/{sid}/prompt", json={"text": "go"})

    def idle():
        for key, (_, future, request) in list(env.rt.approvals.items()):
            asked[key] = request
            if answer is not None and not future.done():
                future.set_result(answer)
        return not env.rt.turns

    await until(idle, "the turn to finish")
    return list(asked.values())


async def cell(env, sid, code, answer=None, **args):
    env.provider.replies = [[ToolCall(f"c{len(env.provider.requests)}", "code", json.dumps({"code": code, **args}))],
                            [Text("done")]]
    asked = await turn(env, sid, answer)
    return (await outputs(env, sid))[-1], asked


def nested(env):
    return [data for kind, data in env.events if kind == "code.call"]


CALL = 'r = await lsp(action="hover", path="a.py", symbol="x")\nprint(type(r).__name__, r["total"], r["items"][0]["name"])'


async def test_cell_and_gather_get_dicts_with_one_event_per_call_and_no_provider_tool(env):
    sid = await session(env, permission="ask")
    out, asked = await cell(env, sid, CALL)
    assert "dict 1 é" in out and not asked, "read-only like read: no prompt under `ask`"
    out, _ = await cell(env, sid, 'import asyncio\nr = await asyncio.gather(lsp(action="symbols", query="a"), '
                                  'lsp(action="symbols", query="b"))\nprint([x["status"] for x in r])')
    assert "['ok', 'ok']" in out
    assert [c["tool"] for c in nested(env)] == ["lsp"] * 3
    assert json.loads(nested(env)[0]["output"])["server"] == "stub"
    assert env.lookup.calls[0]["workspace"] == env.workspace.resolve()
    assert env.lookup.calls[0]["manager"] is env.rt.lsp
    assert all("lsp" not in [t.name for t in request.tools] for request in env.provider.requests)
    snapshot = env.store.snapshot(sid)
    for key in ("tools", "tool_order", "tool_definitions", "code_initial_tools", "granted_tools"):
        assert "lsp" not in snapshot[key]


async def test_direct_provider_call_is_unknown(env):
    sid = await session(env)
    env.provider.replies = [[ToolCall("d", "lsp", '{"action": "hover"}')], [Text("done")]]
    await turn(env, sid)
    assert (await outputs(env, sid))[-1] == "unknown tool 'lsp'"
    assert not env.lookup.calls


async def test_bad_arguments_are_a_normal_nested_error(env):
    sid = await session(env)
    out, _ = await cell(env, sid, 'try:\n    await lsp(action="bad")\nexcept RuntimeError as e:\n    print(e)')
    assert "unknown action 'bad'" in out and "unknown action" in nested(env)[0]["error"]
    out, _ = await cell(env, sid, 'import asyncio\nr = await asyncio.gather(lsp(action="bad"), lsp(action="hover"))\n'
                                  'print(r[0][:7], r[1]["status"])')
    assert "[error] ok" in out


async def test_failed_cell_keeps_the_dict_in_last_outputs(env):
    sid = await session(env)
    out, _ = await cell(env, sid, 'await lsp(action="hover")\n1 / 0')
    assert "last_outputs" in out
    assert "ok" in (await cell(env, sid, 'print(last_outputs[1]["status"])'))[0]


async def test_hooks_fire_and_a_blocking_hook_blocks(env, monkeypatch):
    def hooks(decision):
        command = [sys.executable, "-c", f"print({json.dumps(json.dumps({'decision': decision, 'context': 'seen'}))})"]
        parsed, problems = parse_hooks({event: [{"name": event, "matcher": "lsp", "command": command}]
                                        for event in ("PreToolUse", "PostToolUse")})
        assert not problems
        monkeypatch.setattr(env.rt, "_hook_runner",
                            lambda s, w: HookRunner(parsed, env.workspace, session_id=s.id))

    sid = await session(env)
    hooks("allow")
    await cell(env, sid, CALL)
    fired = [data["hook"] for kind, data in env.events if kind.startswith("hook")]
    assert {"PreToolUse", "PostToolUse"} <= set(fired) and len(env.lookup.calls) == 1
    hooks("block")
    out, _ = await cell(env, sid, CALL)
    assert "blocked by hook PreToolUse" in out and len(env.lookup.calls) == 1


async def test_tool_budget_counts_the_call(env, monkeypatch):
    sid = await session(env)
    build = env.rt._agent

    def limited(*args, **kwargs):
        agent = build(*args, **kwargs)
        agent.max_tool_calls = 2  # the cell and one lookup
        return agent

    monkeypatch.setattr(env.rt, "_agent", limited)
    out, _ = await cell(env, sid, 'await lsp(action="hover")\nawait lsp(action="hover")')
    assert "budget is exhausted" in out and len(env.lookup.calls) == 1


@pytest.mark.parametrize("table", [{"lsp": "deny"}, {"lsp(a.py)": "deny"}, {"read(*.py)": "deny"}])
async def test_deny_rules_refuse(env, table):
    rules(**table)
    sid = await session(env)
    env.rt.grants[sid] = {"lsp"}
    out, asked = await cell(env, sid, CALL)
    assert "was refused by permission rule" in out and not asked and not env.lookup.calls


@pytest.mark.parametrize("table", [{"lsp": "ask"}, {"read(a.py)": "ask"}, {"lsp(a.py)": "ask", "read(a.py)": "ask"},
                                   {"lsp": "allow", "read(a.py)": "ask"}])
async def test_ask_prompts_exactly_once(env, table):
    rules(**table)
    sid = await session(env)
    out, asked = await cell(env, sid, CALL, answer=True)
    assert [a["tool"] for a in asked] == ["lsp"] and "dict 1" in out and len(env.lookup.calls) == 1
    out, asked = await cell(env, sid, CALL, answer=False)
    assert len(asked) == 1 and "declined" in out and len(env.lookup.calls) == 1


async def test_read_action_maps_verdicts_without_prompting(env):
    rules(**{"read(no*)": "deny", "read(maybe*)": "ask", "read(yes*)": "allow"})
    sid = await session(env, permission="ask")
    env.lookup.probe = ["no.py", "maybe.py", "yes.py", "other.py"]
    _, asked = await cell(env, sid, 'await lsp(action="symbols", query="x")')
    assert env.lookup.calls[0]["read"] == {"no.py": "deny", "maybe.py": "ask", "yes.py": "allow", "other.py": "allow"}
    assert not asked and not [k for k, _ in env.events if k == "permission.asked"]


async def test_extension_tool_named_lsp_wins(env):
    tools = env.workspace / ".agents" / "tools"
    tools.mkdir()
    (tools / "lsp.py").write_text('DESCRIPTION = "mine"\ndef run(args):\n return "user tool"\n')
    sid = await session(env)
    out, _ = await cell(env, sid, "print(await lsp())")
    assert "user tool" in out and not env.lookup.calls
    out, asked = await cell(env, await session(env, permission="ask"), "print(await lsp())", answer=True)
    assert [a["tool"] for a in asked if a["tool"] == "lsp"] == ["lsp"], "not read-only just by its name"


async def test_cancelling_a_cell_cancels_the_lookup(env):
    sid = await session(env)
    env.lookup.hang = True
    out, _ = await cell(env, sid, 'await lsp(action="hover")', timeout_s=1)
    assert "timed out" in out and env.lookup.cancelled == 1
    assert nested(env)[0]["error"] == "interrupted or timed out"


async def test_shared_kernel_uses_the_childs_folder_and_rules(env):
    env.lookup.probe = ["secret.txt"]
    sid = await session(env, agent="orchestrate")
    child = env.providers["child"]
    child.gate = asyncio.Event()
    env.provider.replies = [
        [ToolCall("p1", "code", json.dumps({"code": 'mine = 1\nawait lsp(action="hover")'}))],
        [ToolCall("s", "session", json.dumps({"agent": "helper", "prompt": "look", "wait": True,
                                             "share_kernel": True}))],
        [Text("done")]]
    child.replies = [[ToolCall("k1", "code", json.dumps({"code": 'print(mine)\nawait lsp(action="hover")'}))],
                     [ToolCall("k2", "code", json.dumps({
                         "code": 'await lsp(action="hover", path="secret.txt")'}))],
                     [Text("report")]]
    await env.client.post(f"/api/session/{sid}/prompt", json={"text": "go"})
    await until(lambda: child.requests, "the child to start")
    [info] = (await env.client.get(f"/api/session/{sid}/children")).json()
    await env.rt.change_directory(info["id"], str(env.workspace / "sub"))
    child.gate.set()
    await until(lambda: not env.rt.turns, "the turn to finish")
    parent_call, child_call = env.lookup.calls  # the refused third call never reaches the lookup
    assert parent_call["workspace"] == env.workspace.resolve() and parent_call["read"] == {"secret.txt": "allow"}
    assert child_call["workspace"] == (env.workspace / "sub").resolve() and child_call["read"] == {"secret.txt": "deny"}
    first, second = await outputs(env, info["id"])
    assert "1" in first and "refused by permission rule `read(secret*)`" in second


async def test_forks_can_look_up(env):
    sid = await session(env, agent="orchestrate")
    env.provider.replies = [[ToolCall("f", "fork", json.dumps({"prompt": "look", "wait": True}))],
                            [ToolCall("k", "code", json.dumps({"code": CALL}))], [Text("report")], [Text("done")]]
    await turn(env, sid)
    assert len(env.lookup.calls) == 1


async def test_existing_definitions_stay_byte_identical_and_new_sessions_get_the_paragraph(env):
    old = await session(env)
    snapshot = env.store.snapshot(old)
    code = snapshot["tool_definitions"]["code"]
    assert PARAGRAPH + " Initially bound tools: " in code["description"]
    code["description"] = code["description"].replace("\n\n" + PARAGRAPH, "")
    env.store.set_snapshot(old, snapshot)
    before = json.dumps(env.store.snapshot(old)["tool_definitions"])

    resumed = make_runtime(env.store)
    env.rt, env.client = resumed, httpx.AsyncClient(
        transport=httpx.ASGITransport(app=build_app(resumed, token=TOKEN, url="http://test")),
        base_url="http://test", headers={"authorization": f"Bearer {TOKEN}"})
    try:
        out, _ = await cell(env, old, CALL)
        assert "dict 1" in out, "the function is bound in old sessions too"
        assert json.dumps(env.store.snapshot(old)["tool_definitions"]) == before
        sent = next(t for t in env.provider.requests[-1].tools if t.name == "code")
        assert sent.description == code["description"]
    finally:
        await resumed.shutdown()


OFF = 'r = await lsp(action="hover", path="a.py")\nprint(r["status"], r["server"], r["total"], r["note"])'
OFF_OUT = "unavailable None 0 lsp needs the read tool, which is off for this session"


def agent_file(env, name, tools, extra=""):
    (env.workspace / ".agents" / "agents" / f"{name}.md").write_text(
        f"---\ndescription: {name}\n{extra}tools: {json.dumps(tools)}\n---\nYou work.\n")


async def test_agent_without_read_gets_unavailable(env):
    agent_file(env, "blind", ["code"])
    sid = await session(env, agent="blind")
    out, _ = await cell(env, sid, OFF)
    assert OFF_OUT in out and not env.lookup.calls and env.rt._lsp_manager is None


async def test_switching_read_off_and_on_applies_without_changing_the_definition(env):
    sid = await session(env)
    definition = json.dumps(env.store.snapshot(sid)["tool_definitions"]["code"])
    for disabled, calls in ((["read"], 0), ([], 1)):
        response = await env.client.patch(f"/api/session/{sid}", json={"disabled_tools": disabled})
        assert response.status_code == 200
        out, _ = await cell(env, sid, OFF)
        assert (OFF_OUT in out) == bool(disabled) and len(env.lookup.calls) == calls
        assert (env.rt._lsp_manager is None) == bool(disabled)
        assert json.dumps(env.store.snapshot(sid)["tool_definitions"]["code"]) == definition


async def test_child_without_read_cannot_borrow_it_from_the_parents_kernel(env):
    agent_file(env, "blind", ["code"], "model: scripted/child\n")
    sid = await session(env, agent="orchestrate")
    env.provider.replies = [
        [ToolCall("p1", "code", json.dumps({"code": "mine = 1"}))],
        [ToolCall("s", "session", json.dumps({"agent": "blind", "prompt": "look", "wait": True,
                                             "share_kernel": True}))],
        [Text("done")]]
    env.providers["child"].replies = [[ToolCall("k", "code", json.dumps({"code": "print(mine)\n" + OFF}))],
                                      [Text("report")]]
    await turn(env, sid)
    [info] = (await env.client.get(f"/api/session/{sid}/children")).json()
    [out] = await outputs(env, info["id"])
    assert "1" in out and OFF_OUT in out and not env.lookup.calls and env.rt._lsp_manager is None


def test_paragraph_is_small():
    assert PARAGRAPH.startswith("await lsp(")
    assert len(PARAGRAPH) <= 360  # well under 120 tokens
