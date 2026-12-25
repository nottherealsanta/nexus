#!/usr/bin/env python3
"""The scratch Core of `nexus check-apps`: nexus-nsh/e2e/scripted_core.py with its own scripted model.

The prompt picks the reply. `hold <tag>` waits until <control>/release-<tag> exists, so the checks decide when a
turn moves on; <control>/disk-low makes the next disk reading a warning.
"""
import asyncio
import json
import os
import signal
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "nexus-nsh/e2e"))
sys.dont_write_bytecode = True  # leave the nexus-nsh checkout clean

import scripted_core
from nexus import diskspace
from nexus.llmhub.types import Done, PartDone, Text, TextDelta, ToolCall, Usage

CONTROL = Path(os.environ["CHECK_APPS_CONTROL"])
FLOW = "flowchart LR\n  P[Plan] --> Q[Build]\n  Q --> R{Check}\n  R -->|yes| S[Ship]\n  R -->|no| P"
REPLIES = {
    "diagram tagged": f"Tagged diagram:\n\n```mermaid\n{FLOW}\n```\n\nEnd of tagged.",
    "diagram untagged": f"Untagged diagram:\n\n```\n{FLOW}\n```\n\nEnd of untagged.",
    "show code": 'Code:\n\n```python\ndef greet(name):\n    # say hello\n    return "hello " + str(42) + name\n```\n\nEnd of code.',
}
interrupted: set[str] = set()
calls = 0


async def say(text):
    yield TextDelta(text)
    yield PartDone(Text(text))
    yield Usage(5000, 0, 40, 0)
    yield Done("end_turn")


async def call(name, **arguments):
    global calls
    calls += 1
    yield PartDone(ToolCall(f"check_{calls}", name, json.dumps(arguments)))
    yield Usage(5000, 0, 40, 0)
    yield Done("tool_calls")


async def stream(self, req):
    users = [i for i, message in enumerate(req.messages) if message.role == "user"]
    prompt = scripted_core.prompt_of(req).strip()
    step = sum(1 for m in req.messages[users[-1] + 1:] if m.role == "assistant") if users else 0
    if not req.tools:  # titles and other side requests
        async for event in say("Check session"):
            yield event
        return
    words = prompt.split()
    if words[:1] == ["hold"]:
        tag = "-".join(words[1:])
        if tag in interrupted:  # the same prompt again: Continue after an interrupt
            reply = say(f"continued {tag}")
        elif step:
            reply = say(f"released {tag}")
        else:
            yield TextDelta(f"holding {tag} ")
            try:
                while not (CONTROL / f"release-{tag}").exists():
                    await asyncio.sleep(0.1)
            except asyncio.CancelledError:
                interrupted.add(tag)
                raise
            yield PartDone(Text(f"holding {tag} "))
            reply = call("read", path="README.md")
    elif prompt.startswith("ask me") and not step:
        reply = call("ask", questions=[{"id": "way", "question": "Which way?", "options": [{"id": "l", "label": "Left"}]}])
    elif prompt.startswith("run checks") and step == 0:
        reply = call("write", path="checked.txt", content="checked\n")
    elif prompt.startswith("run checks") and step == 1:
        reply = call("bash", command="true smoke")
    else:
        reply = say(REPLIES.get(prompt, f"ack: {prompt}"))
    async for event in reply:
        yield event


def main() -> None:
    warning_bytes = diskspace.warning_bytes
    diskspace.warning_bytes = lambda: 1 << 62 if (CONTROL / "disk-low").exists() else warning_bytes()
    diskspace.CHECK_SECONDS = 1
    scripted_core.Scripted.stream = stream
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    scripted_core.main()


if __name__ == "__main__":
    main()
