"""Plan 71: one-time migrations walk a bounded window per call, so no call holds the writer lock for a whole table."""
import threading

import pytest

from nexus.llmhub.types import Message, Text
from nexus.store import Store


@pytest.fixture
def store(tmp_path):
    store = Store(tmp_path / "nexus.db")
    yield store
    store.close()


def cursor(store, name):
    return store.db.execute(f"select {name} from storage_metrics where id = 1").fetchone()[0]


def test_tool_output_dedupe_scans_one_window_and_advances(store):
    store.db.execute("pragma foreign_keys = off")
    with store.db:
        for n in range(30):
            store.db.execute("insert into turn_tool (turn_id, session_id, call_id, name, state) values (?,?,?,?,?)",
                             ("t", "s", f"c{n}", "x", "inserted"))
    assert store.dedupe_tool_outputs(limit=5, window=10) == 0
    assert cursor(store, "tool_output_cursor") == 10
    store.dedupe_tool_outputs(limit=5, window=10)
    store.dedupe_tool_outputs(limit=5, window=10)
    assert cursor(store, "tool_output_cursor") == 20  # never past the newest rows


def test_image_and_turn_link_migrations_scan_one_window(store):
    store.db.execute("pragma foreign_keys = off")
    with store.db:
        for n in range(30):
            store.db.execute("insert into message (id, session_id, seq, role, parts, created) values (?,?,?,?,?,?)",
                             (f"m{n}", "s", n, "user", "[]", 1.0))
            store.db.execute("insert into event (session_id, seq, time, type, data) values (null, ?, 1, 'x', '{}')", (n,))
    assert store.externalize_message_images(limit=5, window=10) == 0
    assert cursor(store, "image_cursor") == 10
    assert store.backfill_wire_turn_ids(limit=5, window=10) == 0
    assert cursor(store, "turn_link_cursor") == 10


def test_protected_scan_does_not_hold_the_writer(store, tmp_path):
    project, _ = store.project_for_path(str(tmp_path))
    session = store.create_session(project, title="t", agent="build", model="")
    store.start_turn(session.id)
    held, release = threading.Event(), threading.Event()

    def holder():
        with store._lock:
            held.set()
            release.wait(5)

    thread = threading.Thread(target=holder)
    thread.start()
    assert held.wait(5)
    try:
        assert store.protected_sessions_snapshot() == {session.id}
    finally:
        release.set()
        thread.join()
    assert store._session_protected(session.id)


def test_compaction_looks_for_unlinked_messages_without_the_writer_and_rechecks_new_ones(store, tmp_path, monkeypatch):
    project, _ = store.project_for_path(str(tmp_path))
    session = store.create_session(project, title="t", agent="build", model="")
    with store.db:
        store.db.execute("insert into event (session_id, seq, time, type, data) values (?, 1, 1, 'x', '{}')",
                         (session.id,))
    scan, locked_elsewhere = store.scan, []

    def add_after_scan(sql, params=()):
        free = threading.Thread(target=lambda: locked_elsewhere.append(not store._lock.acquire(timeout=1))
                                or store._lock.release())
        free.start()
        free.join()
        rows = scan(sql, params)
        if "seq <= ?" in sql:
            store.append_message(session.id, Message("user", (Text("late"),)))
        return rows

    monkeypatch.setattr(store, "scan", add_after_scan)
    assert store.compact_session(session.id, now=10**10) is None
    assert locked_elsewhere == [False, False]
    assert store.events(session.id)
