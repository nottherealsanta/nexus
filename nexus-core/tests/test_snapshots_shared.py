"""`Store.snapshots_shared`: parsed snapshots reused while their stored `version` is unchanged."""
from __future__ import annotations

import sqlite3

from nexus.store import Store


def _session(store: Store, tmp_path, snapshot):
    project, _ = store.project_for_path(str(tmp_path))
    return store.create_session(project, title="t", agent="build", snapshot=snapshot)


def test_unchanged_snapshot_is_not_read_again_and_a_write_replaces_it(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    store = Store(tmp_path / "nexus.db")
    s = _session(store, tmp_path, {"a": 1})
    first = store.snapshots_shared([s.id])[s.id]
    assert first == {"a": 1}
    store.db.execute("update session_snapshot set data = '{\"a\": 99}'")  # same version: the kept copy is current
    assert store.snapshots_shared([s.id])[s.id] is first
    store.set_snapshot(s.id, {"a": 2})
    assert store.snapshots_shared([s.id])[s.id] == {"a": 2}
    store.db.execute("delete from session_snapshot")
    assert store.snapshots_shared([s.id]) == {}


def test_version_column_is_added_to_an_older_database(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    path = tmp_path / "nexus.db"
    store = Store(path)
    s = _session(store, tmp_path, {"a": 1})
    store.close()
    raw = sqlite3.connect(path)
    raw.execute("alter table session_snapshot drop column version")
    raw.commit()
    raw.close()
    store = Store(path)
    assert store.snapshots_shared([s.id])[s.id] == {"a": 1}
