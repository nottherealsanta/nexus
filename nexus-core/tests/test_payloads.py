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
