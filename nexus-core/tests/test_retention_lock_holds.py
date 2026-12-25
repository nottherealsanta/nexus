"""Plan 71: one-time migrations walk a bounded window per call, so no call holds the writer lock for a whole table."""
import pytest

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
