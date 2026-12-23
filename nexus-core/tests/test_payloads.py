import json
import sqlite3

import pytest

from nexus import jsonenc, payloads


def _db():
    db = sqlite3.connect(":memory:")
    db.row_factory = sqlite3.Row
    db.execute("create table event_body (sha text primary key, encoding text, body blob,"
               " raw_bytes int, stored_bytes int, refs int, created real)")
    db.execute("create table event_body_child (sha text, child text, primary key (sha, child))")
    return db


def _round_trip(data, *, request):
    prepared = payloads.prepare_body(data, request=request)
    assert prepared.raw_bytes == payloads.payload_bytes(data) == len(jsonenc.dumps(data))
    db = _db()
    try:
        compressed = payloads.compress_missing(db, prepared)
        payloads.write_body(db, compressed)
        assert payloads.read_body(db, prepared.sha) == data
    finally:
        db.close()


@pytest.mark.parametrize("is_request", [False, True])
def test_prepare_body_round_trips_awkward_json(is_request):
    data = {
        "instructions": "Résumé — naïve café 🚀",
        "messages": [
            {"role": "user", "content": [
                {"type": "text", "text": "héllo wörld"},
                {"type": "image", "source": {"type": "base64",
                                              "data": "data:image/png;base64,QUJDREVGR0g="}},
            ]},
            {"role": "assistant", "content": {"nested": ["data:image/png;base64,ZZZ", {"k": 1.25}]}},
        ],
        "big": 2**100 + 7,
        "floats": [1.5, 1e16, 1e-7, 0.1],
        "surrogate": "lone \ud800 surrogate",
        "unicode_key_é": "value",
    }
    _round_trip(data, request=is_request)


def test_prepare_body_non_request_encodes_once(monkeypatch):
    import nexus.payloads as payloads_mod

    calls = 0
    real = payloads_mod.dumps

    def counting(value):
        nonlocal calls
        calls += 1
        return real(value)

    monkeypatch.setattr(payloads_mod, "dumps", counting)
    prepared = payloads.prepare_body({"a": "é", "b": [1, 2, 3]})
    assert calls == 1
    assert prepared.raw_bytes == payloads.payload_bytes({"a": "é", "b": [1, 2, 3]})


def test_already_stored_stdlib_encoded_body_reads_back():
    data = {"text": "héllo", "big": 2**100}
    raw = json.dumps(data, separators=(",", ":"), ensure_ascii=True).encode()
    sha = payloads.body_sha(raw)
    db = _db()
    try:
        encoding, body = payloads.encode_body(raw)
        db.execute("insert into event_body (sha, encoding, body, raw_bytes, stored_bytes, refs, created)"
                   " values (?, ?, ?, ?, ?, 0, 0)", (sha, encoding, body, len(raw), len(body)))
        assert payloads.read_body(db, sha) == data
    finally:
        db.close()


def _request(count: int) -> dict:
    messages = []
    for i in range(count):
        content: list = [{"type": "text", "text": f"message {i}"}]
        if i % 11 == 0:
            content.append({"type": "image", "source": {
                "type": "base64", "data": f"data:image/png;base64,QUJD{i}"}})
        messages.append({"role": "user" if i % 2 else "assistant", "content": content})
    return {
        "model": "m",
        "instructions": "system prompt " * 10,
        "tools": [{"name": f"tool_{j}", "description": "d",
                   "input_schema": {"type": "object", "properties": {"x": {"type": "string"}}}}
                  for j in range(33)],
        "messages": messages,
    }


@pytest.mark.parametrize("count", [0, 31, 32, 33, 64, 400])
def test_request_chunks_round_trip(count):
    _round_trip(_request(count), request=True)


@pytest.mark.parametrize("key", ["input", "messages", "contents", "tools"])
def test_every_chunked_request_key_round_trips_and_uses_chunks(key):
    data = {key: [{"i": i, "media": f"data:image/png;base64,QUJD{i}"} if i % 9 == 0 else {"i": i}
                  for i in range(70)]}
    prepared = payloads.prepare_body(data, request=True)
    assert any(b'"chunks"' in raw for _sha, raw, _tree, _children in prepared.nodes)
    db = _db()
    try:
        payloads.write_body(db, payloads.compress_missing(db, prepared))
        assert payloads.read_body(db, prepared.sha) == data
    finally:
        db.close()


def test_short_lists_keep_the_old_manifest_format():
    data = {"messages": [{"role": "user", "content": "x"} for _ in range(31)]}
    prepared = payloads.prepare_body(data, request=True)
    raw = prepared.nodes[-1][1]
    assert b'"chunks"' not in raw and b'"list"' in raw


def test_old_manifest_rows_still_read():
    messages = [{"role": "user", "content": f"old {i}"} for i in range(40)]
    data = {"model": "m", "messages": messages}
    nodes = []
    item_shas = []
    for message in messages:
        item = payloads.prepare_body(message, request=True)
        item_shas.append(item.sha)
        nodes.extend(item.nodes)
    raw = jsonenc.dumps(["dict", [
        ["model", ["value", "m"]],
        ["messages", ["list", [["ref", sha] for sha in item_shas]]],
    ]])
    parent = payloads.body_sha(b"request-tree-v1\0" + raw)
    nodes.append((parent, raw, True, tuple(item_shas)))
    prepared = payloads.PreparedBody(parent, tuple(nodes), payloads.payload_bytes(data))
    db = _db()
    try:
        payloads.write_body(db, prepared)
        assert payloads.read_body(db, parent) == data
    finally:
        db.close()


def _parent_chunks(prepared):
    raw = prepared.nodes[-1][1]
    body = json.loads(raw)[1]
    for key, node in body:
        if key == "messages" and node[0] == "chunks":
            groups, tail = node[1]
            return ([ref[1] for ref in groups], [ref[1] for ref in tail])
    raise AssertionError("no chunks node")


def test_two_consecutive_requests_share_all_full_groups_and_write_bounded_edges():
    db = _db()
    try:
        first = _request(70)
        second = _request(71)
        p1 = payloads.prepare_body(first, request=True)
        p2 = payloads.prepare_body(second, request=True)
        groups1, tail1 = _parent_chunks(p1)
        groups2, tail2 = _parent_chunks(p2)
        assert len(groups1) == len(groups2) == 2
        assert groups1 == groups2
        assert len(tail1) == 6 and len(tail2) == 7
        payloads.write_body(db, payloads.compress_missing(db, p1))
        payloads.write_body(db, payloads.compress_missing(db, p2))
        source = {sha for sha, raw, _tree, _children in p2.nodes}
        assert set(groups1) <= source
        edges = db.execute("select count(*) from event_body_child where sha = ?", (p2.sha,)).fetchone()[0]
        # Two shared message groups, the tool group and tail, and the instructions ref.
        assert edges == len(groups2) + 2 + len(tail2) + 1
    finally:
        db.close()


def test_edges_written_per_step_stay_bounded_as_history_grows():
    db = _db()
    try:
        messages = [{"role": "user", "content": f"h{i} " * 50} for i in range(400)]
        tools = [{"name": f"t{j}", "description": "x" * 50} for j in range(33)]
        previous = None
        counts = []
        for step in range(12):
            messages = messages + [{"role": "user", "content": f"new {step}"}]
            prepared = payloads.prepare_body(
                {"model": "m", "instructions": "s" * 2000, "tools": tools, "messages": messages},
                request=True)
            payloads.write_body(db, payloads.compress_missing(db, prepared))
            counts.append(db.execute("select count(*) from event_body_child where sha = ?",
                                     (prepared.sha,)).fetchone()[0])
            if previous is not None:
                groups, _tail = _parent_chunks(prepared)
                groups_prev, _ = _parent_chunks(previous)
                assert groups[:len(groups_prev)] == groups_prev
            previous = prepared
        # 12 groups + at most 31 tail items + one tool group + one tool tail.
        assert max(counts) <= 12 + 31 + 2
        assert max(counts) < 60  # history is 400 messages
    finally:
        db.close()


def _store(tmp_path):
    from nexus.bus import Bus
    from nexus.store import Store

    store = Store(tmp_path / "nexus.db")
    bus = Bus()
    bus.attach(store)
    return store, bus


def _session(store, tmp_path):
    workspace = tmp_path / "proj"
    workspace.mkdir(exist_ok=True)
    project, _ = store.project_for_path(str(workspace))
    return store.create_session(project, title="t", agent="build")


def _assert_refs_and_edges(store):
    bad = store.db.execute(
        "select sha, refs from event_body where refs !="
        " (select count(*) from event_body_child where child = event_body.sha)"
        " + (select count(*) from event where body_sha = event_body.sha)").fetchall()
    assert bad == []
    orphan = store.db.execute(
        "select count(*) from event_body_child where parent not in (select sha from event_body)"
        " or child not in (select sha from event_body)").fetchone()[0]
    assert orphan == 0


def _expire_event(store, event_id):
    with store.db:
        store.db.execute("update event set payload_state = 'expired', body_sha = null where id = ?",
                         (event_id,))


def test_expiry_frees_unshared_groups_and_items_and_keeps_shared_ones(tmp_path):
    store, bus = _store(tmp_path)
    session = _session(store, tmp_path)
    messages = [{"role": "user", "content": f"m{i} " + "x" * 100} for i in range(70)]
    first = {"model": "m", "messages": messages}
    p1 = payloads.prepare_body(first, request=True)
    groups, tail = _parent_chunks(p1)
    a = bus.publish("wire_request", first, session_id=session.id, body=p1)
    second = {"model": "m", "messages": messages[:64] + [
        {"role": "user", "content": f"n{i}"} for i in range(16)]}
    p2 = payloads.prepare_body(second, request=True)
    b = bus.publish("wire_request", second, session_id=session.id, body=p2)
    _assert_refs_and_edges(store)

    _expire_event(store, a["id"])
    _assert_refs_and_edges(store)
    assert payloads.event_data(store.db, store.db.execute(
        "select * from event where id = ?", (b["id"],)).fetchone()) == second
    for sha in groups:
        assert store.db.execute("select 1 from event_body where sha = ?", (sha,)).fetchone()
    for sha in tail:
        assert store.db.execute("select 1 from event_body where sha = ?", (sha,)).fetchone() is None
    assert not store.db.execute("select 1 from event_body where sha = ?", (p1.sha,)).fetchone()

    assert store.delete_session(session.id)
    assert store.db.execute("select count(*) from event_body").fetchone()[0] == 0
    assert store.db.execute("select count(*) from event_body_child").fetchone()[0] == 0
    store.close()


def test_refs_match_edges_plus_events_through_random_adds_and_expiries(tmp_path):
    import random

    store, bus = _store(tmp_path)
    session = _session(store, tmp_path)
    rng = random.Random(7)
    live: dict[int, dict] = {}
    messages: list = []
    for step in range(30):
        if rng.random() < 0.65 or not live:
            messages = (messages + [{"role": "user", "content": f"step {step} " * 40}])[-90:]
            body = {"model": "m", "messages": list(messages)}
            event = bus.publish("wire_request", body, session_id=session.id)
            live[event["id"]] = body
        else:
            event_id = rng.choice(sorted(live))
            body = live.pop(event_id)
            _expire_event(store, event_id)
            row = store.db.execute("select payload_state, body_sha from event where id = ?",
                                   (event_id,)).fetchone()
            assert row["payload_state"] == "expired" and row["body_sha"] is None
        _assert_refs_and_edges(store)
        if live and step % 5 == 0:
            event_id = rng.choice(sorted(live))
            row = store.db.execute("select * from event where id = ?", (event_id,)).fetchone()
            assert payloads.event_data(store.db, row) == live[event_id]
    for event_id in sorted(live):
        _expire_event(store, event_id)
    _assert_refs_and_edges(store)
    assert store.db.execute("select count(*) from event_body").fetchone()[0] == 0
    assert store.db.execute("select count(*) from event_body_child").fetchone()[0] == 0
    store.close()
