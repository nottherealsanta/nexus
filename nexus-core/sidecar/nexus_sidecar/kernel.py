"""Hosts Monty for Nexus Core: JSON lines on stdio, request ids multiplexed.

Core owns kernel ids, limits, tool dispatch, events, timeouts and cancellation. This process only holds Monty
workers and heap snapshots, and does the work that needs Python's parser. It exits when stdin closes, so it
cannot outlive Core.
"""
from __future__ import annotations

import ast
import asyncio
import contextlib
import itertools
import json
import os
import shlex
import shutil
import sys
import tempfile
import threading
from pathlib import Path
from typing import Any

from pydantic_monty import AsyncMonty, MontyCrashedError, MontyDisconnectError, MontyError
from pydantic_monty._binary import find_monty_binary

FAILURES = (MontyError, OSError, ValueError, RuntimeError, TypeError)

GATHER_PRELUDE = '''import asyncio as _nexus_real_asyncio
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


def gather_imports(code: str) -> str:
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


def describe(exc: BaseException, code: str) -> str:
    """The last line of a cell's error, with where a syntax error is and a likely reason."""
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
    except ValueError:
        pass
    return error


def write_launcher(directory: Path, binary: str) -> Path:
    """A helper that starts the Monty worker with an empty environment in an empty directory.

    The pool spawns workers with this process's environment and working directory and offers no option to change
    either, so it is pointed at this script instead.
    """
    (directory / "cwd").mkdir(exist_ok=True)
    launcher = directory / "monty"
    launcher.write_text(f"#!/bin/sh\ncd {shlex.quote(str(directory / 'cwd'))} || exit 1\n"
                        f"exec /usr/bin/env -i {shlex.quote(binary)} \"$@\"\n")
    launcher.chmod(0o700)
    return launcher


def quiet(*_: Any) -> None:
    pass


class Kernel:
    def __init__(self) -> None:
        self.worker: Any = None
        self.snapshot: bytes | None = None
        self.lookup: dict[str, Any] = {}
        self.request: int | None = None  # the feed now running
        self.gather_ready = False


class Host:
    def __init__(self, directory: Path) -> None:
        self.directory = directory
        self.pool: Any = None
        self.pool_lock = asyncio.Lock()
        self.kernels: dict[str, Kernel] = {}
        self.running: dict[int, asyncio.Task[None]] = {}
        self.replies: dict[int, asyncio.Future[Any]] = {}
        self.numbers = itertools.count(1)

    def send(self, message: dict[str, Any]) -> None:
        sys.stdout.write(json.dumps(message) + "\n")
        sys.stdout.flush()

    def binding(self, kernel: Kernel, name: str) -> Any:
        async def invoke(*args: Any, **kwargs: Any) -> Any:
            if kernel.request is None:
                raise RuntimeError("no active cell")
            number = next(self.numbers)
            message = {"id": kernel.request, "call": number, "name": name, "args": list(args), "kwargs": kwargs}
            line = json.dumps(message)  # a value JSON cannot carry raises inside the cell
            future: asyncio.Future[Any] = asyncio.get_running_loop().create_future()
            self.replies[number] = future
            try:
                sys.stdout.write(line + "\n")
                sys.stdout.flush()
                return await future
            finally:
                self.replies.pop(number, None)
        return invoke

    async def restore(self, key: str) -> None:
        kernel = self.kernels.setdefault(key, Kernel())
        if kernel.worker is not None:
            return
        async with self.pool_lock:
            if self.pool is None:
                launcher = write_launcher(self.directory, find_monty_binary())
                # Core bounds the workers in use; the pool only needs to allow them.
                self.pool = AsyncMonty(binary_path=launcher, min_processes=0, max_processes=64,
                                       request_timeout=None, max_checkouts_per_worker=1)
                await self.pool.__aenter__()
        worker = self.pool.checkout(limits=self.limits)
        try:
            await worker.__aenter__()
            if kernel.snapshot is not None:
                await worker.load_session(kernel.snapshot)
                kernel.snapshot = None
        except BaseException:
            with contextlib.suppress(Exception):
                await worker.__aexit__(None, None, None)
            raise
        kernel.worker = worker

    async def release(self, kernel: Kernel) -> None:
        worker, kernel.worker = kernel.worker, None
        if worker is not None:
            with contextlib.suppress(Exception):
                await worker.__aexit__(None, None, None)

    async def handle(self, request: dict[str, Any]) -> dict[str, Any]:
        op, key = request["op"], request["kernel"]
        if op == "restore":
            self.limits = request["limits"]
            await self.restore(key)
            return {}
        if op == "close":
            if kernel := self.kernels.pop(key, None):
                await self.release(kernel)
            return {}
        kernel = self.kernels[key]
        if op == "checkpoint":
            # Restore a finished heap, never replay source or side-effecting tool calls.
            kernel.snapshot = await kernel.worker.dump()
            await self.release(kernel)
            return {}
        if op == "feed":
            return await self.feed(kernel, request)
        if op == "set":
            await kernel.worker.feed_run(f"{request['name']} = {request['value']!r}", print_callback=quiet)
            return {}
        if op == "store":
            code = "outputs = {}\n" if request["init"] else ""
            code += "".join(f"outputs.pop({name!r}, None)\n" for name in request["remove"])
            key_, alias = request["key"], request["alias"]
            code += f"outputs[{key_!r}] = {request['text']!r}\noutputs[{alias!r}] = outputs[{key_!r}]\n"
            await kernel.worker.feed_run(code, print_callback=quiet)
            return {}
        if op == "variables":
            return await self.variables(kernel, request)
        raise ValueError(f"unknown op {op!r}")

    async def feed(self, kernel: Kernel, request: dict[str, Any]) -> dict[str, Any]:
        code, ident = request["code"], request["id"]
        names = [*request["names"], "_nexus_gather_begin", "_nexus_gather_failure"]
        lookup = {name: kernel.lookup.setdefault(name, self.binding(kernel, name)) for name in names}

        def capture(stream: str, text: str) -> None:
            self.send({"id": ident, "print": text})

        kernel.request = ident
        try:
            if not kernel.gather_ready:
                await kernel.worker.feed_run(GATHER_PRELUDE, external_lookup=lookup, print_callback=quiet)
                kernel.gather_ready = True
            value = await kernel.worker.feed_run(gather_imports(code), external_lookup=lookup, print_callback=capture)
        except FAILURES as exc:
            crashed = isinstance(exc, (MontyCrashedError, MontyDisconnectError))
            return {"failed": describe(exc, code), "crashed": crashed}
        finally:
            kernel.request = None
        return {"value": None if value is None else repr(value)}

    async def variables(self, kernel: Kernel, request: dict[str, Any]) -> dict[str, Any]:
        """Monty has no globals()/dir(): track assigned names with Python's parser, then ask the sandbox for type
        names and bounded reprs; never evaluate on the host."""
        names = set(request["names"])
        try:
            tree = ast.parse(request["code"])
        except (SyntaxError, ValueError):
            return {"names": sorted(names), "variables": None}
        names.update(n.id for n in ast.walk(tree) if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Store))
        found = []
        for name in sorted(names)[:200]:
            try:
                v = await kernel.worker.feed_run(f"(type({name}).__name__, repr({name})[:200])", print_callback=quiet)
                found.append({"name": name, "type": v[0], "repr": v[1]})
            except FAILURES:
                continue  # deleted names, function-local names, or an unavailable worker
        return {"names": sorted(names), "variables": found}

    async def serve(self, request: dict[str, Any]) -> None:
        ident = request["id"]
        try:
            reply: dict[str, Any] = {"id": ident, "ok": await self.handle(request)}
        except asyncio.CancelledError:
            return
        except Exception as exc:  # noqa: BLE001 - every failure goes back to Core
            text = (str(exc).strip().splitlines() or [type(exc).__name__])[-1]
            crashed = isinstance(exc, (MontyCrashedError, MontyDisconnectError))
            reply = {"id": ident, "error": text, "crashed": crashed}
        finally:
            self.running.pop(ident, None)
        self.send(reply)

    def receive(self, message: dict[str, Any]) -> None:
        if "reply" in message:
            future = self.replies.get(message["reply"])
            if future is not None and not future.done():
                if "raise" in message:
                    future.set_exception(RuntimeError(message["raise"]))
                else:
                    future.set_result(message.get("value"))
        elif message["op"] == "cancel":
            if task := self.running.get(message["target"]):
                task.cancel()
        else:
            self.running[message["id"]] = asyncio.create_task(self.serve(message))


async def main() -> None:
    directory = Path(tempfile.mkdtemp(prefix="nexus-monty-"))
    host = Host(directory)
    loop = asyncio.get_running_loop()
    stdin = sys.stdin.buffer

    def leave() -> None:
        shutil.rmtree(directory, ignore_errors=True)
        os._exit(0)

    def read() -> None:
        # A thread, so a busy event loop cannot keep this process alive after Core is gone.
        for line in stdin:
            loop.call_soon_threadsafe(host.receive, json.loads(line))
        leave()

    threading.Thread(target=read, daemon=True).start()
    await asyncio.Event().wait()


if __name__ == "__main__":
    asyncio.run(main())
