"""Threading for the SQLite store (plan 50, phase 1a; docs/daemon.md § Storage threading).

The store has one write connection and, for reads off the event loop, one
read-only connection per reader thread (WAL lets readers run beside the writer).

* `LockedConnection` wraps a connection and one re-entrant lock. Every statement
  runs under the lock and its rows are fetched before the lock is released, and
  `with conn:` holds the lock for the whole transaction. Store methods hold the
  same lock for their whole body, so one thread at a time is inside a
  transaction on the write connection, whether it is the loop thread (a
  synchronous call site that has not moved yet) or the writer thread.
* `StoreThreads` owns the writer thread (a single-worker executor: a FIFO queue,
  so writes happen in call order) and the reader pool, and gives the async
  facade: `await store.w.name(...)` runs a store method on the writer thread;
  `await store.r.name(...)` runs a read method in a read-only snapshot on a
  reader thread; `.run(fn, *args)` runs `fn(store, *args)` the same way, which
  is how several statements stay one unit (on the writer, one lock hold).
  `await store.w.steps(fn)` runs `fn` on the writer without holding the lock
  across it, for long jobs whose store calls are independent units.
* A read method called on a thread running an event loop, while another thread
  holds the write lock, does not wait for it: it runs on that thread's own
  read-only connection (`side_reader`), in one snapshot of the last commit.
"""
from __future__ import annotations

import asyncio
import concurrent.futures
import contextvars
import logging
import os
import re
import sqlite3
import threading
import time
import traceback
from collections.abc import Callable, Iterator
from typing import TYPE_CHECKING, Any, Self

if TYPE_CHECKING:
    from .store import Store

READERS = 4

log = logging.getLogger(__name__)

# A wait for the writer lock on the event loop thread longer than this logs one warning (see `acquire`).
LOOP_LOCK_WAIT_WARN = 0.05


def _lock_owner(lock: Any) -> str:
    """The thread holding `lock` ("name (ident)"), from CPython's RLock repr; taken before waiting, as afterwards it is us."""
    match = re.search(r"owner=(\d+)", repr(lock))
    if not match:
        return "unknown"
    ident = int(match.group(1))
    return f"{next((t.name for t in threading.enumerate() if t.ident == ident), '?')} ({ident})"


def _caller_site() -> str:
    """The first frames outside the store modules that led to this lock acquisition."""
    here = (__file__, __file__.removesuffix("io.py") + ".py")
    stack = [f for f in traceback.extract_stack()[:-3] if f.filename not in here]
    return " <- ".join(f"{os.path.basename(f.filename)}:{f.lineno} {f.name}" for f in reversed(stack[-3:])) or "?"


def acquire(lock: Any) -> None:
    """`lock.acquire()`, plus a warning when the event loop thread waited longer than `LOOP_LOCK_WAIT_WARN`.

    The uncontended path is one non-blocking acquire. Semantics are unchanged: it still blocks until held."""
    if lock.acquire(False):
        return
    if asyncio._get_running_loop() is None:
        lock.acquire()
        return
    owner = _lock_owner(lock)
    start = time.perf_counter()
    lock.acquire()
    waited = time.perf_counter() - start
    if waited >= LOOP_LOCK_WAIT_WARN:
        log.warning("event loop waited %.0f ms for the store writer lock; caller: %s; holder: %s", waited * 1000, _caller_site(), owner)

# Inside `Runtime.read()` this is the read-only store of the thread running the call; components that keep a
# store (`Runtime`, `Inputs`) answer `.store` with it, so shared read code runs unchanged on a reader.
READER: contextvars.ContextVar[Store | None] = contextvars.ContextVar("nexus_reader_store", default=None)


class Rows:
    """A statement's result, fetched under the lock so no other thread interleaves with it."""

    __slots__ = ("_pos", "_rows", "description", "lastrowid", "rowcount")

    def __init__(self, cursor: sqlite3.Cursor) -> None:
        self.description = cursor.description
        # Always drain: a pragma such as incremental_vacuum has no column description yet yields a row per step.
        self._rows = cursor.fetchall()
        self._pos = 0
        self.rowcount = cursor.rowcount
        self.lastrowid = cursor.lastrowid

    def fetchone(self) -> Any:
        if self._pos >= len(self._rows):
            return None
        row = self._rows[self._pos]
        self._pos += 1
        return row

    def fetchmany(self, size: int = 1) -> list[Any]:
        rows = self._rows[self._pos:self._pos + size]
        self._pos += len(rows)
        return rows

    def fetchall(self) -> list[Any]:
        rows = self._rows[self._pos:]
        self._pos = len(self._rows)
        return rows

    def __iter__(self) -> Iterator[Any]:
        return self

    def __next__(self) -> Any:
        row = self.fetchone()
        if row is None:
            raise StopIteration
        return row


class LockedConnection:
    """A `sqlite3.Connection` whose every use is serialized by one re-entrant lock."""

    def __init__(self, conn: sqlite3.Connection, lock: threading.RLock) -> None:
        self._conn = conn
        self.lock = lock

    def execute(self, sql: str, params: Any = ()) -> Rows:
        acquire(self.lock)
        try:
            return Rows(self._conn.execute(sql, params))
        finally:
            self.lock.release()

    def executemany(self, sql: str, params: Any) -> Rows:
        acquire(self.lock)
        try:
            return Rows(self._conn.executemany(sql, params))
        finally:
            self.lock.release()

    def executescript(self, script: str) -> Any:
        acquire(self.lock)
        try:
            return self._conn.executescript(script)
        finally:
            self.lock.release()

    def commit(self) -> None:
        acquire(self.lock)
        try:
            self._conn.commit()
        finally:
            self.lock.release()

    def rollback(self) -> None:
        acquire(self.lock)
        try:
            self._conn.rollback()
        finally:
            self.lock.release()

    def close(self) -> None:
        acquire(self.lock)
        try:
            self._conn.close()
        finally:
            self.lock.release()

    def __enter__(self) -> Self:
        acquire(self.lock)
        try:
            self._conn.__enter__()
        except BaseException:
            self.lock.release()
            raise
        return self

    def __exit__(self, *exc: object) -> Any:
        try:
            return self._conn.__exit__(*exc)
        finally:
            self.lock.release()

    @property
    def in_transaction(self) -> bool:
        return self._conn.in_transaction

    @property
    def row_factory(self) -> Any:
        return self._conn.row_factory

    @row_factory.setter
    def row_factory(self, value: Any) -> None:
        self._conn.row_factory = value

    def __getattr__(self, name: str) -> Any:
        return getattr(self._conn, name)


class _Calls:
    """`await calls.name(...)`: run the store method `name` on this facade's thread."""

    def __init__(self, threads: StoreThreads, kind: str) -> None:
        self._threads = threads
        self._kind = kind

    def __getattr__(self, name: str) -> Callable[..., Any]:
        if name.startswith("_"):
            raise AttributeError(name)
        if self._kind == "read" and name not in self._threads.read_methods and name != "run":
            raise AttributeError(f"{name} is not a read method of the store")
        if name == "run":
            return self._run
        if name == "steps" and self._kind == "write":
            return self._steps

        async def call(*args: Any, **kwargs: Any) -> Any:
            return await self._submit(lambda store: getattr(store, name)(*args, **kwargs))
        call.__name__ = name
        return call

    async def _run(self, fn: Callable[..., Any], *args: Any, **kwargs: Any) -> Any:
        """Run `fn(store, *args, **kwargs)` on this thread; one lock hold, so its statements are one unit."""
        return await self._submit(lambda store: fn(store, *args, **kwargs))

    async def _steps(self, fn: Callable[..., Any], *args: Any, **kwargs: Any) -> Any:
        """Run `fn(store, ...)` on the writer thread without one lock hold: each store call in it is its own unit,
        so a long job (a retention pass, compressing an event before its commit) does not hold the loop's
        synchronous calls for all of it."""
        return await self._submit(lambda store: fn(store, *args, **kwargs), locked=False)

    async def _submit(self, job: Callable[[Store], Any], *, locked: bool = True) -> Any:
        if self._kind == "write":
            # Shielded: a cancelled caller must not drop a queued write that its own earlier steps depend on.
            future = self._threads.writer.submit(self._threads.write_job, job, locked)
            return await asyncio.shield(asyncio.wrap_future(future))
        loop = asyncio.get_running_loop()
        return await loop.run_in_executor(self._threads.readers, self._threads.read_job, job)


class WalCheckpointer:
    """Checkpoints the WAL from its own thread and connection.

    SQLite's automatic checkpoint runs inside whichever commit crosses the threshold, and most commits still
    happen on the event loop, so the loop paid for copying pages into the database and its `fsync`. The write
    connection turns that off (`wal_autocheckpoint = 0`) and this thread runs a PASSIVE checkpoint every
    `interval` seconds instead: it never waits for readers or blocks the writer, and SQLite releases the GIL
    while it runs. Closing the last connection still checkpoints as before.
    """

    def __init__(self, path: Any, *, interval: float = 1.0) -> None:
        self._path = path
        self._interval = interval
        # Set by retention while idle: a WAL larger than this is truncated (never blocking writers for long).
        self.truncate_above: int | None = None
        self._quiet_until = 0.0
        self._quiet_lock = threading.Lock()
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._run, name="store-checkpoint", daemon=True)
        self._thread.start()

    def _run(self) -> None:
        try:
            conn = sqlite3.connect(self._path, timeout=0.05)  # a TRUNCATE waits at most ~50 ms, else is skipped
        except sqlite3.Error:
            return
        try:
            while not self._stop.wait(self._interval):
                with self._quiet_lock:
                    quiet = time.monotonic() < self._quiet_until
                if quiet:
                    continue
                try:
                    conn.execute("pragma wal_checkpoint(passive)").fetchall()
                    limit = self.truncate_above
                    if limit is not None and self._wal_bytes() > limit:
                        conn.execute("pragma wal_checkpoint(truncate)").fetchall()
                except sqlite3.Error:
                    continue
            try:  # clean shutdown: leave an empty WAL (skipped if a reader or writer is still busy)
                conn.execute("pragma wal_checkpoint(truncate)").fetchall()
            except sqlite3.Error:
                pass
        finally:
            conn.close()

    def _wal_bytes(self) -> int:
        try:
            return os.path.getsize(f"{self._path}-wal")
        except OSError:
            return 0

    def defer(self, seconds: float = 2.0) -> None:
        """Keep checkpoints off the writer's back for `seconds` while a long delete is in progress."""
        with self._quiet_lock:
            self._quiet_until = max(self._quiet_until, time.monotonic() + seconds)

    def stop(self) -> None:
        self._stop.set()
        self._thread.join()


class StoreThreads:
    """The writer thread, the reader pool, the WAL checkpointer and the async facade over a `Store`."""

    def __init__(self, store: Store, read_methods: frozenset[str]) -> None:
        self.store = store
        self.read_methods = read_methods
        self.writer = concurrent.futures.ThreadPoolExecutor(max_workers=1, thread_name_prefix="store-writer")
        self.readers = concurrent.futures.ThreadPoolExecutor(max_workers=READERS, thread_name_prefix="store-reader")
        self.checkpointer = WalCheckpointer(store.path)
        self._local = threading.local()
        self._opened: list[Store] = []
        self._guard = threading.Lock()
        self._closed = False
        self.w = _Calls(self, "write")
        self.r = _Calls(self, "read")

    def write_job(self, job: Callable[[Store], Any], locked: bool = True) -> Any:
        if not locked:
            return job(self.store)
        with self.store._lock:
            return job(self.store)

    def side_reader(self) -> Store | None:
        """This thread's read-only store, for a read that would otherwise wait for another thread's write lock.

        Only on a thread running an event loop (a synchronous call site that has not moved off the loop yet):
        other threads may wait. None once the store is closing."""
        if self._closed or asyncio._get_running_loop() is None:
            return None
        reader = getattr(self._local, "side", None)
        if reader is None:
            with self._guard:
                if self._closed:
                    return None
                reader = self.store._open_reader()
                self._opened.append(reader)
            self._local.side = reader
        return reader

    def read_job(self, job: Callable[[Store], Any]) -> Any:
        reader = getattr(self._local, "store", None)
        if reader is None:
            reader = self.store._open_reader()
            self._local.store = reader
            with self._guard:
                self._opened.append(reader)
        with reader.read_transaction():  # one snapshot for the whole call
            return job(reader)

    def shutdown(self) -> None:
        with self._guard:
            self._closed = True
        self.writer.shutdown(wait=True)
        self.readers.shutdown(wait=True)
        self.checkpointer.stop()
        with self._guard:
            opened, self._opened = self._opened, []
        for reader in opened:
            try:
                reader.db.close()
            except sqlite3.Error:
                pass

