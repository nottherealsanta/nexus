"""Regenerate `recovery.json`: unfinished states written by the real Python store, and what Python's recovery
makes of them. From `nexus-core`: `uv run python crates/nx-runtime/tests/fixtures/generate_recovery.py`."""
import json
import os
import sqlite3
import sys
import tempfile
from pathlib import Path

root = Path(tempfile.mkdtemp())
os.environ["NEXUS10_HOME"] = str(root / "home")
sys.path.insert(0, "tests")

from conftest import remembering  # noqa: E402

from nexus.bus import Bus  # noqa: E402
from nexus.llmhub.types import Message, Text, ToolCall  # noqa: E402
from nexus.recovery import Recovery  # noqa: E402
from nexus.runtime import Runtime  # noqa: E402
from nexus.store import Store  # noqa: E402
from test_recovery import Crash  # noqa: E402


def tables(path):
    db = sqlite3.connect(path)
    virtual = [n for n, sql in db.execute("select name, sql from sqlite_master where type = 'table'")
               if sql and sql.lower().startswith("create virtual")]
    out = {}
    for (name,) in db.execute("select name from sqlite_master where type = 'table' order by rootpage"):
        if name.startswith("sqlite_") or any(name == v or name.startswith(v + "_") for v in virtual):
            continue
        cursor = db.execute(f"select * from {name} order by rowid" if name != "meta" else "select * from meta")
        columns = [c[0] for c in cursor.description]
        rows = [[v.decode() if isinstance(v, bytes) else v for v in row] for row in cursor]
        if rows:
            out[name] = {"columns": columns, "rows": rows}
    db.close()
    return out


def call(name, ident="call_1", args='{"command": "make"}'):
    return ToolCall(ident, name, args)


def tool(crash, calls, started=()):
    s = crash.session()
    t = crash.turn(s)
    r = crash.request(t)
    crash.assistant(s, t, calls, request=r)
    crash.store.finish_request(r["id"], stop="tool_calls", response_id=None, parts=[])
    for c in started:
        crash.store.mark_tool_started(t["id"], s.id, c)
    return s, t


def before_first_event(c):
    s = c.session()
    c.turn(s)


def mid_stream(c):
    s = c.session()
    t = c.turn(s)
    c.publish_message(s, c.store.append_message(s.id, Message("user", (Text("go"),))))
    r = c.request(t)
    c.store.save_partial(r["id"], {"parts": [{"type": "text", "text": "half", "done": False},
                                              {"type": "tool_call", "id": "x", "name": "bash", "done": False}],
                                   "counts": {"text_delta": {"chars": 4}}})


def during_tool(c):
    calls = [call("bash"), call("read", "call_2"), call("code", "call_3")]
    s, _ = tool(c, calls, started=[calls[0], calls[2]])
    c.event(s, "bash.started", {"id": "job_1", "session_id": s.id, "command": "sleep 100"})


def waiting_approval(c):
    one = call("bash")
    s, _ = tool(c, [one], started=[one])
    c.event(s, "permission.asked", {"id": "per_1", "session_id": s.id, "tool": "bash", "call_id": one.id,
                                    "args": {"command": "make"}, "grant": "bash: make"})


def waiting_question(c):
    one = call("ask", args="{}")
    s, _ = tool(c, [one], started=[one])
    c.event(s, "question.asked", {"id": "qst_1", "session_id": s.id, "call_id": one.id, "questions": [], "created": 1.0})


def unsaved_response(c):
    s = c.session()
    t = c.turn(s)
    r = c.request(t)
    c.store.finish_request(r["id"], stop="end_turn", response_id=None,
                           parts=[{"type": "text", "text": "done", "origin": None, "raw": None}])


def during_handoff(c):
    for reason in ("manual", "auto"):
        s = c.session(title=reason)
        c.store.start_handoff(f"hnd_{reason}", s.id, reason, 100.0)


def child_report(c):
    parent = c.session()
    c.turn(parent)
    child = c.session(parent=parent, title="child")
    c.turn(child)
    c.store.set_report_pending(child.id, parent.id)


def legacy(c):
    s = c.session()
    c.publish_message(s, c.store.append_message(s.id, Message("assistant", (call("bash"),))))


SCENARIOS = [before_first_event, mid_stream, during_tool, waiting_approval, waiting_question, unsaved_response,
             during_handoff, child_report, legacy]
out = {}
for scenario in SCENARIOS:
    folder = root / scenario.__name__
    (folder / "work").mkdir(parents=True)
    path = folder / "nexus.db"
    crash = Crash(path, folder / "work")
    scenario(crash)
    crash.close()
    before = tables(path)
    runtime = Runtime(remembering(Store(path), "scripted/m"), Bus())
    if scenario is child_report:
        Recovery(runtime).run()
    else:
        runtime.recover()
    runtime.store.close()
    out[scenario.__name__] = {"before": before, "after": tables(path)}
text = json.dumps(out, ensure_ascii=False).replace(str(root), "/tmp/nx-recovery")
Path(__file__).with_name("recovery.json").write_text(text + "\n")
