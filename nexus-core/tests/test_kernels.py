"""Real Monty workers: persistence, caller isolation, cancellation and limits."""
import asyncio
import subprocess

import pytest

from nexus.kernels import Kernels, write_launcher
from nexus.llmhub.types import ToolSpec
from nexus.tools import DEFAULT_TOOLS, Tool, ToolContext, ToolError


@pytest.fixture
async def kernels():
    registry = Kernels()
    yield registry
    await registry.shutdown()


async def allow(call, args):
    return True


async def run(kernels, tmp_path, code, *, caller="parent", tools=None, approve=allow, events=None, **args):
    return await kernels.run({"code": code, **args}, root="root", caller=caller,
                             ctx=ToolContext(tmp_path, "outer"),
                             tools=tools if tools is not None else list(DEFAULT_TOOLS[:-1]), approve=approve,
                             publish=lambda kind, data: events.append((kind, data)) if events is not None else None)


async def test_shell_capture_is_data_and_survives_cells(kernels, tmp_path):
    events = []
    (tmp_path / "input").write_text("evidence")
    result = await run(kernels, tmp_path, "p = await bash(command='printf input; exit 9', capture=True)\nprint(p['exit_code'])", events=events)
    assert "9" in result
    call = next(data for kind, data in events if kind == "code.call")
    assert call["output"] == "input" and call["shell"]["exit_code"] == 9
    assert "evidence" in await run(kernels, tmp_path, "print(await read(path=p['output']))")

    with pytest.raises(ToolError, match="last_outputs"):
        await run(kernels, tmp_path, "await bash(command='exit 13', capture=True)\n1 / 0")
    assert "Out [4]: 13" in await run(kernels, tmp_path, "last_outputs[1]['exit_code']")

    async def decline(call, args):
        return False

    with pytest.raises(ToolError, match="declined"):
        await run(kernels, tmp_path, "await bash(command='printf secret', capture=True)", approve=decline)


async def test_persistence_shared_tree_and_inspection(kernels, tmp_path):
    import time
    before = time.time()
    first = await run(kernels, tmp_path, "x = 41\nprint('hello')\nx")
    assert "hello" in first and "Out [1]: 41" in first
    k = next(iter(kernels.items.values()))
    assert abs(k.json()["last_used_at"] - before) < 5, "wall-clock last use"
    first_used = k.json()["last_used_at"]
    assert "Out [2]: 82" in await run(kernels, tmp_path, "x * 2", caller="child")
    assert k.json()["users"] == ["child", "parent"]
    assert k.json(summary=True)["last_used_at"] >= first_used
    assert k.json()["last_used_at"] - before < 5
    assert {v["name"]: v["repr"] for v in k.variables}["x"] == "41"
    await run(kernels, tmp_path, "x += 1", kernel_id=k.id)
    await kernels.delete(k.id)
    assert not kernels.items and not kernels.main
    with pytest.raises(ToolError, match="no kernel"):
        await run(kernels, tmp_path, "x", kernel_id=k.id)


async def test_gather_approval_events_and_caught_failure(kernels, tmp_path):
    (tmp_path / "a").write_text("abc")
    events, approvals = [], []

    async def approve(call, args):
        approvals.append(call.name)
        return call.name == "read"

    result = await run(kernels, tmp_path, '''import asyncio
r = await asyncio.gather(read(path="a"), read(path="."))
try:
    await write(path="bad", content="denied")
except RuntimeError as e:
    print(str(e))
len(r)''', approve=approve, events=events)
    assert "Out [1]: 2" in result and "declined" in result
    assert approvals.count("read") == 2 and "write" in approvals
    calls = [d for kind, d in events if kind == "code.call"]
    assert len(calls) == 3 and calls[-1]["error"]
    assert all(d["parent_call_id"] == "outer" for d in calls)
    assert not (tmp_path / "bad").exists()


async def test_failed_cell_keeps_completed_outputs(kernels, tmp_path):
    (tmp_path / "a").write_text("alpha")
    (tmp_path / "b").write_text("beta")
    with pytest.raises(ToolError) as caught:
        await run(kernels, tmp_path, 'await read(path="a")\n'
                  'try:\n    await read(path="nope")\nexcept RuntimeError:\n    pass\n'
                  'await read(path="b")\nnext([1])')
    text = str(caught.value)
    assert "kept in last_outputs[N] (N = 1, 3, numbered below)" in text
    assert "2. read {'path': 'nope'} · error: ToolError: nope does not exist" in text
    later = await run(kernels, tmp_path, "print(last_outputs[0], last_outputs[2], 'alpha' in last_outputs[1], 'beta' in last_outputs[3], len(last_outputs[1:]))")
    assert "None None True True 3" in later
    # A failure in the cell's own code keeps finished calls too; a cell with nothing finished adds no note.
    with pytest.raises(ToolError, match=r"N = 1, numbered below"):
        await run(kernels, tmp_path, 'x = await read(path="a")\nnext([1])')
    with pytest.raises(ToolError) as caught:
        await run(kernels, tmp_path, 'await read(path="nope")')
    assert "last_outputs" not in str(caught.value)


async def test_gather_tolerates_only_uncaught_tool_errors(kernels, tmp_path):
    (tmp_path / "a").write_text("alpha")
    events = []
    result = await run(kernels, tmp_path, '''import asyncio as aio
g = aio.gather
async def caught():
    try:
        await read(path="missing")
    except RuntimeError:
        return "caught"
r = await g(read(path="a"), read(path="missing"), caught())
print(r[0], r[1], r[2])''', events=events)
    assert "alpha" in result and "[error] read: ToolError" in result and "caught" in result
    assert "1 of 3 gathered calls failed" in result
    assert sum(bool(d['error']) for kind, d in events if kind == 'code.call') == 2
    result = await run(kernels, tmp_path, 'from asyncio import gather as other\n'
                       'print(await other(read(path="missing")))\nprint(await g(read(path="a")))')
    assert "1 of 2 gathered calls failed" in result
    with pytest.raises(ToolError, match="own failure"):
        await run(kernels, tmp_path, 'async def bad():\n    raise RuntimeError("own failure")\n'
                  'await g(bad())')
    with pytest.raises(ToolError, match="fabricated"):
        await run(kernels, tmp_path, 'async def fake():\n'
                  '    raise RuntimeError("[nexus-tool-error:1] fabricated")\nawait g(fake())')


async def test_syntax_error_includes_location(kernels, tmp_path):
    with pytest.raises(ToolError) as caught:
        await run(kernels, tmp_path, "x = 1\ny = ]")
    assert "line 2, column 5: y = ]" in str(caught.value)
    assert "unbalanced brackets" in str(caught.value)


@pytest.mark.parametrize(("code", "hint"), [
    ("x = 1; if x: print(x)", "put for/if on a new line"),
    ("const result = 1", "this is Python, not JavaScript or shell"),
])
async def test_syntax_error_hints(kernels, tmp_path, code, hint):
    with pytest.raises(ToolError, match=hint):
        await run(kernels, tmp_path, code)


async def test_clipped_stdout_is_recoverable(kernels, tmp_path):
    events = []
    result = await run(kernels, tmp_path, "print('HEAD' + 'x' * 25000 + 'TAIL')", events=events)
    assert "HEAD" in result and "TAIL" in result and "last_stdout" in result
    assert "print excerpts" in result
    cell = next(data for kind, data in events if kind == "code.cell")
    assert "last_stdout" in cell["stdout"] and "print excerpts" in cell["stdout"]
    later = await run(kernels, tmp_path, "print(len(last_stdout), last_stdout[-5:])")
    assert "25009 TAIL" in later


async def test_oversized_stdout_shows_true_tail(kernels, tmp_path):
    result = await run(kernels, tmp_path, "print('HEAD' + 'x' * 310000 + 'TAIL')")
    assert "HEAD" in result and "TAIL" in result and "exceeded the retention budget" in result
    assert "kept in last_stdout" not in result


async def test_recovery_outputs_share_a_budget(kernels, tmp_path, monkeypatch):
    monkeypatch.setattr("nexus.kernels.MAX_KEPT_CHARS", 30_000)  # bash output is capped at 12,000 now
    with pytest.raises(ToolError, match="last_outputs"):
        await run(kernels, tmp_path, 'await bash(command="printf \'%25000s\'")\nnext([1])')
    result = await run(kernels, tmp_path, "print('y' * 25000)")
    assert "Full stdout was not kept" in result
    assert "True" in await run(kernels, tmp_path, "print(len(last_outputs[1]) >= 12000)")


async def test_parallel_read_and_bash(kernels, tmp_path):
    (tmp_path / "a.txt").write_text("alpha\n")
    events = []
    result = await run(kernels, tmp_path, '''import asyncio
r, b = await asyncio.gather(read(path="a.txt"), bash(command="printf 'beta\\\\n'"))
print(r.splitlines()[1])
b''', events=events)
    assert "alpha" in result and "beta" in result and "2 calls" in result
    calls = [d for kind, d in events if kind == "code.call"]
    assert [c["tool"] for c in calls] == ["read", "bash"]
    assert all(c["error"] is None for c in calls)
    assert {c["cell"] for c in calls} == {1}


async def test_saved_tool_handles_use_current_permissions_and_directory(kernels, tmp_path):
    (tmp_path / "a").write_text("parent")
    child = tmp_path / "child"
    child.mkdir()
    (child / "a").write_text("child")
    await run(kernels, tmp_path, "saved = read\nsaved_write = write\nawait saved(path='a')")
    assert "child" in await run(kernels, child, "await saved(path='a')", caller="child", tools=[DEFAULT_TOOLS[0]])
    with pytest.raises(ToolError, match="unavailable|not defined"):
        await run(kernels, child, "await saved_write(path='bad', content='oops')", tools=[DEFAULT_TOOLS[0]])
    assert not (child / "bad").exists()
    with pytest.raises(ToolError):
        await run(kernels, tmp_path, "await code(code='1')")
    with pytest.raises(ToolError):
        await run(kernels, tmp_path, "await session(agent='build', prompt='hi')")


async def test_errors_timeout_and_cancellation_release_kernel(kernels, tmp_path):
    await run(kernels, tmp_path, "x = 41")
    with pytest.raises(ToolError, match="ZeroDivisionError"):
        await run(kernels, tmp_path, "1 / 0")
    assert "Out [3]: 41" in await run(kernels, tmp_path, "x")  # ordinary errors keep state
    with pytest.raises(ToolError, match="timed out"):
        await run(kernels, tmp_path, "await bash(command='sleep 5')", timeout_s=0.1)
    assert not kernels.items
    await run(kernels, tmp_path, "x = 41")
    task = asyncio.create_task(run(kernels, tmp_path, "await bash(command='sleep 5')"))
    await asyncio.sleep(0.1)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert not kernels.items
    assert "42" in await run(kernels, tmp_path, "42")


async def test_timeout_stops_nested_command_and_closes_its_call(kernels, tmp_path):
    events = []
    with pytest.raises(ToolError, match="timed out"):
        await run(kernels, tmp_path, "await bash(command='sleep 2; touch late')", timeout_s=0.2, events=events)
    calls = [d for kind, d in events if kind == "code.call"]
    assert len(calls) == 1 and calls[0]["tool"] == "bash" and calls[0]["error"]
    kinds = [kind for kind, _ in events]
    assert kinds.index("code.call") < kinds.index("code.cell") < kinds.index("kernel.deleted")
    await asyncio.sleep(2.2)  # the command would have finished by now if cancellation had not killed it
    assert not (tmp_path / "late").exists()
    assert len([d for kind, d in events if kind == "code.call"]) == 1


async def test_timeout_cancels_a_pending_nested_approval(kernels, tmp_path):
    events, approvals = [], []
    answered = asyncio.Event()

    async def approve(call, args):
        approvals.append(call.name)
        await answered.wait()
        return True

    async def sentinel(args, ctx):
        (ctx.workspace / "ran").write_text("yes")
        return "ran"

    tool = Tool(ToolSpec("sentinel", "test tool", {"type": "object", "properties": {}}), sentinel)
    with pytest.raises(ToolError, match="timed out"):
        await run(kernels, tmp_path, "await sentinel()", tools=[tool], approve=approve, timeout_s=0.1, events=events)
    [call] = [d for kind, d in events if kind == "code.call"]
    assert call["tool"] == "sentinel" and call["error"] == "interrupted or timed out"
    assert approvals == ["sentinel"]
    answered.set()  # a late allow must not run the tool after the cell is gone
    await asyncio.sleep(0.1)
    assert not (tmp_path / "ran").exists()


async def test_shutdown_closes_a_busy_kernel_and_its_pool(kernels, tmp_path):
    task = asyncio.create_task(run(kernels, tmp_path, "await bash(command='sleep 2; touch late')"))
    while not kernels.items or not next(iter(kernels.items.values())).counter:
        await asyncio.sleep(0.005)
    await kernels.shutdown()
    assert not kernels.items and not kernels.main and kernels.pool is None
    with pytest.raises((asyncio.CancelledError, ToolError)):
        await task
    await asyncio.sleep(2.2)
    assert not (tmp_path / "late").exists()


async def test_sandbox_and_clipping(kernels, tmp_path):
    for code in ["open('/etc/hosts').read()", "import os\nos.listdir('/')", "import subprocess"]:
        with pytest.raises(ToolError):
            await run(kernels, tmp_path, code)
    result = await run(kernels, tmp_path, "print('a' * 100000)\n42")
    assert "clipped" in result and "42" in result
    for timeout in [0, -1, True, float('inf'), 601]:
        with pytest.raises(ToolError, match="timeout_s"):
            await run(kernels, tmp_path, "1", timeout_s=timeout)


async def test_serialization_and_cancelled_waiter_keeps_active_kernel(kernels, tmp_path):
    active = asyncio.create_task(run(kernels, tmp_path, "x = 7\nawait bash(command='sleep 0.2')"))
    while not kernels.items or not next(iter(kernels.items.values())).counter:
        await asyncio.sleep(0.005)
    with pytest.raises(ToolError, match="timed out"):
        await run(kernels, tmp_path, "x = 99", timeout_s=0.03)
    await active
    assert "Out [2]: 7" in await run(kernels, tmp_path, "x")


async def test_memory_limit_and_live_kernel_cap(kernels, tmp_path, monkeypatch):
    from nexus import kernels as module

    monkeypatch.setattr(module, "MAX_KERNELS", 2)
    await kernels.select("a", "parent", None)
    await kernels.select("b", "child", None)
    k = next(iter(kernels.items.values()))
    with pytest.raises(ToolError, match="MemoryError|memory"):
        await run(kernels, tmp_path, "x = 'a' * 100000000", kernel_id=k.id)
    assert k.id not in kernels.items


async def test_cap_evicts_lru_idle_kernel_and_reports_it(kernels, tmp_path, monkeypatch):
    from nexus import kernels as module

    monkeypatch.setattr(module, "MAX_KERNELS", 2)
    a = await kernels.select("a", "a", None)
    b = await kernels.select("b", "b", None)
    await kernels.select("a", "a", None)  # a used last, so b is the least recently used
    c = await kernels.select("c", "c", None)
    assert set(kernels.items) == {a.id, c.id}
    with pytest.raises(ToolError, match=f"kernel {b.id} was reclaimed \\(idle, limit reached\\); its variables are gone"):
        await run(kernels, tmp_path, "1", kernel_id=b.id)
    with pytest.raises(ToolError, match="no kernel krn_nope"):
        await run(kernels, tmp_path, "1", kernel_id="krn_nope")


async def test_evicted_default_kernel_is_replaced_with_one_notice(kernels, tmp_path, monkeypatch):
    from nexus import kernels as module

    monkeypatch.setattr(module, "MAX_KERNELS", 1)
    first = await run(kernels, tmp_path, "x = 1")
    old = next(iter(kernels.items))
    await kernels.select("other", "other", None)  # evicts root's idle default kernel
    assert old not in kernels.items
    second = await run(kernels, tmp_path, "x = 2")  # evicts the other one, then runs on a fresh kernel
    assert f"previous kernel {old} was reclaimed" in second and "In [1]" in second
    assert "reclaimed" not in await run(kernels, tmp_path, "x")
    assert first.startswith("kernel ")


async def test_busy_kernels_are_never_evicted(kernels, tmp_path, monkeypatch):
    from nexus import kernels as module

    monkeypatch.setattr(module, "MAX_KERNELS", 2)
    task_a = asyncio.create_task(kernels.run({"code": "await bash(command='sleep 0.3')"}, root="a", caller="a",
                                             ctx=ToolContext(tmp_path, "x"), tools=list(DEFAULT_TOOLS[:-1]),
                                             approve=allow, publish=lambda *_: None))
    while not any(k.lock.locked() for k in kernels.items.values()):
        await asyncio.sleep(0.005)
    busy = next(iter(kernels.items.values()))
    idle = await kernels.select("b", "b", None)
    await kernels.select("c", "c", None)  # must evict the idle one, not the busy one
    assert busy.id in kernels.items and idle.id not in kernels.items
    c = kernels.get(kernels.main["c"])
    c.lock.locked()
    async with c.lock:
        with pytest.raises(ToolError, match="every kernel is busy"):
            await kernels.select("d", "d", None)
    await task_a


async def test_kernel_of_an_active_session_is_not_evicted(tmp_path, monkeypatch):
    from nexus import kernels as module

    monkeypatch.setattr(module, "MAX_KERNELS", 2)
    active = {"a"}
    registry = Kernels(is_active=lambda sid: sid in active)
    try:
        a = await registry.select("a", "a", None)  # oldest, idle lock, but its session is running a turn
        b = await registry.select("b", "b", None)
        await registry.select("c", "c", None)
        assert a.id in registry.items and b.id not in registry.items
        active.add("c")
        with pytest.raises(ToolError, match="every kernel is busy"):
            await registry.select("d", "d", None)
    finally:
        await registry.shutdown()


async def test_worker_cap_makes_extra_cells_wait(kernels, tmp_path, monkeypatch):
    from nexus import kernels as module

    monkeypatch.setattr(module, "MAX_WORKERS", 1)

    def start(root):
        return asyncio.create_task(kernels.run({"code": "await bash(command='sleep 0.2')\n7"}, root=root, caller=root,
                                               ctx=ToolContext(tmp_path, root), tools=list(DEFAULT_TOOLS[:-1]),
                                               approve=allow, publish=lambda *_: None))

    started = asyncio.get_running_loop().time()
    results = await asyncio.gather(start("a"), start("b"), start("c"))
    assert all("Out [1]: 7" in r for r in results)
    assert asyncio.get_running_loop().time() - started >= 0.55  # serialized by the single worker slot
    assert kernels.workers._value == 1


async def test_pool_uses_launcher_and_shutdown_removes_it(kernels, tmp_path):
    await run(kernels, tmp_path, "1")
    helper = kernels.helper_dir
    assert helper is not None and (helper / "monty").stat().st_mode & 0o777 == 0o700
    await kernels.shutdown()
    assert not helper.exists()


def test_launcher_clears_environment_and_directory(tmp_path, monkeypatch):
    fake = tmp_path / "fake"
    fake.write_text("#!/bin/sh\nenv\npwd\n")
    fake.chmod(0o755)
    monkeypatch.setenv("NEXUS_TEST_SECRET", "leak")
    out = subprocess.run([write_launcher(tmp_path, str(fake))], capture_output=True, text=True, check=True).stdout
    assert "NEXUS_TEST_SECRET" not in out
    assert out.strip().splitlines()[-1].endswith("/cwd")


async def test_suspension_allowance_resets_without_replaying_calls(kernels, tmp_path, monkeypatch):
    from nexus.kernels import LIMITS

    monkeypatch.setitem(LIMITS, "max_suspensions", 8)
    calls = []

    async def ping(args, ctx):
        calls.append(ctx.call_id)
        return "1"

    tool = Tool(ToolSpec("ping", "no-op", {"type": "object"}), ping)
    await run(kernels, tmp_path, "x = 0\nsaved = ping", tools=[tool])
    for _ in range(20):
        result = await run(kernels, tmp_path, "x += int(await saved())\nx", tools=[tool])
    assert "Out [21]: 20" in result
    assert len(calls) == 20 and len(set(calls)) == 20


async def test_call_cap_is_per_cell_and_parallel_results_survive_rotation(kernels, tmp_path):
    async def ping(args, ctx):
        return "pong"

    tool = Tool(ToolSpec("ping", "no-op", {"type": "object"}), ping)
    source = "import asyncio\nvalues = await asyncio.gather(*(ping() for _ in range(64)))\nlen(values)"
    for _ in range(5):
        assert "64 calls" in await run(kernels, tmp_path, source, tools=[tool])
    with pytest.raises(ToolError, match="nested call limit"):
        await run(kernels, tmp_path, "for _ in range(65):\n await ping()", tools=[tool])
    assert "pong" in await run(kernels, tmp_path, "await ping()", tools=[tool])


async def test_private_kernel_cannot_borrow_parent_state(kernels, tmp_path):
    await run(kernels, tmp_path, "x = 41")
    parent = kernels.main["root"]
    with pytest.raises(ToolError, match="cannot borrow"):
        await kernels.run({"code": "x = 99", "kernel_id": parent}, root="fork", caller="fork",
                          ctx=ToolContext(tmp_path, "outer"), tools=[], approve=allow,
                          publish=lambda *_: None, isolated=True)
    assert "41" in await run(kernels, tmp_path, "x")


@pytest.mark.parametrize("stage", ["_checkpoint", "_restore"])
async def test_failed_state_transfer_discards_kernel_without_replay(kernels, tmp_path, monkeypatch, stage):
    calls, events = [], []

    async def effect(args, ctx):
        calls.append(True)
        return "effect complete"

    tool = Tool(ToolSpec("effect", "fake effect", {"type": "object"}), effect)

    async def broken(kernel):
        raise RuntimeError("state transfer failed")

    if stage == "_restore":
        await run(kernels, tmp_path, "await effect()", tools=[tool])
    monkeypatch.setattr(kernels, stage, broken)
    with pytest.raises(ToolError, match="do not replay"):
        await run(kernels, tmp_path, "await effect()", tools=[tool], events=events)
    assert calls == [True] and not kernels.items
    assert any(kind == "kernel.deleted" for kind, data in events)


async def test_store_output_reads_back_aliases_and_creates_lazily(kernels, tmp_path):
    assert not kernels.items
    ref = await kernels.store_output("root", "bash:call_1", "alpha\nbeta")
    assert ref is not None and ref.expr == 'outputs["bash:call_1"]' and kernels.items
    await kernels.store_output("root", "bash:call_2", "gamma")
    await kernels.store_output("root", "code:In[3]", "delta")
    out = await run(kernels, tmp_path, "print(outputs['bash:call_1'].splitlines()[1], outputs['bash:last'], "
                    "outputs['code:last'], sorted(outputs))")
    assert "beta gamma delta" in out and "bash:call_1" in out


async def test_store_output_bounds_and_eviction(kernels, tmp_path):
    await kernels.store_output("root", "bash:a", "a" * 1_500_000)
    for key in ("bash:b", "bash:c", "bash:d"):
        await kernels.store_output("root", key, "x" * 1_000_000)
    out = await run(kernels, tmp_path, "print(sorted(outputs), len(outputs['bash:b']), sum(len(v) for k, v in outputs.items() if 'last' not in k))")
    assert "bash:a" not in out.split("\n")[1] and "1000000" in out
    with pytest.raises(ToolError, match="KeyError"):
        await run(kernels, tmp_path, "outputs['bash:a']")
    kernel = next(iter(kernels.items.values()))
    assert sum(kernel.stored.values()) <= 3_000_000
    assert kernel.stored["bash:b"] == 1_000_000


async def test_store_output_returns_none_when_kernel_is_busy_or_broken(kernels, tmp_path, monkeypatch):
    from nexus import kernels as module

    monkeypatch.setattr(module, "STORE_WAIT_S", 0.1)
    task = asyncio.create_task(run(kernels, tmp_path, "await bash(command='sleep 0.6')"))
    while not kernels.items or not next(iter(kernels.items.values())).lock.locked():
        await asyncio.sleep(0.005)
    assert await kernels.store_output("root", "bash:x", "text") is None
    await task
    assert await kernels.store_output("root", "bash:x", "text") is not None

    async def broken(kernel):
        raise RuntimeError("boom")

    monkeypatch.setattr(kernels, "_restore", broken)
    assert await kernels.store_output("root", "bash:y", "text") is None


async def test_store_output_goes_to_the_sessions_own_kernel_not_a_borrowed_one(kernels, tmp_path):
    await run(kernels, tmp_path, "x = 1")
    parent = kernels.main["root"]
    # A child that borrows the parent's kernel by id keeps its own default kernel for stored output.
    await kernels.run({"code": "y = 2", "kernel_id": parent}, root="child", caller="child",
                      ctx=ToolContext(tmp_path, "c"), tools=[], approve=allow, publish=lambda *_: None)
    ref = await kernels.store_output("child", "bash:c1", "child text", caller="child")
    assert ref is not None and kernels.main["child"] != parent
    assert "not defined" in str(await _error(run(kernels, tmp_path, "outputs['bash:c1']")))


async def test_store_output_goes_to_a_shared_kernel_when_the_session_is_on_it(kernels, tmp_path):
    await run(kernels, tmp_path, "x = 1")
    parent = kernels.main["root"]
    kernels.main["child"] = parent  # shared by design
    assert await kernels.store_output("child", "bash:s1", "shared text", caller="child") is not None
    assert "shared text" in await run(kernels, tmp_path, "print(outputs['bash:s1'])")
    assert len(kernels.items) == 1


async def _error(coro):
    try:
        return await coro
    except ToolError as exc:
        return exc


async def test_code_stdout_clip_boundary_and_stored_full_text(kernels, tmp_path):
    exact = await run(kernels, tmp_path, "print('a' * 9999)")
    assert "stdout" not in exact.replace("stdout", "", 0) or "→" not in exact
    assert "outputs[" not in exact and "clipped" not in exact
    big = await run(kernels, tmp_path, "print('b' * 14999)")  # 15,000 with newline: 10-20k is now clipped and kept
    assert "[stdout 15,000 → 10,000 chars; full text in outputs[\"code:In[2]\"] and last_stdout]" in big
    check = await run(kernels, tmp_path, "print(len(outputs['code:In[2]']), outputs['code:last'] is outputs['code:In[2]'] or "
                      "outputs['code:last'] == last_stdout, len(last_stdout))")
    assert "15000 True 15000" in check
    huge = await run(kernels, tmp_path, "for i in range(4800):\n    print('line', i)")
    assert "→ 10,000 chars" in huge and "clipped" in huge and len(huge) < 12_500


async def test_failed_store_output_keeps_kernel_variables_and_bookkeeping(kernels, tmp_path, monkeypatch):
    await run(kernels, tmp_path, "x = 41")
    assert await kernels.store_output("root", "bash:ok", "kept") is not None
    k = kernels.get(kernels.main["root"])
    before = (dict(k.stored), dict(k.aliases))

    async def fail(code, **kwargs):
        raise RuntimeError("feed failed")

    class Proxy:
        def __init__(self, inner):
            self.inner = inner

        def __getattr__(self, name):
            return getattr(self.inner, name)

        feed_run = staticmethod(fail)

    await kernels._restore(k)
    k.worker = Proxy(k.worker)
    assert await kernels.store_output("root", "bash:fail", "new") is None
    assert k.id in kernels.items and (k.stored, k.aliases) == before
    assert "Out [2]: 41" in await run(kernels, tmp_path, "x")
    assert "kept" in await run(kernels, tmp_path, "print(outputs['bash:ok'])")
