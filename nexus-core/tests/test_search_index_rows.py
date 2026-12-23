"""The FTS row lookup table stays in step with `search_index` and never forces a full FTS scan."""
from __future__ import annotations

from manager_seed import project as make_project

from nexus.llmhub.types import Message, Text
from nexus.store import Store


def assert_synced(store: Store) -> None:
    columns = "rowid, session_id, kind, message_id"
    missing = store.db.execute(
        f"select count(*) from (select {columns} from search_index except select {columns} from search_index_row)"
    ).fetchone()[0]
    extra = store.db.execute(
        f"select count(*) from (select {columns} from search_index_row except select {columns} from search_index)"
    ).fetchone()[0]
    assert (missing, extra) == (0, 0)


def run_turn(store: Store, session_id: str, user: str, answer: str) -> str:
    store.append_message(session_id, Message("user", (Text(user),)))
    turn = store.start_turn(session_id)
    store.save_assistant_message(session_id, Message("assistant", (Text(answer),)), turn_id=turn["id"])
    store.finish_turn(turn["id"], "completed", steps=1)
    return turn["id"]


def test_the_lookup_table_never_diverges(tmp_path):
    store = Store(tmp_path / "nexus.db")
    try:
        proj = make_project(store, tmp_path, "p")
        session = store.create_session(proj, title="Alpha", agent="build")
        assert_synced(store)
        store.append_message(session.id, Message("user", (Text("first question"),)))
        assert_synced(store)
        store.update_session(session.id, title="Beta")
        assert_synced(store)
        store.set_topic(session.id, "A clear topic", store.last_message_seq(session.id))
        assert_synced(store)
        turn_id = run_turn(store, session.id, "second question", "The zebra cache is fixed.")
        assert_synced(store)
        store.set_turn_recovery(turn_id, "done")
        assert_synced(store)
        assert {hit["kind"] for hit in store.search("zebra")} == {"final_answer"}
        assert store.search("Beta")

        store.delete_session(session.id)
        assert_synced(store)
        assert store.search("zebra") == [] and store.search("Beta") == []

        proj2 = make_project(store, tmp_path, "p2")
        doomed = store.create_session(proj2, title="Doomed", agent="build")
        run_turn(store, doomed.id, "doomed question", "The doomed answer.")
        store.set_topic(doomed.id, "doomed topic", store.last_message_seq(doomed.id))
        while store.delete_session_rows([doomed.id], 1000):
            pass
        store.delete_project(proj2.id)
        assert_synced(store)
        assert store.session(doomed.id) is None
        assert store.search("doomed") == []
    finally:
        store.close()


def test_backfill_on_an_existing_fts_index_keeps_search_results(tmp_path):
    path = tmp_path / "nexus.db"
    store = Store(path)
    proj = make_project(store, tmp_path, "p")
    session = store.create_session(proj, title="Zebra notes", agent="build")
    run_turn(store, session.id, "question about the giraffe", "The zebra answer.")
    store.set_topic(session.id, "zebra topic", store.last_message_seq(session.id))
    before = store.search("zebra")
    assert before
    assert store.db.execute("select search_row_ready from storage_metrics").fetchone()[0] == 1

    # Make it look like an existing database from before the lookup table: FTS rows with no mapping.
    with store.db:
        store.db.execute("drop table search_index_row")
        store.db.execute("update storage_metrics set search_row_ready = 0")
    store.close()
    store = Store(path)
    try:
        assert store.db.execute("select search_row_ready from storage_metrics").fetchone()[0] == 1
        assert_synced(store)
        assert store.search("zebra") == before
        assert store.db.execute("select count(*) from search_index_row").fetchone()[0] > 0
    finally:
        store.close()


def test_no_search_index_write_path_full_scans_the_fts_table(tmp_path):
    store = Store(tmp_path / "nexus.db")
    try:
        original = store.db.execute
        seen: list[tuple[str, object]] = []

        def spy(sql: str, params: object = ()):
            seen.append((sql, params))
            return original(sql, params)

        store.db.execute = spy
        proj = make_project(store, tmp_path, "p")
        first = store.create_session(proj, title="Alpha", agent="build")
        store.update_session(first.id, title="Beta")
        store.set_topic(first.id, "topic text", store.last_message_seq(first.id))
        turn_id = run_turn(store, first.id, "question", "The zebra answer.")
        store.set_turn_recovery(turn_id, "done")  # replaces the final-answer row
        store.delete_session_rows([first.id], 1000)
        second = store.create_session(proj, title="Other", agent="build")
        store.delete_session(second.id)
        try:
            third = store.create_session(proj, title="Third", agent="build")
            store.set_topic(third.id, "another topic", store.last_message_seq(third.id))
            store.delete_session(third.id)
        finally:
            store.db.execute = original

        statements = [sql for sql, _ in seen
                      if "search_index" in sql and sql.lstrip().lower().startswith(("delete ", "select "))]
        assert len(statements) >= 6
        for sql, params in seen:
            if not ("search_index" in sql and sql.lstrip().lower().startswith(("delete ", "select "))):
                continue
            plan = [row["detail"] for row in original("explain query plan " + sql, params)]
            full = [detail for detail in plan
                    if "search_index VIRTUAL TABLE" in detail and "INDEX 0:=" not in detail]
            assert not full, (sql, plan)
    finally:
        store.close()
