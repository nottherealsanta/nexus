"""Fixtures from codec.py, snapshot.py and questions.py. Run from nexus-core:
`uv run python crates/nx-types/tests/fixtures/generate.py`"""
import json
import tempfile
from pathlib import Path

from nexus import questions, snapshot
from nexus.codec import message_to_json, to_json
from nexus.jsonenc import dumps
from nexus.llmhub.types import (Done, Image, Media, Message, PartDone, Reasoning, ReasoningDelta, Text, TextDelta,
                                ToolArgsDelta, ToolCall, ToolCallStarted, ToolResult, Usage, WireEvent, WireRequest,
                                WireResponse)

raw = {"z": 1, "a": [1.5, 1e16, 12345678901234567890], "é": None}
messages = [
    Message("user", (Text("hi é\u2028"), Text("pasted", collapsed=True, label="chip"), Image("data:image/png;base64,AA"),
                     Image(name="s.png", artifact="art_1", mime="image/png"))),
    Message("assistant", (Reasoning("why", "codex", raw), Text("ok", "codex", {}),
                          ToolCall("c1", "read", '{"path": "a"}', "codex", raw))),
    Message("tool", (ToolResult("c1", "out"), ToolResult("c2", "bad", True, (Media("art_2", "image/png", "x", "data:"),),
                                                         raw, "--- a"))),
]
events = [WireRequest("POST", "u", {}, {"a": 1}), WireResponse(200, {}), WireEvent("n", [1.5]), TextDelta("t"),
          ReasoningDelta("r"), ToolCallStarted("i", "n"), ToolArgsDelta("i", "d"), PartDone(messages[1].parts[0]),
          Usage(1, 2, 3, 4), Done("tool_calls", "x")]


def instructions(data):
    with tempfile.TemporaryDirectory() as folder:
        folder = Path(folder).resolve()
        (folder / ".git").mkdir()
        if data is not None:
            (folder / "AGENTS.md").write_bytes(data)
        record = snapshot.read_instruction_file(folder)
        prompt = snapshot.compose_prompt("agent", record, notice="note").replace(str(folder), "DIR")
    if data is not None and len(data) > 1000:  # one repeated byte: keep the fixture small
        return {"fill": [data[0], len(data)], "prompt": prompt}
    return {"bytes": None if data is None else list(data), "prompt": prompt}


def asked(args, answers):
    try:
        asked_ = questions.normalize_request(args)
        result = questions.result_text(asked_, questions.validate_answers(asked_, answers))
    except questions.QuestionError as exc:
        result = f"error: {exc}"
    return {"args": args, "answers": answers, "result": result}


one = {"questions": [{"id": "db", "question": "Which é?", "options": [{"id": "pg", "label": "Pg", "preview": ""},
                                                                    {"id": "l", "label": "Lite"}]},
                     {"id": "why", "question": "Why?"}]}
good = [{"question_id": "why", "text": "because 😀"}, {"question_id": "db", "selected": ["pg"], "text": "  "}]
cases = [asked(one, good), asked(one, good[:1]), asked(one, [good[0], good[0]]), asked(one, [{"question_id": "it's"}]),
         asked(one, [{"question_id": "db", "selected": ["pg", "l"]}]), asked(one, [{"question_id": "db", "selected": ["no"]}]),
         asked({"questions": []}, []), asked({"questions": [{"id": "-x", "question": "q"}]}, []),
         asked({"questions": [{"id": "a"}]}, []), asked({"questions": [{"id": "a", "question": " "}], "x": 1}, []),
         asked({"questions": [{"id": "a", "question": "q", "multiple": True}]}, [])]

data = {
    "messages": [dumps(message_to_json(m)).decode() for m in messages],
    "events": [dumps(to_json(e)).decode() for e in events],
    "instructions": [instructions(d) for d in (None, b"rules\n", b"a\xff", b"a\xc3", b"\xc3(", b"x" * 262145)],
    "questions": cases,
}
Path(__file__).with_name("codec.json").write_text(json.dumps(data) + "\n")
