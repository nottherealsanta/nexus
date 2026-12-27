"""The Python half of the interchange test: `create <db> <out>`, `read <db> <ids> <out>`, `schema <db> <out>`."""

import base64
import json
import sqlite3
import sys
from pathlib import Path

from nexus.inputs import Inputs
from nexus.llmhub.types import Image, Message, Text, ToolCall, ToolResult, Usage
from nexus.store import Store

PNG = "data:image/png;base64," + base64.b64encode(b"\x89PNG\r\n\x1a\nnot-a-picture").decode()


def request_body(count):
    items = [{"role": "user", "content": f"item {n} naïve 雪 " + "x" * 3000} for n in range(count)]
    return {"model": "m", "messages": items, "image": PNG, "temperature": 1.0, "top": 1}


def views(store, ids):
    sid = ids["session"]
    return {
        "snapshot": store.state_snapshot(session_id=sid, message_limit=200),
        "events": store.events(sid),
        "page": store.messages_page(sid),
        "search": store.search("needle"),
        "turns": store.turns_for_session(sid),
        "requests": store.requests_for_turn(ids["turn"]),
        "tools": store.tools_for_turn(ids["turn"]),
        "inputs": Inputs(store).list(sid),
        "preference": store.preference("theme"),
    }


def create(store, root):
    inputs = Inputs(store)
    project, _ = store.project_for_path(root, name="Interop")
    session = store.create_session(project, title="needle title", agent="build", model="p/m",
                                   snapshot={"system": "prompt " * 500, "tools": []})
    store.set_preference("theme", "dark")
    store.append_message(session.id, Message("user", (Text("find the needle"), Image(data_url=PNG))))
    turn = store.start_turn(session.id, data={"agent": "build"})
    request = store.start_request(turn["id"], session.id, 1, model="p/m", effort="high")
    events = [("turn.started", {"turn_id": turn["id"]}),
              ("wire_request", {"request_id": request["id"], "body": request_body(40)}),
              ("wire_response", {"request_id": request["id"], "body": {"text": "y" * 20000}})]
    for seq, (kind, data) in enumerate(events):
        store.append_event({"session_id": session.id, "seq": seq, "time": 1000.0 + seq, "type": kind,
                            "data": data, "turn_id": turn["id"]})
    call = ToolCall("call_1", "bash", '{"command": "ls"}')
    store.save_assistant_message(session.id, Message("assistant", (Text("looking"), call)), turn_id=turn["id"],
                                 request_id=request["id"])
    result = ToolResult("call_1", "out " * 4000)
    store.mark_tool_started(turn["id"], session.id, call)
    store.mark_tool_finished(turn["id"], session.id, call, result)
    store.save_tool_message(session.id, Message("tool", (result,)), turn_id=turn["id"])
    store.record_usage(request["id"], None, Usage(10, 2, 3, 1))
    store.finish_request(request["id"], stop="end_turn", response_id="r1",
                         parts=[{"type": "text", "text": "needle found"}], reasoning_seconds=1.5)
    inputs.add(session.id, "queue", [{"type": "text", "text": "next"}])
    return {"session": session.id, "turn": turn["id"], "project": project.id}


# Where the two encoders differ: exponents, signed zero, the 64-bit edges and beyond them.
NUMBERS = [1e-6, 1.5e-7, 1e16, -0.0, 1.0, 1e22, 1e300, 5e-324, 0.1, 2**63, -(2**63), 2**64 - 1]
BIG = [2**64, -(2**63) - 1, 2**100, 1e-6, 1e16]


def numbers(store, root):
    project, _ = store.project_for_path(root)
    session = store.create_session(project, title="numbers", agent="build")
    seq = 0
    for values in (NUMBERS, BIG):
        items = [{"role": "user", "content": values} for _ in range(40)]
        for kind, data in (("wire_request", {"temperature": values, "messages": items}),
                           ("wire_response", {"usage": values}), ("note", {"values": values})):
            seq += 1
            store.append_event({"session_id": session.id, "seq": seq, "time": 1.0, "type": kind, "data": data})
        store.append_message(session.id, Message("user", (Text("n", raw={"values": values}),)))
    return {"session": session.id}


def schema(path):
    db = sqlite3.connect(path)
    rows = db.execute("select type, name, tbl_name, sql from sqlite_master order by type, name").fetchall()
    version = db.execute("pragma user_version").fetchone()[0]
    db.close()
    return {"version": version, "objects": [list(row) for row in rows]}


def main():
    command, path, *rest = sys.argv[1:]
    store = Store(Path(path))
    assert store.backup is None, store.backup
    if command == "create":
        root, out = rest
        ids = create(store, root)
        result = {"ids": ids, "views": views(store, ids)}
    elif command == "numbers":
        root, out = rest
        result = numbers(store, root)
    elif command == "read":
        ids, out = rest
        result = {"views": views(store, json.loads(ids))}
    else:
        (out,) = rest
        Inputs(store)
        store.close()
        result = schema(path)
    Path(out).write_text(json.dumps(result), encoding="utf-8")
    store.close()


main()
