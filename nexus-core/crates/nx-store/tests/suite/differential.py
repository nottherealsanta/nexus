"""The Python half of the differential test: `corpus`, `report`, `retain` and `dump`."""

import json
import random
import sqlite3
import sys
from pathlib import Path

from nexus import inspector_data
from nexus.bus import Bus
from nexus.export import ExportView, stream
from nexus.llmhub.types import Message, Text, ToolCall, ToolResult, Usage
from nexus.retention import Retention, Settings
from nexus.store import Store

QUERIES = ["alpha", "beta gamma", "delt", "naïve", "cache bug", "Session", "topic", "omega alpha beta", "absent"]
WORDS = ["alpha", "beta", "gamma", "delta", "cache", "bug", "naïve", "omega", "雪", "fix", "the", "a", "store"]
NOW = 2_000_000_000.0
OLD = 1000.0


def sentence(rng):
    return " ".join(rng.choice(WORDS) for _ in range(rng.randint(3, 14)))


def turn(store, bus, rng, sid, n, status):
    store.append_message(sid, Message("user", (Text(sentence(rng)),)))
    row = store.start_turn(sid)
    tid = row["id"]
    request = store.start_request(tid, sid, 1, model="p/m", effort="high")
    bus.publish("wire_request", {"request_id": request["id"], "model": "p/m",
                                 "body": {"messages": [{"role": "user", "content": sentence(rng) * 20}]}},
                session_id=sid, turn_id=tid)
    bus.publish("step_start", {"type": "step_start", "step": 1}, session_id=sid, turn_id=tid)
    call = ToolCall(f"call_{n}", "bash", '{"command": "ls"}')
    store.save_assistant_message(sid, Message("assistant", (Text(sentence(rng)), call)), turn_id=tid,
                                 request_id=request["id"])
    result = ToolResult(call.id, sentence(rng), is_error=n % 5 == 0)
    store.mark_tool_started(tid, sid, call)
    store.mark_tool_finished(tid, sid, call, result)
    store.save_tool_message(sid, Message("tool", (result,)), turn_id=tid)
    store.record_usage(request["id"], None, Usage(100 + n, 20, 30, 4))
    store.finish_request(request["id"], stop="end_turn", response_id="r", parts=[], reasoning_seconds=0.5)
    store.save_assistant_message(sid, Message("assistant", (Text(sentence(rng)),)), turn_id=tid)
    store.finish_turn(tid, status, steps=1)
    store.set_turn_recovery(tid, "done")
    return tid, request["id"]


def corpus(store, root):
    bus = Bus()
    bus.attach(store)
    rng = random.Random(1)
    project, _ = store.project_for_path(root, name="Differential")
    sessions = []
    for i in range(5):
        parent = sessions[0] if i == 1 else None
        session = store.create_session(project, title=f"Session {i} {sentence(rng)}", agent="build", model="p/m",
                                       parent=parent, snapshot={"origin": "created", "created": 5.0,
                                                                "system_prompt": "You are ```Nexus```."})
        sessions.append(session)
    turns = []
    for i, session in enumerate(sessions):
        for n in range(20):
            turns.append(turn(store, bus, rng, session.id, i * 100 + n, "failed" if n % 7 == 3 else "completed"))
        store.set_topic(session.id, f"topic {sentence(rng)}", store.last_message_seq(session.id))
    # Old times make retention act: the first turns of each session, and two idle sessions.
    db = store.db
    for index in range(len(turns)):
        if index % 20 < 12:
            db.execute("update turn set started = ?, finished = ? where id = ?",
                       (OLD + index, OLD + index, turns[index][0]))
    for session in sessions[3:]:
        db.execute("update session set updated = ? where id = ?", (OLD, session.id))
        # Compaction waits until every message has been announced.
        db.execute("update message set event_id = 1 where session_id = ?", (session.id,))
        db.execute("update event set time = ? where session_id = ?", (OLD, session.id))
    db.commit()
    first_turn, first_request = turns[0]
    message = db.execute("select id from message where session_id = ? order by seq", (sessions[0].id,)).fetchone()[0]
    event = db.execute("select id from event where type = 'wire_request' order by id").fetchone()[0]
    records = [["message", message], ["event", str(event)], ["turn", first_turn], ["request", first_request],
               ["tool", f"{first_turn}:call_0"]]
    return {"root": sessions[0].id, "records": records, "queries": QUERIES}


def report(store, ids):
    sid = ids["root"]
    exports = {}
    for format_ in ("json", "markdown"):
        with ExportView(store.path, sid, "tree") as view:
            exports[format_] = {"generated": view.boundary.generated, "text": "".join(stream(view, format_))}
    return {
        "search": {q: store.search(q) for q in ids["queries"]},
        "exports": exports,
        "inspect": {view: inspector_data.inspect(store, sid, view=view, now=NOW)
                    for view in inspector_data.VIEWS},
        "records": [inspector_data.record(store, sid, kind, ident) for kind, ident in ids["records"]],
    }


class Idle:
    def __init__(self, store):
        self.turns, self.questions = {}, {}
        self.store, self.bus = store, Bus()
        self.bus.attach(store)


def retain(store):
    settings = Settings(session_idle_seconds=100000, turn_age_seconds=100000, keep_turns_per_session=10,
                        wire_success_seconds=3600, wire_failure_seconds=1_000_000_000_000,
                        event_age_seconds=1_000_000_000_000)
    return Retention(Idle(store), settings).run_once()


def dump(path):
    """Every row retention can touch, with the times of the run itself left out."""
    db = sqlite3.connect(path)
    db.row_factory = sqlite3.Row

    def rows(sql):
        return [dict(row) for row in db.execute(sql)]

    events = rows("select id, session_id, type, data, payload_state, body_sha, turn_id, payload_bytes,"
                  " stored_bytes, expires from event order by id")
    for event in events:
        if event["type"] == "log.retention":
            event.update(data=None, payload_bytes=None, stored_bytes=None)
        elif event["payload_state"] == "expired":
            data = json.loads(event["data"])
            data.pop("expired_at")
            event.update(data=data, stored_bytes=None, expires=None)
        elif event["type"] == "session.compacted":
            data = json.loads(event["data"])
            data.pop("time", None)
            event.update(data=data, payload_bytes=None, stored_bytes=None)
    out = {"event": events}
    for name, sql in {
        "session": "select id, updated, archived from session order by id",
        "message": "select id, event_id from message order by id",
        "event_body": "select sha, refs, raw_bytes from event_body order by sha",
        "event_body_child": "select * from event_body_child order by 1, 2",
        "turn": "select id, status, recovery from turn order by id",
        "turn_request": "select id, status, partial from turn_request order by id",
        "turn_tool": "select turn_id, call_id, state, output from turn_tool order by turn_id, call_id",
        "session_compaction": "select session_id, first_id, last_id, removed from session_compaction order by 1",
        "log": "select floor, head_high from log",
    }.items():
        out[name] = rows(sql)
    db.close()
    return out


def main():
    command, path, *rest = sys.argv[1:]
    if command == "dump":
        (out,) = rest
        result = dump(path)
    else:
        store = Store(Path(path))
        if command == "corpus":
            root, out = rest
            result = corpus(store, root)
        elif command == "report":
            ids, out = rest
            result = report(store, json.loads(ids))
        else:
            (out,) = rest
            result = retain(store)
        store.close()
    Path(out).write_text(json.dumps(result), encoding="utf-8")


main()
