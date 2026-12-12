"""Plan 71: the loop lock-wait detector and the writer-lock-free steering enumeration."""
import asyncio
import logging
import threading
import time

import pytest

from nexus import storeio
from nexus.inputs import Inputs
from nexus.store import Store

LOGGER = "nexus.storeio"


def hold_in_thread(lock: threading.RLock, seconds: float) -> threading.Thread:
    held = threading.Event()

    def run() -> None:
        with lock:
            held.set()
            time.sleep(seconds)

    thread = threading.Thread(target=run, name="test-holder")
    thread.start()
    assert held.wait(5)
    return thread


@pytest.fixture
def store(tmp_path):
    store = Store(tmp_path / "nexus.db")
    yield store
    store.close()


def test_warns_when_loop_waits_for_the_writer_lock(store, caplog):
    caplog.set_level(logging.WARNING, logger=LOGGER)
    holder = hold_in_thread(store._lock, 0.3)

    async def go() -> None:
        store.db.execute("select 1")

    asyncio.run(go())
    holder.join()
    records = [r for r in caplog.records if r.name == LOGGER]
    assert len(records) == 1
    message = records[0].getMessage()
    assert "event loop waited" in message and "test_loop_lock_stalls.py" in message
    assert "test-holder" in message


def test_no_warning_off_loop_or_under_threshold(store, caplog, monkeypatch):
    caplog.set_level(logging.WARNING, logger=LOGGER)
    holder = hold_in_thread(store._lock, 0.2)
    store.db.execute("select 1")  # not on a loop: waits silently
    holder.join()

    monkeypatch.setattr(storeio, "LOOP_LOCK_WAIT_WARN", 5.0)
    holder = hold_in_thread(store._lock, 0.1)

    async def go() -> None:
        store.db.execute("select 1")

    asyncio.run(go())
    holder.join()
    store.db.execute("select 1")
    assert not [r for r in caplog.records if r.name == LOGGER]


def test_steering_enumeration_does_not_wait_for_the_writer(store):
    Inputs(store)
    store.db.execute("pragma foreign_keys = off")
    with store.db:
        for n, mode in enumerate(["steer", "queue", "steer"]):
            store.db.execute(
                "insert into pending_input (id,session_id,mode,parts,created,position,state)"
                " values (?,?,?,?,?,?,'pending')", (f"i{n}", "s1", mode, "[]", float(n), n))
    holder = hold_in_thread(store._lock, 1.0)

    async def go() -> list:
        start = time.perf_counter()
        rows = store.pending_steers("s1")
        assert time.perf_counter() - start < 0.5
        return rows

    rows = asyncio.run(go())
    holder.join()
    assert [iid for iid, _ in rows] == ["i0", "i2"]
