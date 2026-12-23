"""Wire payload storage: lossless compression, deduplication and expiry markers.

Only diagnostic wire traffic (`wire_request`, `wire_response`, `wire_event`) is
stored through this module. Conversation messages, snapshots, turn/request/tool
execution rows and semantic lifecycle events stay in their own columns: they are
the context and recovery evidence and are not made dependent on a diagnostic
payload.

Wire payloads are compressed and content-addressed in `event_body`. A request
manifest shares history items, instructions, schemas and inline media components;
reference edges retain each child until its last parent disappears. Legacy
whole-body encodings remain readable. Every event row keeps its id, type, time, sequence and
session; `body_sha` points at the shared body while the payload is live. Expiry
never deletes the envelope or renumbers anything: it clears `body_sha`, writes
an explicit marker into `data` and sets `payload_state = 'expired'`. Replay,
the HTTP event endpoint and exports therefore show the same event id and type
and an obvious statement that the payload expired, rather than an empty event
or a silent hole.
"""
from __future__ import annotations

import hashlib
import json
import sqlite3
import zlib
from dataclasses import dataclass, field
from typing import Any

from .jsonenc import dumps

WIRE_TYPES = frozenset({"wire_request", "wire_response", "wire_event"})
STORED_MARKER = "$nexus_payload"
EXPIRED = "expired"
FULL = "full"


def has_column(row: sqlite3.Row, name: str) -> bool:
    return name in tuple(row.keys())
RAW = "raw"
ZLIB = "zlib"


def payload_bytes(data: Any) -> int:
    return len(dumps(data))


def encode_body(raw: bytes) -> tuple[str, bytes]:
    """Compress a payload, or keep it raw when compression does not pay."""
    compressed = zlib.compress(raw, 6)
    # Small bodies and already-compressed content lose to zlib's header; do not
    # inflate the database just to claim every wire body was compressed.
    if len(compressed) + 16 < len(raw):
        return ZLIB, compressed
    return RAW, raw


def decode_body(encoding: str, body: bytes) -> bytes:
    if encoding == ZLIB:
        return zlib.decompress(body)
    if encoding == RAW:
        return body
    raise ValueError(f"unknown event body encoding {encoding!r}")


def body_sha(raw: bytes) -> str:
    return hashlib.sha256(raw).hexdigest()


def stored_marker(sha: str) -> str:
    return json.dumps({STORED_MARKER: "stored", "sha": sha}, separators=(",", ":"))


def compact_expired_marker(type_: str, original_bytes: int, *, expired_at: float,
                           deadline: float | None = None) -> dict[str, Any]:
    """The small at-rest marker. Human explanation is synthesized on read."""
    return {
        STORED_MARKER: EXPIRED,
        "state": EXPIRED,
        "event_type": type_,
        "original_bytes": max(0, int(original_bytes)),
        "expired_at": expired_at,
        **({"deadline": deadline} if deadline is not None else {}),
    }


def expand_marker(marker: dict[str, Any]) -> dict[str, Any]:
    """Add the descriptive note/resync contract without storing it per event."""
    if marker.get(STORED_MARKER) == "unavailable":
        marker = dict(marker)
        marker.setdefault("reason", "the stored event body record is missing")
        marker["note"] = (
            "This event's diagnostic payload is unavailable; its body record is missing. The event envelope "
            "and durable id are retained. The conversation, snapshots and turn execution records are stored "
            "separately."
        )
        marker.setdefault("resync", "/api/snapshot")
        return marker
    if marker.get(STORED_MARKER) == EXPIRED:
        marker = dict(marker)
        marker.setdefault("reason", "diagnostic wire payload retention")
        marker["note"] = (
            "This diagnostic wire payload expired by retention. The event envelope, durable id, type, "
            "sequence and session are retained, so replay and cursors have no invisible hole. The full "
            "payload is no longer recoverable; the conversation, snapshots and turn execution records are "
            "stored separately and remain complete."
        )
        marker.setdefault("resync", "/api/snapshot")
    return marker


def expired_marker(type_: str, original_bytes: int, *, expired_at: float, reason: str,
                   deadline: float | None = None) -> dict[str, Any]:
    """The full explicit marker returned to readers."""
    marker = compact_expired_marker(type_, original_bytes, expired_at=expired_at, deadline=deadline)
    marker["reason"] = reason
    return expand_marker(marker)


def unavailable_marker(type_: str, original_bytes: int, *, at: float, reason: str) -> dict[str, Any]:
    """A payload whose body is missing, reported explicitly instead of as an empty event."""
    marker = expired_marker(type_, original_bytes, expired_at=at, reason=reason)
    marker["state"] = "unavailable"
    marker[STORED_MARKER] = "unavailable"
    marker["note"] = (
        "This event's diagnostic payload is unavailable; its body record is missing. The event envelope "
        "and durable id are retained. The conversation, snapshots and turn execution records are stored "
        "separately."
    )
    return marker


@dataclass(frozen=True)
class PreparedBody:
    """A wire payload split into content-addressed components, ready to write.

    Building it is pure CPU (JSON encoding and hashing) and touches no database, so a caller can do it on a
    worker thread and hand it to `Store.append_event`; `write_body` then only inserts what is not stored yet.
    """

    sha: str
    #: `(sha, raw, tree, children)` in write order: children before the manifests that reference them.
    nodes: tuple[tuple[str, bytes, bool, tuple[str, ...]], ...]
    #: `payload_bytes(data)`: the event's original payload size.
    raw_bytes: int
    #: sha -> `encode_body(raw)`, for components compressed ahead of the write (`compress_missing`).
    encoded: dict[str, tuple[str, bytes]] = field(default_factory=dict)


def prepare_body(data: Any, *, request: bool = False) -> PreparedBody:
    """Split a payload into the components `store_body` stores. No database access."""
    nodes: list[tuple[str, bytes, bool, tuple[str, ...]]] = []

    def put(value: Any, *, tree: bool = False, children: set[str] | None = None) -> str:
        raw = dumps(value)
        # Distinguish a manifest from an ordinary wire JSON value with equal bytes.
        sha = body_sha((b"request-tree-v1\0" if tree else b"") + raw)
        nodes.append((sha, raw, tree, tuple(sorted(children or ()))))
        return sha

    def tree(value: Any) -> str:
        children: set[str] = set()

        def reference(item: Any) -> list[Any]:
            sha = put(item)
            children.add(sha)
            return ["ref", sha]

        def walk(item: Any, key: str = "") -> list[Any]:
            if isinstance(item, str) and item.startswith("data:"):
                return reference(item)
            if isinstance(item, dict):
                return ["dict", [[k, walk(v, k)] for k, v in item.items()]]
            if isinstance(item, list):
                if key in ("input", "messages", "tools", "contents") and len(item) >= 32:
                    # Fixed groups by position: a full group is one content-addressed
                    # node, so the next request shares it and writes only its edges.
                    groups: list[list[Any]] = []
                    tail: list[list[Any]] = []
                    for start in range(0, len(item), 32):
                        group = item[start:start + 32]
                        if len(group) == 32:
                            refs = []
                            group_children: set[str] = set()
                            for element in group:
                                sha = tree(element)
                                group_children.add(sha)
                                refs.append(["ref", sha])
                            gsha = put(["list", refs], tree=True,
                                       children=group_children)
                            children.add(gsha)
                            groups.append(["ref", gsha])
                        else:
                            for element in group:
                                sha = tree(element)
                                children.add(sha)
                                tail.append(["ref", sha])
                    return ["chunks", groups, tail]
                out = []
                for element in item:
                    if key in ("input", "messages", "tools", "contents"):
                        # An item may itself contain inline media. Its own manifest
                        # owns media refs; subsequent requests share the entire item.
                        sha = tree(element)
                        children.add(sha)
                        out.append(["ref", sha])
                    else:
                        out.append(walk(element))
                return ["list", out]
            if key in ("instructions", "system"):
                return reference(item)
            return ["value", item]

        return put(walk(value), tree=True, children=children)

    if request:
        sha = tree(data)
        # A manifest references its items instead of containing them, so the original
        # payload size comes from one fast encode of the whole request.
        raw_bytes = len(dumps(data))
    else:
        sha = put(data)
        raw_bytes = len(nodes[-1][1])
    return PreparedBody(sha, tuple(nodes), raw_bytes)


def compress_missing(db: Any, prepared: PreparedBody) -> PreparedBody:
    """Compress the components not stored yet, before the write that stores them.

    Run outside the event-log transaction (and the bus lock), so compressing a new response or history item
    does not hold other publishers. A component stored meanwhile is skipped by `write_body`; one removed
    meanwhile is compressed there.
    """
    encoded = dict(prepared.encoded)
    for sha, raw, _tree, _children in prepared.nodes:
        if sha in encoded:
            continue
        if db.execute("select 1 from event_body where sha = ?", (sha,)).fetchone() is None:
            encoded[sha] = encode_body(raw)
    return PreparedBody(prepared.sha, prepared.nodes, prepared.raw_bytes, encoded)


def write_body(db: sqlite3.Connection, prepared: PreparedBody) -> str:
    """Insert a prepared payload's components, compressing only those not stored yet.

    A component already in `event_body` was written with its child edges in the same transaction, so it is
    skipped whole: a request repeats its history, and compressing that again every step is the cost avoided here.
    """
    import time

    for sha, raw, tree, children in prepared.nodes:
        if db.execute("select 1 from event_body where sha = ?", (sha,)).fetchone() is not None:
            continue
        encoding, body = prepared.encoded.get(sha) or encode_body(raw)
        if tree:
            encoding = "tree-v1:" + encoding
        db.execute("insert or ignore into event_body"
                   " (sha, encoding, body, raw_bytes, stored_bytes, refs, created) values (?, ?, ?, ?, ?, 0, ?)",
                   (sha, encoding, body, len(raw), len(body), time.time()))
        for child in children:
            db.execute("insert or ignore into event_body_child values (?, ?)", (sha, child))
    return prepared.sha


def store_body(db: sqlite3.Connection, data: Any, *, request: bool = False) -> str:
    """Store lossless request components once, including exact data-URI strings.

    A versioned manifest separates history items and schemas shared by later
    requests. Image strings are blobs addressed by SHA, retaining their exact
    spelling (including MIME/base64 formatting). Diagnostics never depend on
    the mutable artifact catalogue. Reference edges own children until the last
    envelope using the manifest expires.
    """
    return write_body(db, prepare_body(data, request=request))


def read_body(db: sqlite3.Connection, sha: str) -> Any:
    body = db.execute("select encoding, body from event_body where sha = ?", (sha,)).fetchone()
    if body is None:
        raise LookupError(sha)
    encoding = body["encoding"]
    tree = encoding.startswith("tree-v1:")
    value = json.loads(decode_body(encoding.removeprefix("tree-v1:"), body["body"]))
    if not tree:
        return value

    def walk(node: list[Any]) -> Any:
        kind = node[0]
        if kind == "chunks":
            groups, tail = node[1], node[2]
            out = []
            for ref in groups:
                out.extend(walk(ref))
            for ref in tail:
                out.append(walk(ref))
            return out
        value = node[1]
        if kind == "ref":
            return read_body(db, value)
        if kind == "dict":
            return {k: walk(v) for k, v in value}
        if kind == "list":
            return [walk(v) for v in value]
        if kind == "value":
            return value
        raise ValueError(f"unknown request manifest node {kind!r}")

    return walk(value)


def event_data(db: sqlite3.Connection, row: sqlite3.Row) -> Any:
    """Decode one stored event's payload, including an explicit expiry marker."""
    state = row["payload_state"] if has_column(row, "payload_state") else FULL
    if state == EXPIRED:
        return expand_marker(json.loads(row["data"]))
    sha = row["body_sha"] if has_column(row, "body_sha") else None
    if sha:
        try:
            return read_body(db, sha)
        except LookupError:
            return unavailable_marker(row["type"], row["payload_bytes"] if has_column(row, "payload_bytes") else 0,
                                      at=row["time"], reason="a stored event body component is missing")
    return json.loads(row["data"])


def is_expired(data: Any) -> bool:
    return isinstance(data, dict) and data.get(STORED_MARKER) in (EXPIRED, "unavailable")
