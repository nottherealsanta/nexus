"""Run the tool call the user types, for live end-to-end checks without a model (`mock/tool_echo`).

Send `!<tool> <json input>`, for example `!browser_exec {"code": "new_tab('http://127.0.0.1:8765')"}`. The
scenario makes exactly that tool call, then answers with the tool's output. Any other message gets a short reply.
"""
from __future__ import annotations

import json

from ..dsl import Ctx, Scenario, Turn, call, calls, dyn, say


def _step(ctx: Ctx) -> Turn:
    last = ctx.messages[-1] if ctx.messages else None
    if last is not None and last.role != "user":
        results = ctx.last_results
        return say("\n".join(f"{r.name}{' (error)' if r.is_error else ''}: {r.text}" for r in results) or "done")
    text = ctx.last_user_text.strip()
    if not text.startswith("!"):
        return say("Send `!<tool> <json input>` to run a tool.")
    name, _, raw = text[1:].partition(" ")
    try:
        args = json.loads(raw) if raw.strip() else {}
    except json.JSONDecodeError as exc:
        return say(f"Bad JSON input: {exc}")
    if not isinstance(args, dict):
        return say("The input must be a JSON object.")
    return calls(call(name.strip(), **args))


SCENARIO = Scenario(
    name="tool_echo",
    summary="Runs the tool call typed as `!<tool> <json>`, for live end-to-end checks.",
    actors={"main": [dyn(_step)] * 2000},
)
