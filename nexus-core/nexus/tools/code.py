"""The code task-tool spec; the daemon binds execution to its kernel registry."""
from typing import Any

from ..llmhub.types import ToolSpec
from .base import Tool, ToolContext, ToolError

SPEC = ToolSpec(
    name="code",
    description=(
        "Run restricted Python in a persistent Monty sandbox, not full CPython. Variables survive cells; each session has a private default kernel. "
        "Prefer this for multi-step inspection, independent tool batches, and filtering large results before returning evidence. Use direct calls for single simple operations. "
        "Tools are already bound: use await tool_name(keyword=value), never import functions. Results are strings except inside code you can use p = await bash(command='git status --short', capture=True); print(p['exit_code'], p['output'][:500]). "
        "This dict has raw combined output; while p['remaining'], use p = await bash_output(job_id=p['job_id'], offset=p['next_offset'], capture=True); check p['dropped']. "
        "import asyncio and asyncio.gather allow concurrent calls. Available modules include asyncio, base64, binascii, collections, copy, dataclasses, datetime, functools, itertools, json, math, os, pathlib, random, re, sys, time, typing and unicodedata (some APIs are restricted). glob, tomllib, subprocess, sqlite3 and pprint modules are unavailable. "
        "No filesystem or network access except through these tools; write and edit work if available. "
        "Control tools, session, message_session, browser_exec and code are unavailable inside. "
        "Example: import asyncio; results = await asyncio.gather(grep(pattern='TODO', path='src'), read(path='tests')); print(results[0]). "
        "Inspect current affected text before editing: retained-but-unprinted results have not been inspected by the model. "
        "Print conclusions, not data; print only the relevant excerpts or summary, not every result. A failed tool call awaited directly raises RuntimeError. "
        "In asyncio.gather, uncaught tool errors become strings prefixed [error]; the result summarizes failures. "
        "gather does not accept keyword arguments. "
        "If a cell stops anyway, the completed calls' outputs are in last_outputs[N]; read them there, do not re-run. "
        "Printed stdout over 10,000 characters is clipped (head and tail); the full text is kept as outputs[\"code:In[n]\"] (aliases outputs[\"code:last\"] and last_stdout) when it fits the retention budget. Large bash output is kept as outputs[\"bash:<call id>\"] (alias outputs[\"bash:last\"]); filter or slice these in outputs instead of re-running. glob returns a newline-separated string. "
        "Start long jobs with bash(background=true) outside a cell, rather than polling in a cell. "
        "Images cannot be viewed inside a cell; call read directly for those. "
        "Omit kernel_id for your private kernel. A sub agent you wait on may share yours (give it your kernel_id, or set `share_kernel` on `session`); "
        "keep its variables under one name it is told, e.g. scout_results. Never share with a background sub agent. Forks cannot borrow."
        "\n\nawait lsp(action=..., path=..., symbol=...) asks a language server about code. Actions: symbols (path outline, or query), definition, references, implementations, hover, diagnostics. It returns a dict with status, items, total and note. Prefer it over grep for definitions, callers and types; if status is unavailable, use grep."
    ),
    parameters={"type": "object", "properties": {
        "code": {"type": "string"}, "kernel_id": {"type": "string"},
        "timeout_s": {"type": "number", "description": "Whole-cell timeout in seconds (default 300, maximum 600)"},
    }, "required": ["code"]},
)


async def unbound(args: dict[str, Any], ctx: ToolContext) -> str:
    raise ToolError("code requires a daemon kernel registry")


TOOL = Tool(SPEC, unbound)
