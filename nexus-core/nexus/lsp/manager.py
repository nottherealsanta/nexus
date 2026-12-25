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
INITIALIZE_TIMEOUT = 20.0
SYNC_BUDGET = 0.3  # seconds a lookup may spend comparing the project with the disk
FIRST_SCAN_BUDGET = 5.0
MAX_OPENED_CHANGES = 50  # more changed files than this are only announced, not opened
SETTLE_SECONDS = 0.15  # rust-analyzer loads announced files on another thread
UNSCANNED_DIRS = frozenset({"node_modules", "target", "venv", "__pycache__", "site-packages"})
CREATED, CHANGED, DELETED = 1, 2, 3


def _stamp(path: Path | str) -> tuple[int, int] | None:
    try:
        info = os.stat(path)
    except OSError:
        return None
    return info.st_mtime_ns, info.st_size


def _scan(root: Path, relevant: Callable[[Path], bool], budget: float) -> tuple[dict[Path, tuple[int, int]], bool]:
    """The server's files under `root` with their mtime and size, and whether all were seen. Blocking."""
    deadline = time.monotonic() + budget
    found: dict[Path, tuple[int, int]] = {}
    pending = [str(root)]
    while pending:
        if time.monotonic() > deadline:
            return found, False
        try:
            with os.scandir(pending.pop()) as entries:
                for item in entries:
                    if item.is_dir(follow_symlinks=False):
                        if not item.name.startswith(".") and item.name not in UNSCANNED_DIRS:
                            pending.append(item.path)
                    elif relevant(Path(item.path)) and (stamp := _stamp(item.path)) is not None:
                        found[Path(item.path)] = stamp
        except OSError:
            continue
    return found, True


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
    fresh: bool = True  # False when the project could not be compared with the disk in time
    refresh: Callable[[], Any] | None = field(default=None, repr=False, compare=False)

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
    loaded: bool = False  # a server_status server has been ready once
    held_changes: dict[str, int] = field(default_factory=dict)  # uri -> change type, until loaded
    files: dict[Path, tuple[int, int]] = field(default_factory=dict)  # what the server was last told of
    progress_ended: bool = False
    progress_active: set[Any] = field(default_factory=set)
    sync_lock: asyncio.Lock = field(default_factory=asyncio.Lock)
    active_zero: asyncio.Event = field(default_factory=asyncio.Event)
    stale: bool = False
    stale_reason: str | None = None

    def __post_init__(self) -> None:
        self.active_zero.set()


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
        self._stopping: dict[int, _Entry] = {}  # popped from `entries` but the process may still be alive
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
            with contextlib.suppress(Exception):
                await self.reconcile()  # covers a hand-edited config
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
        if not entry.starting and entry.spec.ready == "server_status" and entry.client is not None:
            outcome = self._apply_readiness(entry)
            if outcome.status == "unavailable":
                entry.ready = False
                entry.indexing = True
                entry.reason = outcome.reason
        if not entry.starting and entry.spec.ready != "server_status":
            self._apply_readiness(entry)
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
        if not entry.starting and entry.spec.ready == "progress" and entry.client is not None:
            self._apply_readiness(entry)
        entry.status_event.set()

    # --- starting and readiness -------------------------------------------------------------------------------

    def _apply_readiness(self, entry: _Entry) -> _StartOutcome:
        """Read the current server status/progress into entry.ready/indexing/reason without blocking."""
        if entry.stopping:
            return _StartOutcome("unavailable", f"{entry.language} language server was stopped")
        client = entry.client
        if client is not None and client.returncode is not None:
            entry.ready = False
            entry.indexing = True
            entry.reason = f"{entry.language} language server exited while indexing"
            return _StartOutcome("unavailable", entry.reason)
        mode = entry.spec.ready
        if mode == "immediate":
            entry.ready = True
            entry.indexing = False
            entry.reason = None
            return _StartOutcome("ok")
        if mode == "server_status":
            status = dict(client.server_status) if client is not None else {}
            health = status.get("health")
            message = str(status.get("message") or "")
            if entry.lock_failure:
                entry.ready = False
                entry.indexing = True
                entry.reason = f"Rust workspace needs an updated Cargo.lock and --locked prevents writing it: {entry.lock_failure}"
                return _StartOutcome("unavailable", entry.reason)
            if health in ("warning", "error") and _is_lock_failure(message):
                entry.lock_failure = message
                entry.ready = False
                entry.indexing = True
                entry.reason = f"Rust workspace needs an updated Cargo.lock and --locked prevents writing it: {message}"
                return _StartOutcome("unavailable", entry.reason)
            if status.get("quiescent") and health == "ok":
                entry.ready = True
                entry.indexing = False
                entry.reason = None
                self._loaded(entry)
                return _StartOutcome("ok")
            entry.ready = False
            entry.indexing = True
            if not status:
                entry.reason = "waiting for server status"
            else:
                detail = f"server status: {health or 'unknown'}"
                if not status.get("quiescent"):
                    detail += ", not quiescent"
                if message:
                    detail += f" ({message.splitlines()[0][:200]})"
                entry.reason = detail
            return _StartOutcome("indexing", entry.reason)
        # progress
        if entry.progress_seen and entry.progress_ended and not entry.progress_active:
            entry.ready = True
            entry.indexing = False
            entry.reason = None
            return _StartOutcome("ok")
        entry.ready = False
        entry.indexing = True
        entry.reason = ("waiting for progress completion" if entry.progress_seen
                        else "waiting for progress to start")
        return _StartOutcome("indexing", entry.reason)

    def _loaded(self, entry: _Entry) -> None:
        """First readiness: send the watched-file changes held back during the initial load."""
        entry.loaded = True
        if entry.held_changes and entry.client is not None:
            changes = [{"uri": uri, "type": kind} for uri, kind in entry.held_changes.items()]
            entry.held_changes = {}
            self._track_watch_task(self._notify_watched(entry.client, changes))

    @staticmethod
    async def _notify_watched(client: LspClient, changes: list[dict[str, Any]]) -> None:
        with contextlib.suppress(LspError, OSError, TimeoutError):
            await client.notify("workspace/didChangeWatchedFiles", {"changes": changes})

    async def _wait_ready(self, entry: _Entry, deadline: float, limit: float) -> _StartOutcome:
        loop = asyncio.get_running_loop()
        if entry.spec.ready == "immediate":
            return self._apply_readiness(entry)
        while True:
            entry.status_event.clear()
            outcome = self._apply_readiness(entry)
            if outcome.status != "indexing":
                return outcome
            remaining = deadline - loop.time()
            if remaining <= 0:
                detail = outcome.reason or "server is still indexing"
                reason = f"still indexing after {limit:g}s; {detail}"
                entry.ready = False
                entry.indexing = True
                entry.reason = reason
                return _StartOutcome("indexing", reason)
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
            entry.files, _complete = await asyncio.to_thread(
                _scan, entry.root.resolve(), lambda path: self._watched_relevant(entry, path), FIRST_SCAN_BUDGET)
            await client.start()
            capabilities = {
                **DEFAULT_CLIENT_CAPABILITIES,
                "experimental": {"serverStatusNotification": True},
            }
            await client.initialize(
                root_uri=file_uri(entry.root),
                workspace_folders=[entry.root],
                capabilities=capabilities,
                timeout=INITIALIZE_TIMEOUT,
            )
            self._lease_watch(entry)
            entry.exit_task = asyncio.create_task(self._watch_exit(entry, client), name=f"lsp-exit-{entry.language}")
            return _StartOutcome("ok")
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
        if outcome.status != "unavailable":
            entry.starting = False
            outcome = self._apply_readiness(entry)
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
        self._stopping[id(entry)] = entry
        client = entry.client
        if client is not None:
            with contextlib.suppress(Exception):
                await client.shutdown(timeout=self._shutdown_timeout)
        exit_task = entry.exit_task
        if exit_task is not None and not exit_task.done():
            exit_task.cancel()
            await asyncio.gather(exit_task, return_exceptions=True)
        self._release_watch(entry)
        self._stopping.pop(id(entry), None)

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
        async with entry.sync_lock:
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
            entries = [entry for entry in self.entries.values() if not entry.stopping and not entry.stale]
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

    @staticmethod
    def _watched_relevant(entry: _Entry, path: Path) -> bool:
        if path.suffix.lower() in entry.spec.extensions:
            return True
        if path.name in entry.spec.root_markers:
            return True
        return entry.spec.language == "rust" and path.name == "Cargo.lock"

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
            entries = [entry for entry in self.entries.values()
                       if not entry.stopping and not entry.stale and entry.client is not None]
        for entry in entries:
            client = entry.client
            if client is None or client.returncode is not None:
                continue
            root = entry.root.resolve()
            changes: dict[Path, int] = {}
            for path in resolved_paths:
                if not self._watched_relevant(entry, path) or not path.is_relative_to(root):
                    continue
                stamp = _stamp(path)
                if stamp is None:
                    entry.files.pop(path, None)
                    changes[path] = DELETED
                else:
                    changes[path] = CHANGED if path in entry.files or file_uri(path) in client.documents else CREATED
                    entry.files[path] = stamp
            await self._apply_changes(entry, changes)

    async def _apply_changes(self, entry: _Entry, changes: dict[Path, int]) -> None:
        client = entry.client
        if not changes or client is None or client.returncode is not None:
            return
        # rust-analyzer told of a Cargo.lock change during its first load can report quiescent with an
        # empty crate graph for good.
        holding = entry.spec.ready == "server_status" and not entry.loaded
        for path, kind in changes.items():
            # An opened document takes effect before the next request; an announcement alone may not.
            opened = file_uri(path) in client.documents
            source = path.suffix.lower() in entry.spec.extensions
            if opened or (source and kind != DELETED and not holding and len(changes) <= MAX_OPENED_CHANGES):
                await self._sync_path_entry(entry, path)
        watched = [{"uri": file_uri(path), "type": kind} for path, kind in changes.items()]
        if holding:
            entry.held_changes.update((change["uri"], change["type"]) for change in watched)
        else:
            await self._notify_watched(client, watched)

    async def _refresh(self, entry: _Entry) -> tuple[bool, bool]:
        """Tell the server what changed on disk; returns (everything was compared, the file set or a manifest moved)."""
        root = entry.root.resolve()
        try:
            async with asyncio.timeout(SYNC_BUDGET * 3):
                found, complete = await asyncio.to_thread(
                    _scan, root, lambda path: self._watched_relevant(entry, path), SYNC_BUDGET)
                changes: dict[Path, int] = {}
                for path, stamp in found.items():
                    known = entry.files.get(path)
                    if known != stamp:
                        changes[path] = CREATED if known is None else CHANGED
                        entry.files[path] = stamp
                if complete:
                    for path in [path for path in entry.files if path not in found]:
                        del entry.files[path]
                        changes[path] = DELETED
                await self._apply_changes(entry, changes)
        except TimeoutError:
            return False, True
        moved = any(kind != CHANGED or path.suffix.lower() not in entry.spec.extensions
                    for path, kind in changes.items())
        return complete, moved

    def _watch_published(self, kind: str, data: dict[str, Any]) -> None:
        if kind not in ("files.changed", "git.changed"):
            return
        try:
            asyncio.get_running_loop()
        except RuntimeError:
            return
        self._track_watch_task(self._handle_watch_event(kind, data))

    async def _handle_watch_event(self, kind: str, data: dict[str, Any]) -> None:
        root_value = data.get("workspace") or data.get("project_id")
        if not isinstance(root_value, str) or not root_value:
            return
        root = Path(root_value).resolve()
        paths = [Path(root) / str(rel) for rel in (data.get("paths") or [])]
        if data.get("all"):
            async with self._lock:
                for entry in self.entries.values():
                    if entry.stopping:
                        continue
                    try:
                        entry.root.resolve().relative_to(root)
                    except ValueError:
                        continue
                    entry.stale = True
                    entry.stale_reason = "files changed in bulk (git checkout or worktree update)"
            return
        if paths:
            await self.note_changed(paths)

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
        self._stopping[id(entry)] = entry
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
        self._stopping.pop(id(entry), None)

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
        entry.active_zero.clear()
        entry.last_used = self.clock()

        def release() -> None:
            if entry.active > 0:
                entry.active -= 1
            if entry.active == 0:
                entry.active_zero.set()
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
        loop = asyncio.get_running_loop()
        limit = 20.0 if wait is None else max(0.0, float(wait))
        deadline = loop.time() + limit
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
        server_path: str | None = None
        while True:
            async with self._lock:
                existing = self.entries.get(key)
            if existing is not None:
                if existing.stale:
                    if existing.active > 0:
                        remaining = deadline - loop.time()
                        if remaining <= 0:
                            return AcquireResult(
                                status="indexing", language=existing.language, root=str(existing.root),
                                server=existing.server_path,
                                reason=f"{existing.stale_reason or 'server is stale'}; "
                                       "waiting for active lookups to finish",
                            )
                        with contextlib.suppress(TimeoutError):
                            await asyncio.wait_for(existing.active_zero.wait(), remaining)
                        if existing.active > 0:
                            return AcquireResult(
                                status="indexing", language=existing.language, root=str(existing.root),
                                server=existing.server_path,
                                reason=f"{existing.stale_reason or 'server is stale'}; "
                                       "waiting for active lookups to finish",
                            )
                    async with self._lock:
                        victim = None
                        if self.entries.get(key) is existing and existing.active == 0:
                            existing.stopping = True
                            self.entries.pop(key, None)
                            victim = existing
                    if victim is not None:
                        remaining = max(0.1, deadline - loop.time())
                        await self._shutdown_entry(victim, timeout=min(self._shutdown_timeout, remaining))
                    continue
                return await self._join_entry(existing, path, deadline=deadline, limit=limit)

            if server_path is None:
                server_path, reason = await resolve_executable(spec, root)
                if server_path is None:
                    return AcquireResult(status="unavailable", language=spec.language, root=str(root), reason=reason)

            async with self._start_lock:
                async with self._lock:
                    existing = self.entries.get(key)
                if existing is not None:
                    entry = existing
                else:
                    denied = await self._make_room(table, key)
                    if denied is not None:
                        return AcquireResult(status="unavailable", language=spec.language, root=str(root), reason=denied)
                    entry = _Entry(key=key, language=spec.language, root=root, spec=spec, server_path=server_path,
                                   last_used=self.clock())
                    entry.start_task = asyncio.create_task(self._run_start(entry), name=f"lsp-start-{spec.language}")
                    async with self._lock:
                        self.entries[key] = entry
                    self._ensure_maintenance()
            if entry.stale:
                continue
            return await self._join_entry(entry, path, deadline=deadline, limit=limit)

    async def _join_entry(self, entry: _Entry, path: str | Path, *, deadline: float, limit: float) -> AcquireResult:
        loop = asyncio.get_running_loop()
        task = entry.start_task
        if task is not None and not task.done():
            remaining = max(0.0, deadline - loop.time())
            try:
                outcome = await asyncio.wait_for(asyncio.shield(task), timeout=remaining)
            except TimeoutError:
                return AcquireResult(
                    status="indexing", language=entry.language, root=str(entry.root),
                    server=entry.server_path, reason=f"still starting after {limit:g}s",
                )
            except asyncio.CancelledError:
                # A cancelled start means the server was stopped, unless this caller was cancelled too.
                current = asyncio.current_task()
                if not task.cancelled() or (current is not None and current.cancelling()):
                    raise
                return AcquireResult(status="unavailable", language=entry.language, root=str(entry.root),
                                     reason="the language server was stopped")
            except Exception as error:  # noqa: BLE001 - start task normally returns typed outcomes
                return AcquireResult(status="unavailable", language=entry.language, root=str(entry.root),
                                     reason=f"could not start {entry.language} language server: {error}")
        elif task is not None:
            if task.cancelled():
                return AcquireResult(status="unavailable", language=entry.language, root=str(entry.root),
                                     reason=f"the start of {entry.language} language server was cancelled")
            try:
                outcome = task.result()
            except Exception as error:  # noqa: BLE001
                return AcquireResult(status="unavailable", language=entry.language, root=str(entry.root),
                                     reason=f"could not start {entry.language} language server: {error}")
        else:
            outcome = _StartOutcome("ok")
        if outcome.status == "unavailable":
            return AcquireResult(status="unavailable", language=entry.language, root=str(entry.root),
                                 server=entry.server_path, reason=outcome.reason)
        outcome = await self._wait_ready(entry, deadline, limit)
        if outcome.status == "unavailable":
            async with self._lock:
                if self.entries.get(entry.key) is entry:
                    self.entries.pop(entry.key, None)
                if not entry.failed_recorded:
                    entry.failed_recorded = True
                    self._mark_failure(entry.key, entry.language, entry.root, outcome.reason or "failed to start")
            await self._cleanup_failed(entry)
            return AcquireResult(status="unavailable", language=entry.language, root=str(entry.root),
                                 server=entry.server_path, reason=outcome.reason)
        if entry.stopping:
            return AcquireResult(status="unavailable", language=entry.language, root=str(entry.root),
                                 reason="the language server was stopped")
        if entry.client is not None:
            await self._sync_path_entry(entry, path)
        fresh = True
        if outcome.status == "ok" and entry.client is not None:
            fresh, moved = await self._refresh(entry)
            if moved and entry.spec.ready == "server_status":
                await asyncio.sleep(SETTLE_SECONDS)
                outcome = await self._wait_ready(entry, deadline, limit)
                if outcome.status == "unavailable":
                    return AcquireResult(status="unavailable", language=entry.language, root=str(entry.root),
                                         server=entry.server_path, reason=outcome.reason)
        async with self._lock:
            if entry.stopping or self.entries.get(entry.key) is not entry:
                return AcquireResult(status="unavailable", language=entry.language, root=str(entry.root),
                                     reason="the language server was stopped")
            if entry.stale:
                return AcquireResult(
                    status="indexing", language=entry.language, root=str(entry.root), server=entry.server_path,
                    reason=entry.stale_reason or "the language server is stale after a bulk file change",
                )
            result = self._result_for(entry, outcome)
            result.fresh = fresh
            result.refresh = lambda: self._refresh(entry)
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
            entries = list(self.entries.values()) + [
                entry for entry in self._stopping.values()
                if entry.client is not None and entry.client.returncode is None
            ]
            failures = dict(self._failures)
        # Table order, so rows do not move as servers start and stop. A language removed from the table
        # keeps its row, last, until its process is gone.
        specs = dict(table.specs)
        for entry in entries:
            specs.setdefault(entry.language, entry.spec)
        for language, spec in specs.items():
            language_entries = [entry for entry in entries if entry.language == language]
            row: dict[str, Any] = {
                "language": language,
                "enabled": bool(table.enabled and language in table.specs and spec.enabled),
                "state": "disabled",
                "pid": None,
                "memory_mb": None,
                "root": None,
                "reason": None,
                "install_command": spec.install_command,
                "server": None,
            }
            if language_entries:
                pids = [entry.client.pid for entry in language_entries
                        if entry.client is not None and entry.client.pid is not None]
                memory = (await self._memory_total(language_entries)) if pids else 0
                roots = [str(entry.root) for entry in language_entries]
                row["state"] = ("running" if all(entry.ready and not entry.starting and not entry.stale
                                                for entry in language_entries) else "indexing")
                row["pid"] = pids[0] if pids else None
                row["memory_mb"] = round(memory / (1024 * 1024)) if pids else None
                row["root"] = roots[0] if len(roots) == 1 else None
                row["roots"] = roots
                row["server"] = language_entries[0].server_path
                reasons = [entry.stale_reason or entry.reason or entry.lock_failure for entry in language_entries
                           if entry.stale or entry.reason or entry.lock_failure]
                row["reason"] = reasons[0] if reasons else None
                rows.append(row)
                continue
            if not table.enabled:
                row["reason"] = "LSP is disabled ([lsp] enabled = false)"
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

    async def reconcile(self) -> int:
        """Stop servers the current config no longer allows; returns how many were stopped."""
        if not self.entries:
            return 0
        table = await self._table()
        async with self._lock:
            victims = [
                entry for entry in self.entries.values()
                if not table.enabled or entry.language not in table.specs or not table.specs[entry.language].enabled
            ]
            for entry in victims:
                entry.stopping = True
                self.entries.pop(entry.key, None)
        await asyncio.gather(*(self._shutdown_entry(entry, timeout=self._shutdown_timeout) for entry in victims),
                             return_exceptions=True)
        return len(victims)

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
