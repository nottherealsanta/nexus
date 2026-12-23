"""Language-server manager (step 16.2).

Owns language server processes: one shared server per (language, project
root), lazy start, readiness, idle stop, memory and count limits, crash
restart with growing waits, file watching and document sync, and a polite
shutdown of every process group when Core shuts down. It is off unless the
user's own `[lsp] enabled` is true; when off it starts no watcher or process.
"""
from __future__ import annotations

import asyncio
import contextlib
import logging
import os
import subprocess
import time
import types
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Self

from ..config import ConfigFile
from ..file_watch import FileWatches
from .client import (
    DEFAULT_CLIENT_CAPABILITIES,
    LspClient,
    LspError,
    file_uri,
    uri_to_path,
)
from .servers import (
    LanguageTable,
    ServerSpec,
    find_root,
    language_for_path,
    load_table,
    main_checkout_venv,
    resolve_executable,
)

log = logging.getLogger(__name__)
FAILURE_WINDOW = 60.0
LEASE_RENEW_SECONDS = 15.0


def _unknown_status(reason: str, language: str | None = None, root: str | None = None) -> AcquireResult:
    return AcquireResult(status="unavailable", language=language, root=root, reason=reason)


def retry_delay(failures: int) -> float:
    """Seconds before the next start after `failures` consecutive failures."""
    if failures <= 1:
        return 0.0
    return min(60.0, float(2 ** (failures - 1)))


def _group_rss_bytes(pgid: int) -> int:
    """Sum RSS of every process in process group `pgid`; blocking, call from a thread."""
    try:
        completed = subprocess.run(
            ["ps", "-eo", "pgid=,rss="], capture_output=True, text=True, timeout=2, check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return 0
    total = 0
    for line in completed.stdout.splitlines():
        parts = line.split()
        if len(parts) < 2:
            continue
        try:
            group, rss = int(parts[0]), int(parts[1])
        except ValueError:
            continue
        if group == pgid:
            total += rss * 1024
    return total


@dataclass
class AcquireResult:
    status: str  # "ok" (ready client), "indexing" (client alive, not ready), "unavailable"
    client: LspClient | None = None
    language: str | None = None
    root: str | None = None
    server: str | None = None
    reason: str | None = None
    _release: Callable[[], None] | None = field(default=None, repr=False, compare=False)

    def release(self) -> None:
        callback = self._release
        self._release = None
        if callback is not None:
            callback()

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        tb: types.TracebackType | None,
    ) -> None:
        self.release()


@dataclass
class _StartOutcome:
    status: str
    reason: str | None = None


@dataclass
class _Failure:
    language: str
    root: str
    reason: str
    failures: int = 0
    last_failure: float = 0.0
    retry_after: float = 0.0


@dataclass
class _Entry:
    key: tuple[str, str]
    language: str
    root: Path
    spec: ServerSpec
    server_path: str
    starting: bool = True
    ready: bool = False
    indexing: bool = False
    reason: str | None = None
    client: LspClient | None = None
    active: int = 0
    last_used: float = 0.0
    stopping: bool = False
    failed_recorded: bool = False
    watch_leased: bool = False
    start_task: asyncio.Task[Any] | None = None
    exit_task: asyncio.Task[Any] | None = None
    status_event: asyncio.Event = field(default_factory=asyncio.Event)
    status_seen: bool = False
    quiescent: bool = False
    lock_failure: str | None = None
    progress_seen: bool = False
    progress_ended: bool = False
    progress_active: set[Any] = field(default_factory=set)
    wait_seconds: float | None = 20.0


def _is_lock_failure(message: str) -> bool:
    lower = message.lower()
    return "--locked" in lower or "cannot update the lock file" in lower


class LspManager:
    """Shared language servers by (language, root); see the module docstring."""

    def __init__(
        self,
        config: ConfigFile | None = None,
        *,
        clock: Callable[[], float] = time.monotonic,
        env: Mapping[str, str] | None = None,
        file_watches: Any | None = None,
        memory_probe: Callable[[int], int] | None = None,
        tick_seconds: float = 5.0,
        shutdown_timeout: float = 5.0,
    ) -> None:
        self.config = config if config is not None else ConfigFile()
        self.clock = clock
        self.env = dict(env) if env is not None else None
        self.entries: dict[tuple[str, str], _Entry] = {}
        self._failures: dict[tuple[str, str], _Failure] = {}
        self._lock = asyncio.Lock()
        self._start_lock = asyncio.Lock()
        self._shutdown_timeout = shutdown_timeout
        self._tick_seconds = tick_seconds
        self._memory_probe = memory_probe or _group_rss_bytes
        self._file_watches = file_watches
        self._owns_watches = file_watches is None
        self._watch_tasks: set[asyncio.Task[Any]] = set()
        self._maintenance: asyncio.Task[None] | None = None
        self._last_lease_renew = 0.0
        self._closed = False

    # --- configuration and helpers -----------------------------------------------------------------------------

    async def _table(self) -> LanguageTable:
        return await asyncio.to_thread(load_table, self.config)

    def _env_for(self, entry: _Entry) -> dict[str, str]:
        env = dict(self.env if self.env is not None else os.environ)
        env.update(entry.spec.env)
        if entry.spec.language == "python":
            venv = main_checkout_venv(entry.root)
            if venv is not None:
                env["VIRTUAL_ENV"] = str(venv)
                env["PATH"] = str(venv / "bin") + os.pathsep + env.get("PATH", "")
        return env

    def _ensure_watches(self) -> Any:
        if self._file_watches is None:
            self._file_watches = FileWatches(self._watch_published)
            self._owns_watches = True
        return self._file_watches

    def _lease_watch(self, entry: _Entry) -> None:
        if entry.watch_leased:
            return
        try:
            watches = self._ensure_watches()
            watches.renew(str(entry.root), entry.root, f"lsp:{entry.language}")
            entry.watch_leased = True
        except Exception:
            log.debug("could not take a file-watch lease for %s", entry.root, exc_info=True)

    def _release_watch(self, entry: _Entry) -> None:
        if not entry.watch_leased or self._file_watches is None:
            entry.watch_leased = False
            return
        with contextlib.suppress(Exception):
            self._file_watches.renew(str(entry.root), entry.root, f"lsp:{entry.language}", release=True)
        entry.watch_leased = False

    def _renew_leases(self) -> None:
        if self._file_watches is None:
            return
        for entry in list(self.entries.values()):
            if entry.watch_leased and not entry.stopping:
                with contextlib.suppress(Exception):
                    self._file_watches.renew(str(entry.root), entry.root, f"lsp:{entry.language}")

    def _ensure_maintenance(self) -> None:
        if self._maintenance is None or self._maintenance.done():
            self._maintenance = asyncio.create_task(self._maintenance_loop(), name="lsp-maintenance")

    async def _maintenance_loop(self) -> None:
        while not self._closed:
            await asyncio.sleep(self._tick_seconds)
            if self._closed:
                break
            with contextlib.suppress(Exception):
                await self.sweep_idle()
            now = self.clock()
            if now - self._last_lease_renew >= LEASE_RENEW_SECONDS:
                self._last_lease_renew = now
                self._renew_leases()

    def _track_watch_task(self, coro: Any) -> None:
        task = asyncio.create_task(coro)
        self._watch_tasks.add(task)

        def done(finished: asyncio.Task[Any]) -> None:
            self._watch_tasks.discard(finished)
            if not finished.cancelled():
                with contextlib.suppress(BaseException):
                    finished.exception()

        task.add_done_callback(done)

    # --- server notifications ---------------------------------------------------------------------------------

    def _on_status(self, entry: _Entry, params: dict[str, Any]) -> None:
        entry.status_seen = True
        entry.quiescent = bool(params.get("quiescent"))
        health = params.get("health")
        message = str(params.get("message") or "")
        if health in ("warning", "error") and _is_lock_failure(message):
            entry.lock_failure = message or "cargo metadata refused to modify Cargo.lock (--locked)"
        entry.status_event.set()

    def _on_progress(self, entry: _Entry, token: Any, value: dict[str, Any]) -> None:
        kind = value.get("kind")
        if kind in ("begin", "report"):
            entry.progress_seen = True
            entry.progress_active.add(token)
        elif kind == "end":
            entry.progress_seen = True
            entry.progress_ended = True
            entry.progress_active.discard(token)
        entry.status_event.set()

    # --- starting and readiness -------------------------------------------------------------------------------

    async def _wait_ready(self, entry: _Entry, wait: float | None) -> _StartOutcome:
        mode = entry.spec.ready
        if mode == "immediate":
            return _StartOutcome("ok")
        loop = asyncio.get_running_loop()
        timeout = 20.0 if wait is None else max(0.0, float(wait))
        deadline = loop.time() + timeout
        while True:
            entry.status_event.clear()
            if mode == "server_status":
                client = entry.client
                status = dict(client.server_status) if client is not None else {}
                if entry.lock_failure:
                    return _StartOutcome(
                        "unavailable",
                        f"Rust workspace needs an updated Cargo.lock and --locked prevents writing it: {entry.lock_failure}",
                    )
                health = status.get("health")
                message = str(status.get("message") or "")
                if health in ("warning", "error") and _is_lock_failure(message):
                    entry.lock_failure = message
                    return _StartOutcome(
                        "unavailable",
                        f"Rust workspace needs an updated Cargo.lock and --locked prevents writing it: {message}",
                    )
                if status.get("quiescent") and health == "ok":
                    return _StartOutcome("ok")
                remaining = deadline - loop.time()
                if remaining <= 0:
                    detail = f"server status: {health or 'unknown'}"
                    if message:
                        detail += f" ({message.splitlines()[0][:200]})"
                    return _StartOutcome("indexing", f"still indexing after {timeout:g}s; {detail}")
            else:  # progress
                if entry.progress_seen and entry.progress_ended and not entry.progress_active:
                    return _StartOutcome("ok")
                remaining = deadline - loop.time()
                if remaining <= 0:
                    return _StartOutcome("indexing", f"still indexing after {timeout:g}s (no progress completion)")
            client = entry.client
            if client is not None and client.returncode is not None:
                return _StartOutcome("unavailable", f"{entry.language} language server exited while indexing")
            with contextlib.suppress(TimeoutError):
                await asyncio.wait_for(entry.status_event.wait(), remaining)

    async def _do_start(self, entry: _Entry) -> _StartOutcome:
        argv = [entry.server_path, *entry.spec.command[1:]]
        env = self._env_for(entry)
        client = LspClient(
            argv,
            entry.root,
            env,
            name=f"{entry.spec.language} language server",
            initialization_options=entry.spec.initialization_options,
            settings={entry.spec.language: entry.spec.settings, **entry.spec.settings},
            on_server_status=lambda params: self._on_status(entry, params),
            on_progress=lambda token, value: self._on_progress(entry, token, value),
        )
        entry.client = client
        try:
            await client.start()
            capabilities = {
                **DEFAULT_CLIENT_CAPABILITIES,
                "experimental": {"serverStatusNotification": True},
            }
            wait = entry.wait_seconds
            await client.initialize(
                root_uri=file_uri(entry.root),
                workspace_folders=[entry.root],
                capabilities=capabilities,
                timeout=max(0.5, wait if wait is not None else 20.0),
            )
            self._lease_watch(entry)
            outcome = await self._wait_ready(entry, wait)
            if outcome.status == "unavailable":
                return outcome
            entry.exit_task = asyncio.create_task(self._watch_exit(entry, client), name=f"lsp-exit-{entry.language}")
            return outcome
        except asyncio.CancelledError:
            raise
        except Exception as error:  # noqa: BLE001 - startup failures become typed results
            return _StartOutcome("unavailable", f"could not start {entry.spec.language} language server: {error}")

    async def _run_start(self, entry: _Entry) -> _StartOutcome:
        try:
            outcome = await self._do_start(entry)
        except asyncio.CancelledError:
            await self._cleanup_failed(entry)
            raise
        except Exception as error:  # noqa: BLE001 - never leave waiters without an answer
            outcome = _StartOutcome("unavailable", f"could not start {entry.spec.language} language server: {error}")
        if outcome.status == "unavailable":
            async with self._lock:
                if self.entries.get(entry.key) is entry:
                    self.entries.pop(entry.key, None)
                if not entry.failed_recorded:
                    entry.failed_recorded = True
                    self._mark_failure(entry.key, entry.language, entry.root, outcome.reason or "failed to start")
            await self._cleanup_failed(entry)
            return outcome
        entry.starting = False
        entry.ready = outcome.status == "ok"
        entry.indexing = outcome.status == "indexing"
        entry.reason = outcome.reason
        entry.last_used = self.clock()
        return outcome

    def _mark_failure(self, key: tuple[str, str], language: str, root: Path, reason: str) -> None:
        now = self.clock()
        failure = self._failures.get(key)
        if failure is None or now - failure.last_failure > FAILURE_WINDOW:
            failure = _Failure(language=language, root=str(root), reason=reason)
        failure.failures += 1
        failure.last_failure = now
        failure.reason = reason
        failure.retry_after = now + retry_delay(failure.failures)
        self._failures[key] = failure

    async def _cleanup_failed(self, entry: _Entry) -> None:
        entry.stopping = True
        client = entry.client
        if client is not None:
            with contextlib.suppress(Exception):
                await client.shutdown(timeout=self._shutdown_timeout)
        exit_task = entry.exit_task
        if exit_task is not None and not exit_task.done():
            exit_task.cancel()
            await asyncio.gather(exit_task, return_exceptions=True)
        self._release_watch(entry)

    async def _watch_exit(self, entry: _Entry, client: LspClient) -> None:
        code = await client.wait_exit()
        if entry.stopping or self._closed:
            return
        async with self._lock:
            if self.entries.get(entry.key) is not entry or entry.failed_recorded:
                return
            self.entries.pop(entry.key, None)
            entry.failed_recorded = True
            reason = f"{entry.language} language server exited unexpectedly (exit code {code})"
            self._mark_failure(entry.key, entry.language, entry.root, reason)
        self._release_watch(entry)

    # --- documents and watched files ---------------------------------------------------------------------------

    async def _read_disk(self, path: Path) -> tuple[bool, str | None]:
        def read() -> tuple[bool, str | None]:
            if not path.is_file():
                return False, None
            try:
                return True, path.read_text(encoding="utf-8")
            except (OSError, UnicodeDecodeError):
                return False, None
        return await asyncio.to_thread(read)

    async def _sync_path_entry(self, entry: _Entry, path: str | Path) -> bool:
        client = entry.client
        if client is None or entry.stopping or client.returncode is not None:
            return False
        file_path = Path(path).resolve()
        uri = file_uri(file_path)
        exists, text = await self._read_disk(file_path)
        try:
            if not exists:
                if uri in client.documents:
                    await client.close_document(file_path)
                return False
            assert text is not None
            open_doc = client.documents.get(uri)
            if open_doc is None:
                await client.open_document(file_path, text, language_id=entry.language, version=1)
                return True
            old = open_doc.text
            if old == text:
                return True
            start = 0
            limit = min(len(old), len(text))
            while start < limit and old[start] == text[start]:
                start += 1
            end_old, end_new = len(old), len(text)
            while end_old > start and end_new > start and old[end_old - 1] == text[end_new - 1]:
                end_old -= 1
                end_new -= 1
            await client.change_document(
                file_path,
                edits=[(start, end_old, text[start:end_new])],
            )
            return True
        except (LspError, OSError):
            return False

    async def sync_file(self, path: str | Path) -> bool:
        """Make the server's copy of `path` match disk (open it or send a ranged change)."""
        table = await self._table()
        if not table.enabled:
            return False
        resolved = Path(path).resolve()
        async with self._lock:
            entries = [entry for entry in self.entries.values() if not entry.stopping]
        synced = False
        for entry in entries:
            suffix = resolved.suffix.lower()
            if suffix not in entry.spec.extensions:
                continue
            try:
                resolved.relative_to(entry.root.resolve())
            except ValueError:
                continue
            if await self._sync_path_entry(entry, resolved):
                synced = True
        return synced

    async def note_changed(self, paths: str | Path | Sequence[str | Path]) -> None:
        """Forward direct edits (or a file-watch batch) to the matching running servers."""
        if isinstance(paths, (str, Path)):
            raw_paths: list[str | Path] = [paths]
        else:
            raw_paths = list(paths)
        if not raw_paths or self._closed:
            return
        resolved_paths = [Path(item).resolve() for item in raw_paths]
        async with self._lock:
            entries = [entry for entry in self.entries.values() if not entry.stopping and entry.client is not None]
        for entry in entries:
            client = entry.client
            if client is None or client.returncode is not None:
                continue
            root = entry.root.resolve()
            watched: list[dict[str, Any]] = []
            for path in resolved_paths:
                if path.suffix.lower() not in entry.spec.extensions:
                    continue
                try:
                    path.relative_to(root)
                except ValueError:
                    continue
                uri = file_uri(path)
                if uri in client.documents:
                    await self._sync_path_entry(entry, path)
                    if not path.is_file():
                        watched.append({"uri": uri, "type": 3})
                else:
                    watched.append({"uri": uri, "type": 2 if path.is_file() else 3})
            if watched:
                with contextlib.suppress(LspError, OSError, TimeoutError):
                    await client.notify("workspace/didChangeWatchedFiles", {"changes": watched})

    def _watch_published(self, kind: str, data: dict[str, Any]) -> None:
        if kind not in ("files.changed", "git.changed"):
            return
        try:
            asyncio.get_running_loop()
        except RuntimeError:
            return
        self._track_watch_task(self._handle_watch_event(kind, data))

    async def _handle_watch_event(self, kind: str, data: dict[str, Any]) -> None:
        root = data.get("workspace") or data.get("project_id")
        if not isinstance(root, str) or not root:
            return
        paths = [Path(root) / str(rel) for rel in (data.get("paths") or [])]
        if paths:
            await self.note_changed(paths)
        elif data.get("all"):
            await self._resync_open_under(Path(root))

    async def _resync_open_under(self, root: Path) -> None:
        root = root.resolve()
        async with self._lock:
            entries = [entry for entry in self.entries.values() if not entry.stopping and entry.client is not None]
        for entry in entries:
            client = entry.client
            if client is None:
                continue
            for uri in list(client.documents):
                try:
                    path = uri_to_path(uri)
                    path.relative_to(root)
                except (ValueError, OSError):
                    continue
                if entry.root.resolve() in path.resolve().parents:
                    await self._sync_path_entry(entry, path)

    # --- capacity, idle sweep, acquire ------------------------------------------------------------------------

    def _is_idle(self, entry: _Entry) -> bool:
        return (not entry.starting and not entry.stopping and entry.active == 0 and entry.client is not None)

    async def _memory_total(self, entries: Sequence[_Entry]) -> int:
        pids = [entry.client.pid for entry in entries if entry.client is not None and entry.client.pid is not None]
        if not pids:
            return 0
        values = await asyncio.gather(*(asyncio.to_thread(self._memory_probe, pid) for pid in pids))
        return sum(values)

    async def _make_room(self, table: LanguageTable, key: tuple[str, str]) -> str | None:
        while True:
            async with self._lock:
                live = [entry for entry in self.entries.values() if not entry.stopping and entry.key != key]
            if not live:
                return None
            total = await self._memory_total(live)
            over_count = len(live) >= table.max_servers
            over_memory = total > table.max_memory_mb * 1024 * 1024
            if not over_count and not over_memory:
                return None
            idle = [entry for entry in live if self._is_idle(entry)]
            if not idle:
                return (f"all running language servers are busy ({len(live)} running, "
                        f"{total // (1024 * 1024)} MB; max_servers {table.max_servers}, "
                        f"max_memory_mb {table.max_memory_mb})")
            victim = min(idle, key=lambda entry: entry.last_used)
            async with self._lock:
                if self.entries.get(victim.key) is not victim:
                    continue
                victim.stopping = True
                self.entries.pop(victim.key, None)
            await self._shutdown_entry(victim, timeout=self._shutdown_timeout)

    async def _shutdown_entry(self, entry: _Entry, *, timeout: float | None = None) -> None:
        entry.stopping = True
        limit = self._shutdown_timeout if timeout is None else timeout
        start_task = entry.start_task
        if start_task is not None and not start_task.done() and start_task is not asyncio.current_task():
            start_task.cancel()
            await asyncio.gather(start_task, return_exceptions=True)
        client = entry.client
        if client is not None:
            with contextlib.suppress(Exception):
                await client.shutdown(timeout=limit)
        exit_task = entry.exit_task
        if exit_task is not None and not exit_task.done():
            exit_task.cancel()
            await asyncio.gather(exit_task, return_exceptions=True)
        self._release_watch(entry)

    async def sweep_idle(self) -> list[str]:
        """Stop servers idle past their configured idle time; returns stopped `language@root` labels."""
        table = await self._table()
        now = self.clock()
        victims: list[_Entry] = []
        async with self._lock:
            for key, entry in list(self.entries.items()):
                if not self._is_idle(entry):
                    continue
                minutes = entry.spec.idle_minutes if entry.spec.idle_minutes is not None else table.idle_minutes
                if now - entry.last_used >= float(minutes) * 60.0:
                    entry.stopping = True
                    self.entries.pop(key, None)
                    victims.append(entry)
        for victim in victims:
            await self._shutdown_entry(victim, timeout=self._shutdown_timeout)
        return [f"{entry.language}@{entry.root}" for entry in victims]

    def _result_for(self, entry: _Entry, outcome: _StartOutcome) -> AcquireResult:
        if outcome.status == "unavailable":
            return AcquireResult(status="unavailable", language=entry.language, root=str(entry.root),
                                 server=entry.server_path, reason=outcome.reason)
        entry.active += 1
        entry.last_used = self.clock()

        def release() -> None:
            if entry.active > 0:
                entry.active -= 1
            entry.last_used = self.clock()

        return AcquireResult(status=outcome.status, client=entry.client, language=entry.language,
                             root=str(entry.root), server=entry.server_path, reason=outcome.reason,
                             _release=release)

    async def acquire(
        self,
        path: str | Path,
        *,
        language: str | None = None,
        wait: float | None = 20.0,
    ) -> AcquireResult:
        """Return a result with a ready (or indexing) shared client for `path`, or a typed refusal."""
        if self._closed:
            return _unknown_status("the LSP manager is closed")
        table = await self._table()
        if not table.enabled:
            return _unknown_status("LSP is disabled ([lsp] enabled = false)")
        spec = language_for_path(table, path, language)
        if spec is None:
            suffix = Path(path).suffix or str(path)
            return _unknown_status(f"no language server configured for {suffix}")
        if not spec.enabled:
            return _unknown_status(f"the {spec.language} language server is disabled", spec.language)
        root = await asyncio.to_thread(find_root, spec, path)
        key = (spec.language, str(root))
        now = self.clock()
        async with self._lock:
            failure = self._failures.get(key)
            if failure is not None and now - failure.last_failure > FAILURE_WINDOW:
                self._failures.pop(key, None)
                failure = None
            if failure is not None and now < failure.retry_after:
                return AcquireResult(
                    status="unavailable", language=spec.language, root=str(root),
                    reason=f"restart paused for {failure.retry_after - now:.1f}s after {failure.failures} failures: "
                           f"{failure.reason}",
                )
            existing = self.entries.get(key)

        if existing is not None:
            return await self._join_entry(existing, path, wait=wait)

        server_path, reason = await resolve_executable(spec, root)
        if server_path is None:
            return AcquireResult(status="unavailable", language=spec.language, root=str(root), reason=reason)

        async with self._start_lock:
            async with self._lock:
                existing = self.entries.get(key)
            if existing is None:
                denied = await self._make_room(table, key)
                if denied is not None:
                    return AcquireResult(status="unavailable", language=spec.language, root=str(root), reason=denied)
                entry = _Entry(key=key, language=spec.language, root=root, spec=spec, server_path=server_path,
                               last_used=self.clock(), wait_seconds=wait)
                entry.start_task = asyncio.create_task(self._run_start(entry), name=f"lsp-start-{spec.language}")
                async with self._lock:
                    self.entries[key] = entry
                self._ensure_maintenance()
                return await self._join_entry(entry, path, wait=wait)
            return await self._join_entry(existing, path, wait=wait)

    async def _join_entry(self, entry: _Entry, path: str | Path, *, wait: float | None = None) -> AcquireResult:
        task = entry.start_task
        if task is not None and not task.done():
            try:
                outcome = await asyncio.shield(task)
            except asyncio.CancelledError:
                raise
            except Exception as error:  # noqa: BLE001 - start task normally returns typed outcomes
                return AcquireResult(status="unavailable", language=entry.language, root=str(entry.root),
                                     reason=f"could not start {entry.language} language server: {error}")
        elif entry.ready:
            outcome = _StartOutcome("ok")
        elif entry.indexing:
            outcome = _StartOutcome("indexing", entry.reason)
        else:
            outcome = _StartOutcome("unavailable", entry.reason or "the language server is stopping")
        if outcome.status == "indexing" and entry.client is not None and not entry.starting and wait is not None:
            outcome = await self._wait_ready(entry, wait)
            if outcome.status == "unavailable":
                async with self._lock:
                    if self.entries.get(entry.key) is entry:
                        self.entries.pop(entry.key, None)
                    if not entry.failed_recorded:
                        entry.failed_recorded = True
                        self._mark_failure(entry.key, entry.language, entry.root, outcome.reason or "failed to start")
                await self._cleanup_failed(entry)
            else:
                entry.ready = outcome.status == "ok"
                entry.indexing = outcome.status == "indexing"
                entry.reason = outcome.reason
        if entry.stopping and outcome.status != "unavailable":
            return AcquireResult(status="unavailable", language=entry.language, root=str(entry.root),
                                 reason="the language server was stopped")
        result = self._result_for(entry, outcome)
        if result.client is not None:
            await self._sync_path_entry(entry, path)
        return result

    # --- status, stop and shutdown ---------------------------------------------------------------------------

    async def _resolve_status(self, spec: ServerSpec) -> tuple[str, str | None, str | None]:
        path, reason = await resolve_executable(spec, None)
        if path is None:
            state = "failed" if reason and "did not answer --version" in reason else "not_installed"
            return state, reason, None
        return "ready", None, path

    async def status(self) -> list[dict[str, Any]]:
        """Rows for status UIs: language, state, pid, memory, root, reason, install command."""
        try:
            table = await self._table()
        except Exception as error:  # noqa: BLE001 - status must not take Core down
            return [{"language": None, "state": "failed", "pid": None, "memory_mb": None, "root": None,
                     "reason": f"could not read [lsp] config: {error}", "install_command": "", "enabled": False,
                     "server": None}]
        rows: list[dict[str, Any]] = []
        now = self.clock()
        async with self._lock:
            entries = list(self.entries.values())
            failures = dict(self._failures)
        for language, spec in table.specs.items():
            language_entries = [entry for entry in entries if entry.language == language and not entry.stopping]
            row: dict[str, Any] = {
                "language": language,
                "enabled": bool(table.enabled and spec.enabled),
                "state": "disabled",
                "pid": None,
                "memory_mb": None,
                "root": None,
                "reason": None,
                "install_command": spec.install_command,
                "server": None,
            }
            if not table.enabled:
                row["reason"] = "LSP is disabled ([lsp] enabled = false)"
                rows.append(row)
                continue
            if language_entries:
                pids = [entry.client.pid for entry in language_entries
                        if entry.client is not None and entry.client.pid is not None]
                memory = (await self._memory_total(language_entries)) if pids else 0
                roots = [str(entry.root) for entry in language_entries]
                row["state"] = ("running" if all(entry.ready and not entry.starting for entry in language_entries)
                                else "indexing")
                row["pid"] = pids[0] if pids else None
                row["memory_mb"] = round(memory / (1024 * 1024)) if pids else None
                row["root"] = roots[0] if len(roots) == 1 else None
                row["roots"] = roots
                row["server"] = language_entries[0].server_path
                reasons = [entry.reason or entry.lock_failure for entry in language_entries if entry.reason or entry.lock_failure]
                row["reason"] = reasons[0] if reasons else None
                rows.append(row)
                continue
            if not spec.enabled:
                row["reason"] = "the language server is disabled"
                rows.append(row)
                continue
            failed = [failure for key, failure in failures.items()
                      if failure.language == language and now - failure.last_failure <= FAILURE_WINDOW]
            if failed:
                latest = max(failed, key=lambda failure: failure.last_failure)
                row.update(state="failed", root=latest.root, reason=latest.reason)
                rows.append(row)
                continue
            state, reason, path = await self._resolve_status(spec)
            row["state"] = state
            row["reason"] = reason
            row["server"] = path
            rows.append(row)
        return rows

    async def stop(self, language: str | None = None, root: str | Path | None = None) -> int:
        """Stop matching running servers (all when neither is given); returns how many were stopped."""
        root_label = str(Path(root).resolve()) if root is not None else None
        async with self._lock:
            victims = [
                entry for entry in self.entries.values()
                if (language is None or entry.language == language)
                and (root_label is None or str(entry.root) == root_label)
            ]
            for entry in victims:
                entry.stopping = True
                self.entries.pop(entry.key, None)
            for key in list(self._failures):
                failure = self._failures[key]
                if ((language is None or failure.language == language)
                        and (root_label is None or failure.root == root_label)):
                    self._failures.pop(key, None)
        await asyncio.gather(*(self._shutdown_entry(entry, timeout=self._shutdown_timeout) for entry in victims),
                             return_exceptions=True)
        return len(victims)

    async def close(self) -> None:
        """Stop every server politely, kill any remaining group, and release watchers."""
        if self._closed:
            return
        self._closed = True
        maintenance = self._maintenance
        self._maintenance = None
        if maintenance is not None and not maintenance.done():
            maintenance.cancel()
            await asyncio.gather(maintenance, return_exceptions=True)
        watch_tasks = list(self._watch_tasks)
        for task in watch_tasks:
            if not task.done():
                task.cancel()
        if watch_tasks:
            await asyncio.gather(*watch_tasks, return_exceptions=True)
        self._watch_tasks.clear()
        async with self._lock:
            entries = list(self.entries.values())
            self.entries.clear()
            for entry in entries:
                entry.stopping = True
        await asyncio.gather(*(self._shutdown_entry(entry, timeout=self._shutdown_timeout) for entry in entries),
                             return_exceptions=True)
        if self._file_watches is not None and self._owns_watches:
            with contextlib.suppress(Exception):
                await self._file_watches.close()
        for entry in entries:
            if entry.client is not None and entry.client.pid is not None:
                with contextlib.suppress(Exception):
                    entry.client.kill_process_group()
