"""Add one successful single-file edit turn to the seeded scratch session for the 06 screenshots.
Run with the scratch Core stopped: NEXUS10_HOME=<root>/home python seed_edit.py <session id>"""
import json
import sys

from nexus.llmhub.types import Message, Text, ToolCall, ToolResult, Usage
from nexus.store import Store

st = Store()
sid = sys.argv[1]
diff = "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -19,7 +19,7 @@\n struct Config {\n     name: String,\n-    retries: u32,\n+    retries: u8,\n }\n"
messages = [
    Message("user", (Text("Also make the retry count smaller."),)),
    Message("assistant", (
        Text("Tightening the retry count to a single byte."),
        ToolCall("call_edit", "edit", json.dumps({"path": "src/main.rs", "old_string": "retries: u32,", "new_string": "retries: u8,"})),
    )),
    Message("tool", (ToolResult("call_edit", "edited src/main.rs (line 21 → 1 line)", False, diff=diff),)),
    Message("assistant", (Text("Done: `Config::retries` is now `u8`."),)),
]
turn = st.start_turn(sid)
step = 0
for m in messages:
    if m.role == "user":
        st.append_message(sid, m)
    elif m.role == "assistant":
        step += 1
        request = st.start_request(turn["id"], sid, step, model="codex/gpt-6.1-terra", effort="medium")
        attempt = f"{request['id']}:1"
        st.start_attempt(turn["id"], sid, request["id"], attempt, 1)
        st.mark_attempt_started(attempt)
        st.record_usage(request["id"], attempt, Usage(52_000, 45_000, 820, 0))
        calls = [p for p in m.parts if isinstance(p, ToolCall)]
        st.finish_attempt(attempt, "completed")
        st.finish_request(request["id"], stop="tool_calls" if calls else "end_turn", response_id=None,
                          parts=[], reasoning_seconds=None)
        st.save_assistant_message(sid, m, turn_id=turn["id"], request_id=request["id"])
        for call in calls:
            st.mark_tool_started(turn["id"], sid, call)
    else:
        calls = {row["call_id"]: ToolCall(row["call_id"], row["name"], row["arguments"]) for row in st.tools_for_turn(turn["id"])}
        for result in m.parts:
            st.mark_tool_finished(turn["id"], sid, calls[result.call_id], result)
        st.save_tool_message(sid, m, turn_id=turn["id"])
st.mark_turn_ended(turn["id"], "end_turn", step)
st.finish_turn(turn["id"], "completed", steps=step)
st.set_turn_recovery(turn["id"], "none")
print("seeded edit turn", turn["id"])
