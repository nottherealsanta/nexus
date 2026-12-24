"""Daemon-owned persistent Monty kernels (PLAN.md step 8).

No mounts or OS handler. Workers run through a launcher that scrubs their environment and
working directory. Each cell binds host tools to its caller, even when
sandbox code saves a host-function reference from an earlier caller's cell.
Nested calls run as their own tasks so a timeout or interrupt stops them (and
their commands) before the cell is reported and the kernel is discarded; each
one publishes exactly one `code.call` event, in the call's session.
"""
from __future__ import annotations

import ast
import asyncio
import contextlib
import json
import math
import shlex
import shutil
import tempfile
import time
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from pydantic_monty import AsyncMonty, MontyCrashedError, MontyDisconnectError, MontyError
from pydantic_monty._binary import find_monty_binary

from .llmhub.types import ToolCall
from .store import new_id
from .tools.base import StoredRef, Tool, ToolContext, ToolError, clip

MAX_KERNELS = 256  # registered kernels; idle ones are heap snapshots holding no process
MAX_WORKERS = 16  # Monty worker processes held at once; further cells wait for one
MAX_RECLAIMED = 1024  # remembered ids of evicted kernels, for a clear error
MAX_CALLS = 64
STORE_WAIT_S = 2.0  # how long `store_output` waits for a kernel busy with a cell
MAX_STORED_ENTRY = 1_000_000  # one `outputs` entry, as in the bash job store
MAX_STORED_TOTAL = 3_000_000  # all `outputs` entries of one kernel; oldest are evicted first
STDOUT_CLIP = 10_000  # printed stdout of a cell: 5,000 head + 5,000 tail; the full text is stored above this
RESULT_CLIP = 12_000
MAX_CELLS = 100  # retained metadata; cell numbers keep increasing
MAX_KEPT_CHARS = 300_000  # completed outputs a failed cell keeps in `last_outputs`
LIMITS = {"max_feed_duration_secs": 10, "max_memory": 64 * 1024 * 1024,
          "max_recursion_depth": 200, "max_suspensions": 1024}

_GATHER_PRELUDE = '''import asyncio as _nexus_real_asyncio
async def _nexus_safe(c):
    try:
        return await c
    except RuntimeError as e:
        text = str(e)
        if not text.startswith("[nexus-tool-error:"):
            raise
        return await _nexus_gather_failure(text)
class _NexusAsyncio:
    async def gather(self, *args):
        await _nexus_gather_begin(len(args))
        return await _nexus_real_asyncio.gather(*[_nexus_safe(c) for c in args])
    def sleep(self, *args, **kwargs):
        return _nexus_real_asyncio.sleep(*args, **kwargs)
    def run(self, coro):
        return _nexus_real_asyncio.run(coro)
_nexus_asyncio = _NexusAsyncio()
'''


def _gather_imports(code: str) -> str:
    """Route supported asyncio imports through the sandbox proxy, without rewriting other code."""
    try:
        tree = ast.parse(code)
    except SyntaxError:
        return code
    lines = code.encode().splitlines(keepends=True)
    starts = [0]
    for line in lines:
        starts.append(starts[-1] + len(line))
    changes: list[tuple[int, int, bytes]] = []
    for node in ast.walk(tree):
        replacement = None
        if isinstance(node, ast.Import) and any(a.name == "asyncio" for a in node.names):
            replacement = "; ".join(
                f"{a.asname or 'asyncio'} = _nexus_asyncio" if a.name == "asyncio"
                else ast.unparse(ast.Import(names=[a])) for a in node.names)
        elif (isinstance(node, ast.ImportFrom) and node.module == "asyncio" and not node.level
              and all(a.name in {"gather", "sleep", "run"} for a in node.names)):
            replacement = "; ".join(f"{a.asname or a.name} = _nexus_asyncio.{a.name}" for a in node.names)
        if replacement is not None:
            changes.append((starts[node.lineno - 1] + node.col_offset,
                            starts[node.end_lineno - 1] + node.end_col_offset, replacement.encode()))
    result = code.encode()
    for start, end, replacement in sorted(changes, reverse=True):
        result = result[:start] + replacement + result[end:]
    return result.decode()


def write_launcher(directory: Path, binary: str) -> Path:
    """A helper that starts the Monty worker with an empty environment in an empty directory.

    The pool spawns workers with the daemon's environment (API keys, tokens) and working
    directory and offers no option to change either, so it is pointed at this script instead.
    """
    (directory / "cwd").mkdir(exist_ok=True)
    launcher = directory / "monty"
    launcher.write_text(f"#!/bin/sh\ncd {shlex.quote(str(directory / 'cwd'))} || exit 1\n"
                        f"exec /usr/bin/env -i {shlex.quote(binary)} \"$@\"\n")
    launcher.chmod(0o700)
    return launcher


Approve = Callable[[ToolCall, dict[str, Any]], Awaitable[bool]]
Publish = Callable[[str, dict[str, Any]], None]


@dataclass
class Kernel:
    id: str
    created_by: str
    worker: Any
    created: float = field(default_factory=time.time)
    lock: asyncio.Lock = field(default_factory=asyncio.Lock)
    counter: int = 0
    users: set[str] = field(default_factory=set)
    cells: list[dict[str, Any]] = field(default_factory=list)
    variables: list[dict[str, str]] = field(default_factory=list)
    names: set[str] = field(default_factory=set)
    dispatch: Any = None
    task: asyncio.Task[Any] | None = None  # the task running the current cell, if any
    closed: bool = False
    snapshot: bytes | None = None
    last_used: float = field(default_factory=time.monotonic)
    last_used_at: float = field(default_factory=time.time)  # wall clock, for clients' relative times
    holds_slot: bool = False  # counted against MAX_WORKERS while it has a worker
    gather_ready: bool = False
    kept_outputs_chars: int = 0
    kept_stdout_chars: int = 0
    stored: dict[str, int] = field(default_factory=dict)  # `outputs` keys (oldest first) -> chars
    aliases: dict[str, str] = field(default_factory=dict)  # "bash:last" / "code:last" -> the key it points at
    has_outputs: bool = False

    def json(self, *, summary: bool = False) -> dict[str, Any]:
        """Kernel metadata; `summary` omits retained cell bodies for compact listings."""
        data = {"id": self.id, "created_by": self.created_by, "created": self.created,
                "cell_count": self.counter, "last_used": self.last_used, "last_used_at": self.last_used_at,
                "busy": self.lock.locked(), "users": sorted(self.users),
                "variables": self.variables,
                "cells_clipped": max(0, self.counter - len(self.cells))}
        if not summary:
            data["cells"] = self.cells
        return data


class Kernels:
    def __init__(self, is_active: Callable[[str], bool] | None = None) -> None:
        self.is_active = is_active  # is this session running a turn? Its kernels are not evicted
        self.pool: Any = None
        self.helper_dir: Path | None = None
        self.items: dict[str, Kernel] = {}
        self.main: dict[str, str] = {}
        self.creation_lock = asyncio.Lock()
        self.closing: set[asyncio.Task[None]] = set()
        self.workers: asyncio.Semaphore | None = None
        self.reclaimed: dict[str, None] = {}  # ids of kernels evicted at the cap, oldest first
        self.notices: dict[str, str] = {}  # root -> reclaimed default kernel id, told once

    def get(self, kernel_id: str) -> Kernel:
        try:
            return self.items[kernel_id]
        except KeyError:
            raise KeyError(self.missing(kernel_id)) from None

    def missing(self, kernel_id: str) -> str:
        if kernel_id in self.reclaimed:
            return f"kernel {kernel_id} was reclaimed (idle, limit reached); its variables are gone"
        return f"no kernel {kernel_id}"

    async def _evict(self) -> None:
        """Make room: reclaim the least recently used idle kernel. Whether its session is running a turn is
        known only through the optional `is_active` predicate; with it, kernels whose creator is active are
        skipped. Otherwise idle (lock free) plus last use decides."""
        idle = [k for k in self.items.values() if not k.lock.locked() and not k.closed
                and not (self.is_active is not None and self.is_active(k.created_by))]
        if not idle:
            raise ToolError(f"live kernel limit ({MAX_KERNELS}) reached and every kernel is busy; try again shortly")
        victim = min(idle, key=lambda k: k.last_used)
        for root, kid in self.main.items():
            if kid == victim.id:
                self.notices[root] = victim.id
        self.reclaimed[victim.id] = None
        while len(self.reclaimed) > MAX_RECLAIMED:
            del self.reclaimed[next(iter(self.reclaimed))]
        await self._retire(victim)  # no await before the registry entry is removed

    async def select(self, root: str, caller: str, kernel_id: str | None) -> Kernel:
        async with self.creation_lock:
            existing = self.get(kernel_id) if kernel_id is not None else (
                self.get(self.main[root]) if root in self.main else None)
            if existing is not None:
                existing.last_used = time.monotonic()
                existing.last_used_at = time.time()
                return existing
            if len(self.items) >= MAX_KERNELS:
                await self._evict()
            if self.pool is None:
                self.helper_dir = Path(tempfile.mkdtemp(prefix="nexus-monty-"))
                launcher = write_launcher(self.helper_dir, find_monty_binary())
                self.pool = AsyncMonty(binary_path=launcher, min_processes=0, max_processes=MAX_WORKERS,
                                       request_timeout=None, max_checkouts_per_worker=1)
                await self.pool.__aenter__()
                self.workers = asyncio.Semaphore(MAX_WORKERS)
            kernel = Kernel(new_id("krn"), caller, None)
            self.items[kernel.id] = kernel
            self.main[root] = kernel.id
            return kernel

    async def _retire(self, kernel: Kernel) -> None:
        self._forget(kernel)
        await self._close(kernel)

    async def _close(self, kernel: Kernel) -> None:
        if kernel.closed:
            return
        kernel.closed = True
        # Closing is cleanup; a broken worker must not mask the cell error or fail a delete.
        if kernel.worker is not None:
            with contextlib.suppress(Exception):
                await kernel.worker.__aexit__(None, None, None)
            kernel.worker = None
        self._release_slot(kernel)
        kernel.snapshot = None

    def _release_slot(self, kernel: Kernel) -> None:
        if kernel.holds_slot and self.workers is not None:
            kernel.holds_slot = False
            self.workers.release()

    async def _restore(self, kernel: Kernel) -> None:
        if kernel.worker is None:
            # Wait for a worker slot; the caller's cell timeout bounds the wait. Nested tool calls never
            # need a slot (code is unavailable inside a cell), so a waiting cell only waits on other cells.
            await self.workers.acquire()
            kernel.holds_slot = True
            try:
                kernel.worker = self.pool.checkout(limits=LIMITS)
                await kernel.worker.__aenter__()
                if kernel.snapshot is not None:
                    await kernel.worker.load_session(kernel.snapshot)
                    kernel.snapshot = None
            except BaseException:
                worker, kernel.worker = kernel.worker, None
                if worker is not None:
                    with contextlib.suppress(Exception):
                        await worker.__aexit__(None, None, None)
                self._release_slot(kernel)
                raise

    async def _checkpoint(self, kernel: Kernel) -> None:
        if kernel.id not in self.items:
            return
        # Restore a finished heap, never replay source or side-effecting tool calls.
        # Monty's suspension allowance is per checkout, not per feed.
        kernel.snapshot = await kernel.worker.dump()
        await kernel.worker.__aexit__(None, None, None)
        kernel.worker = None
        self._release_slot(kernel)

    def _forget(self, kernel: Kernel) -> None:
        self.items.pop(kernel.id, None)
        self.main = {root: kid for root, kid in self.main.items() if kid != kernel.id}

    async def delete(self, kernel_id: str) -> None:
        kernel = self.get(kernel_id)
        if kernel.lock.locked():
            raise ToolError(f"kernel {kernel_id} is busy")
        # No await between checking the lock and removing the registry entry.
        await self._retire(kernel)

    def owned_by_tree(self, root: str, sessions: set[str]) -> list[Kernel]:
        return [k for k in self.items.values()
                if k.created_by in sessions or self.main.get(root) == k.id]

    def release_tree(self, root: str, sessions: set[str]) -> list[str]:
        """Detach idle owned kernels immediately; drain worker cleanup at shutdown."""
        owned = self.owned_by_tree(root, sessions)
        if any(k.lock.locked() for k in owned):
            raise ToolError("session tree has a busy kernel")
        released = []
        for kernel in owned:
            self._forget(kernel)
            task = asyncio.create_task(self._close(kernel))
            self.closing.add(task)
            task.add_done_callback(self.closing.discard)
            released.append(kernel.id)
        return released

    async def shutdown(self) -> None:
        # Shutdown must finish and close the pool even if a cell is still running: stop the cell (its
        # workspace tools included), then close its worker.
        for kernel in list(self.items.values()):
            self._forget(kernel)
            if kernel.task is not None and not kernel.task.done():
                kernel.task.cancel()
                with contextlib.suppress(BaseException):
                    await kernel.task
            with contextlib.suppress(Exception):
                await self._close(kernel)
        self.main.clear()
        if self.closing:
            await asyncio.gather(*self.closing)
        if self.pool is not None:
            pool, self.pool = self.pool, None
            with contextlib.suppress(Exception):
                await pool.__aexit__(None, None, None)
        if self.helper_dir is not None:
            shutil.rmtree(self.helper_dir, ignore_errors=True)
            self.helper_dir = None

    async def run(self, args: dict[str, Any], *, root: str, caller: str, ctx: ToolContext,
                  tools: list[Tool], approve: Approve, publish: Publish, isolated: bool = False,
                  kernel_tools: list[Tool] | None = None) -> str:
        """`kernel_tools` exist only in cells (never as provider tools); they return JSON, which the cell gets parsed."""
        code = args.get("code")
        timeout = args.get("timeout_s", 300)
        kid = args.get("kernel_id")
        if not isinstance(code, str) or not code.strip():
            raise ToolError("code must be a non-empty string")
        if kid is not None and (not isinstance(kid, str) or not kid):
            raise ToolError("kernel_id must be a non-empty string")
        if isinstance(timeout, bool) or not isinstance(timeout, (float, int)) or not math.isfinite(timeout) or not 0 < timeout <= 600:
            raise ToolError("timeout_s must be greater than 0 and at most 600")
        try:
            kernel = await self.select(root, caller, kid)
        except KeyError as exc:
            raise ToolError(str(exc)) from exc
        note = ""
        if kid is None and (gone := self.notices.pop(root, None)):
            note = f"note: your previous kernel {gone} was reclaimed (idle, limit reached); its variables are gone. This is a fresh kernel.\n"
        if isolated and kernel.created_by != caller:
            raise ToolError("a fork cannot borrow another session's kernel; omit kernel_id to use its private kernel")
        try:
            return note + await self._execute(kernel, code, timeout, caller, ctx, tools, approve, publish,
                                              kernel_tools or [])
        except ToolError as exc:
            if note:
                raise ToolError(note + str(exc)) from exc
            raise

    async def _execute(self, kernel: Kernel, code: str, timeout: float, caller: str, ctx: ToolContext,
                       tools: list[Tool], approve: Approve, publish: Publish, kernel_tools: list[Tool]) -> str:
        # Queueing time is bounded too; a cancelled waiter never cancels the active cell.
        try:
            async with asyncio.timeout(timeout) as clock:
                async with kernel.lock:
                    if kernel.id not in self.items:
                        raise ToolError(self.missing(kernel.id))
                    kernel.last_used = time.monotonic()
                    kernel.last_used_at = time.time()
                    kernel.task = asyncio.current_task()
                    try:
                        # Waiting for a free worker slot and spawning the worker are not the cell's time:
                        # the clock stops while the worker is made ready, then resumes with what was left.
                        loop = asyncio.get_running_loop()
                        left = max(0.0, clock.when() - loop.time()) if clock.when() is not None else timeout
                        clock.reschedule(None)
                        try:
                            await self._restore(kernel)
                        finally:
                            clock.reschedule(loop.time() + left)
                        try:
                            result = await self._cell(kernel, code, caller, ctx, tools, approve, publish, kernel_tools)
                        except ToolError:
                            await self._checkpoint(kernel)
                            raise
                        await self._checkpoint(kernel)
                        return result
                    except asyncio.CancelledError:
                        await self._retire(kernel)
                        publish("kernel.deleted", {"id": kernel.id, "reason": "cell cancelled; state discarded"})
                        raise
                    except (MontyError, OSError, ValueError, RuntimeError) as exc:
                        await self._retire(kernel)
                        publish("kernel.deleted", {"id": kernel.id, "reason": "kernel checkpoint failed; state discarded"})
                        raise ToolError(f"kernel state transfer failed; kernel discarded; do not replay tool calls: {exc}") from exc
                    finally:
                        kernel.task = None
                        kernel.last_used = time.monotonic()
                        kernel.last_used_at = time.time()
        except TimeoutError as exc:
            state = "kernel discarded" if kernel.id not in self.items else "queued cell did not run; kernel preserved"
            raise ToolError(f"kernel {kernel.id} · cell timed out after {timeout:g} s (including queue and tool calls); {state}") from exc

    @staticmethod
    def _cell_value(record: dict[str, Any], parsed: frozenset[str] = frozenset()) -> Any:
        shell = record.get("shell")
        if shell and shell.get("capture"):
            return {**shell, "output": record["output"]}
        if record["tool"] in parsed:
            try:
                return json.loads(record["output"])
            except ValueError:
                pass
        return record["output"]

    async def _store(self, k: Kernel, key: str, text: str) -> StoredRef:
        """Put `text` in the kernel's `outputs` dict. The caller holds the kernel lock and a restored worker."""
        text = text[:MAX_STORED_ENTRY]
        alias = key.split(":", 1)[0] + ":last"
        stored = {name: size for name, size in k.stored.items() if name != key}
        stored[key] = len(text)
        removed: list[str] = []
        while sum(stored.values()) > MAX_STORED_TOTAL and len(stored) > 1:
            removed.append(next(iter(stored)))
            del stored[removed[-1]]
        aliases = {name: target for name, target in k.aliases.items() if target not in removed}
        removed += [name for name, target in k.aliases.items() if target in removed]
        aliases[alias] = key
        code = "" if k.has_outputs else "outputs = {}\n"
        code += "".join(f"outputs.pop({name!r}, None)\n" for name in removed)
        code += f"outputs[{key!r}] = {text!r}\noutputs[{alias!r}] = outputs[{key!r}]\n"
        await k.worker.feed_run(code, print_callback=lambda *_: None)
        k.stored, k.aliases, k.has_outputs = stored, aliases, True
        return StoredRef(key, f"outputs[{key!r}]".replace("'", '"'), len(text))

    async def store_output(self, root: str, key: str, text: str, caller: str | None = None) -> StoredRef | None:
        """Keep `text` as `outputs[key]` in the session's own kernel (created lazily), or None when that is not
        possible: the kernel stays busy for more than STORE_WAIT_S, or anything fails. Never raises; variables
        survive unless the worker itself is dead, as after a failed cell."""
        try:
            kernel = await self.select(root, caller or root, None)
            async with asyncio.timeout(STORE_WAIT_S):
                await kernel.lock.acquire()
        except (TimeoutError, KeyError, ToolError, OSError, RuntimeError, MontyError):
            return None
        try:
            if kernel.id not in self.items:
                return None
            await self._restore(kernel)
            ref = await self._store(kernel, key, text)
            await self._checkpoint(kernel)
            kernel.last_used = time.monotonic()
            kernel.last_used_at = time.time()
            return ref
        except (MontyError, OSError, ValueError, RuntimeError, ToolError) as exc:
            error = (str(exc).strip().splitlines() or [type(exc).__name__])[-1]
            dead = isinstance(exc, (MontyCrashedError, MontyDisconnectError)) or any(
                marker in error for marker in ("MemoryError", "TimeoutError", "RecursionError", "suspension limit"))
            try:
                if dead:
                    await self._retire(kernel)
                elif kernel.worker is not None:
                    await self._checkpoint(kernel)
            except (MontyError, OSError, ValueError, RuntimeError):
                await self._retire(kernel)
            return None
        finally:
            kernel.lock.release()

    async def _keep_outputs(self, k: Kernel, calls: list[dict[str, Any]],
                            parsed: frozenset[str] = frozenset()) -> str:
        """After a failed cell, keep its completed calls' outputs in `last_outputs` instead of losing them.

        Returns the note for the error text. An uncaught non-tool error can still stop a gathered cell."""
        kept: list[Any] = [None] * (len(calls) + 1)
        indices: list[int] = []
        size = 0
        for record in calls:
            output = self._cell_value(record, parsed)
            length = len(output) if isinstance(output, str) else len(repr(output))
            if record["error"] or not output or size + length + k.kept_stdout_chars > MAX_KEPT_CHARS:
                continue
            kept[record["index"]] = output
            indices.append(record["index"])
            size += length
        if not indices:
            return ""
        try:
            await k.worker.feed_run(f"last_outputs = {kept!r}", print_callback=lambda *_: None)
        except (MontyError, OSError, ValueError, RuntimeError):
            return ""
        k.names.add("last_outputs")
        k.kept_outputs_chars = size
        field = "['output']" if isinstance(kept[indices[0]], dict) else ""
        return (f"\nOutputs of the calls that completed are kept in last_outputs[N] (N = {', '.join(map(str, indices))}, "
                f"numbered below); for example, print(last_outputs[{indices[0]}]{field}[:2000]). "
                "Print what you need instead of re-running those calls. Wrap a call "
                "that may fail in try/except RuntimeError.")

    async def _cell(self, k: Kernel, code: str, caller: str, ctx: ToolContext,
                    tools: list[Tool], approve: Approve, publish: Publish, kernel_tools: list[Tool]) -> str:
        k.counter += 1
        k.users.add(caller)
        k.task = asyncio.current_task()
        cell: dict[str, Any] = {"number": k.counter, "session_id": caller, "call_id": ctx.call_id,
                                "code": code, "started": time.time(), "calls": []}
        k.cells.append(cell)
        k.cells = k.cells[-MAX_CELLS:]
        available = {t.spec.name: t for t in tools if t.spec.name != "code"}
        extra = {t.spec.name: t for t in kernel_tools if t.spec.name not in available}
        parsed = frozenset(extra)
        available.update(extra)
        printed: list[str] = []
        printed_size = 0
        retained_size = 0
        stdout_over_budget = False
        large_print = False
        stdout_tail = ""
        inflight: dict[int, asyncio.Task[str]] = {}
        published: set[int] = set()
        gathered = {"calls": 0, "failures": 0}
        error_nonce = new_id("gather")

        async def gather_begin(count: int) -> None:
            gathered["calls"] += count

        async def gather_failure(text: str) -> str:
            prefix = f"[nexus-tool-error:{error_nonce}:"
            if not text.startswith(prefix):
                raise RuntimeError(text)
            try:
                number, message = text[len(prefix):].split("] ", 1)
                record = cell["calls"][int(number) - 1]
                if number != str(record["index"]) or message != f"{record['tool']}: {record['error']}":
                    raise ValueError
            except (ValueError, IndexError):
                raise RuntimeError(text) from None
            gathered["failures"] += 1
            return "[error] " + message

        def capture(stream: str, text: str) -> None:
            nonlocal printed_size, retained_size, stdout_over_budget, large_print, stdout_tail
            large_print |= len(text) > 10_000
            stdout_tail = (stdout_tail + text)[-10_000:]
            printed_size += len(text)
            room = max(0, MAX_KEPT_CHARS - retained_size)
            if room:
                printed.append(text[:room])
                retained_size += min(room, len(text))
            stdout_over_budget |= len(text) > room

        def close(record: dict[str, Any]) -> None:
            """Publish each nested call once, whichever path (normal, error, abort) finishes it."""
            if record["index"] in published:
                return
            published.add(record["index"])
            publish("code.call", record.copy())

        async def invoke(name: str, arguments: dict[str, Any], call: ToolCall) -> str:
            tool = available.get(name)
            if tool is None:
                raise ToolError(f"tool {name!r} is unavailable to the calling agent")
            nested_ctx = ToolContext(ctx.workspace, call.id, file_lock=ctx.file_lock,
                                     model_visible=False, cwd_changed=ctx.cwd_changed)
            if ctx.execute is not None:
                return await ctx.execute(call, arguments, nested_ctx)
            if not await approve(call, arguments):
                raise ToolError("the user declined this tool call")
            return await tool.run(arguments, nested_ctx)

        # How a nested call that never finished is labelled: a cell can stop by interrupt/timeout or
        # because another call (or the cell's own code) raised and Monty abandoned the rest.
        abort_reason = {"text": "interrupted or timed out"}

        async def dispatch(name: str, arguments: dict[str, Any]) -> Any:
            if len(cell["calls"]) >= MAX_CALLS:
                raise RuntimeError(f"nested call limit ({MAX_CALLS}) reached")
            index = len(cell["calls"]) + 1
            record = {"kernel_id": k.id, "cell": cell["number"], "index": index,
                      "parent_call_id": ctx.call_id, "tool": name, "arguments": arguments,
                      "output": "", "error": None}
            cell["calls"].append(record)
            call = ToolCall(f"{ctx.call_id or k.id}:{cell['number']}:{index}", name, json.dumps(arguments))
            # The tool runs in its own task so a timeout or interrupt can stop it even when Monty abandons
            # the host call while cancelling the cell.
            task = asyncio.create_task(invoke(name, arguments, call))
            inflight[index] = task
            try:
                output = await task
                record["output"] = str(output)
                if shell := getattr(output, "shell", None):
                    record["shell"] = shell
                return self._cell_value(record, parsed)
            except asyncio.CancelledError:
                record["error"] = record["error"] or abort_reason["text"]
                raise
            except Exception as exc:
                record["error"] = f"{type(exc).__name__}: {exc}"
                raise RuntimeError(f"[nexus-tool-error:{error_nonce}:{index}] {name}: {record['error']}") from exc
            finally:
                inflight.pop(index, None)
                close(record)

        async def abort_calls() -> None:
            """Stop nested calls Monty left running. A cancelled cell must not keep changing the workspace."""
            waiting = [task for task in inflight.values() if not task.done()]
            for task in waiting:
                task.cancel()
            if waiting:
                await asyncio.gather(*waiting, return_exceptions=True)
            for record in cell["calls"]:
                if record["index"] in published:
                    continue
                task = inflight.get(record["index"])
                if task is not None and task.done() and not task.cancelled():
                    error = task.exception()  # None when it completed
                    if error is None:
                        output = task.result()
                        record["output"] = str(output)
                        if shell := getattr(output, "shell", None):
                            record["shell"] = shell
                    elif not record["error"]:
                        record["error"] = f"{type(error).__name__}: {error}"
                if not record["output"] and not record["error"] and not record.get("shell"):
                    record["error"] = abort_reason["text"]
                close(record)

        k.dispatch = dispatch

        def binding(name: str) -> Any:
            async def invoke(**kwargs: Any) -> Any:
                if k.dispatch is None:
                    raise RuntimeError("no active cell")
                return await k.dispatch(name, kwargs)
            return invoke

        value = None
        error = None
        try:
            lookup = {n: binding(n) for n in available}
            lookup.update(_nexus_gather_begin=gather_begin, _nexus_gather_failure=gather_failure)
            if not k.gather_ready:
                await k.worker.feed_run(_GATHER_PRELUDE, external_lookup=lookup, print_callback=lambda *_: None)
                k.gather_ready = True
            value = await k.worker.feed_run(_gather_imports(code), external_lookup=lookup, print_callback=capture)
        except asyncio.CancelledError:
            error = "interrupted or timed out"
            raise
        except (MontyError, OSError, ValueError, RuntimeError) as exc:
            abort_reason["text"] = "cancelled when the cell stopped at an uncaught error"
            error = (str(exc).strip().splitlines() or [type(exc).__name__])[-1]
            try:
                ast.parse(code)
            except SyntaxError as syntax:
                source = (syntax.text or "").rstrip()
                error += f"\n  line {syntax.lineno}, column {syntax.offset}: {source}"
                if "was never closed" in syntax.msg or "unmatched" in syntax.msg:
                    error += "\nHint: check for unbalanced brackets."
                elif ";" in source and any(f"; {word} " in source or f";{word} " in source for word in ("for", "if")):
                    error += "\nHint: put for/if on a new line, not after a semicolon."
                elif any(token in source for token in ("const ", "let ", "=>", "&&", "||", "$(")):
                    error += "\nHint: this is Python, not JavaScript or shell."
            if isinstance(exc, (MontyCrashedError, MontyDisconnectError)) or any(
                marker in error for marker in ("MemoryError", "TimeoutError", "RecursionError", "suspension limit")
            ):
                await self._retire(k)
                error += "; kernel discarded"
                publish("kernel.deleted", {"id": k.id, "reason": error})
        finally:
            k.dispatch = None
            await abort_calls()
            cell.update(duration_s=time.time() - cell["started"], error=error)
            stdout = "".join(printed)
            if stdout_over_budget:
                cell["stdout"] = (stdout[:STDOUT_CLIP // 2] + f"\n[… clipped {printed_size - STDOUT_CLIP} stdout characters; "
                                  "full stdout exceeded the retention budget …]\n" + stdout_tail[-STDOUT_CLIP // 2:])
            else:
                cell["stdout"] = clip(stdout, STDOUT_CLIP)
            cell["value"] = clip(repr(value)) if value is not None else None
            if error == "interrupted or timed out":
                publish("code.cell", {"kernel_id": k.id, **cell})
        if error and k.id in self.items:
            error += await self._keep_outputs(k, cell["calls"], parsed)
        if (printed_size > STDOUT_CLIP and not stdout_over_budget and k.id in self.items
                and printed_size + k.kept_outputs_chars <= MAX_KEPT_CHARS):
            try:
                await k.worker.feed_run(f"last_stdout = {stdout!r}", print_callback=lambda *_: None)
                k.names.add("last_stdout")
                k.kept_stdout_chars = len(stdout)
                ref = await self._store(k, f"code:In[{cell['number']}]", stdout)
                cell["stdout"] += (f"\n[stdout {printed_size:,} → {STDOUT_CLIP:,} chars; full text in "
                                   f"{ref.expr} and last_stdout]")
            except (MontyError, OSError, ValueError, RuntimeError):
                pass
        elif printed_size > STDOUT_CLIP and not stdout_over_budget:
            cell["stdout"] += "\nFull stdout was not kept: the retention budget was exceeded or the kernel was discarded."
        if large_print or printed_size > 10_000:
            cell["stdout"] += "\nHint: print excerpts or use re or splitlines() to filter large results."
        publish("code.cell", {"kernel_id": k.id, **cell})
        # Monty has no globals()/dir(). Track assigned names with Python's parser,
        # then ask the sandbox for type names and bounded reprs; never evaluate on host.
        try:
            tree = ast.parse(code)
            k.names.update(n.id for n in ast.walk(tree) if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Store))
            variables = []
            for name in sorted(k.names)[:200] if k.id in self.items else []:
                try:
                    v = await k.worker.feed_run(f"(type({name}).__name__, repr({name})[:200])", print_callback=lambda *_: None)
                    variables.append({"name": name, "type": v[0], "repr": v[1]})
                except (MontyError, OSError, ValueError, RuntimeError):
                    continue  # deleted names, function-local names, or an unavailable worker
            k.variables = variables
        except SyntaxError:
            pass
        header = f"kernel {k.id} · In [{cell['number']}] · {cell['duration_s']:.2f} s · {len(cell['calls'])} calls"
        lines = [header, cell["stdout"]]
        if value is not None:
            lines.append(f"Out [{cell['number']}]: {cell['value']}")
        if error:
            lines.append(error)
        for record in cell["calls"]:
            lines.append(f"{record['index']}. {record['tool']} {clip(repr(record['arguments']), 300)} · "
                         f"{'error: ' + record['error'] if record['error'] else 'ok'} · {len(record['output'])} chars")
        if gathered["failures"]:
            lines.append(f"{gathered['failures']} of {gathered['calls']} gathered calls failed")
        result = clip("\n".join(line for line in lines if line), RESULT_CLIP)
        if error:
            raise ToolError(result)
        return result
