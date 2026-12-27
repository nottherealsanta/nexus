"""`bash`, plus the companion tools for background jobs.

A foreground command runs in the workspace with a 120-second default and
600-second maximum timeout. Cancelling the call (an interrupted turn, or a code cell's
timeout) kills the command's process group.

`background: true` is bound by the runtime to its job registry: it starts the
command and returns a job id at once. `bash_output` reads a job's status and
output; `bash_kill` stops one.
"""
from __future__ import annotations

import asyncio
import math
import os
import re
import signal
import tempfile
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

from .. import cargo_env
from ..llmhub.types import ToolSpec
from .base import MAX_OUTPUT_CHARS, Tool, ToolContext, ToolError, ToolOutput, clip
from .output_filter import filter_build_output

JOB_ID_HINT = "Use bash_output(job_id=…) to read it; a notice arrives when it finishes."
DEFAULT_FOREGROUND_TIMEOUT = 120.0
MAX_FOREGROUND_TIMEOUT = 600.0
BASH_OUTPUT_CHARS = 12_000  # bash's own cap; other tools keep MAX_OUTPUT_CHARS


def _kill(proc: asyncio.subprocess.Process) -> None:
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass  # it exited between the timeout/cancel and the signal (macOS: EPERM until it is reaped)


def timeout_value(value: Any, *, foreground: bool = False) -> float | None:
    """Foreground work is bounded; background jobs may run until stopped."""
    if value is None:
        return DEFAULT_FOREGROUND_TIMEOUT if foreground else None
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value) or value <= 0:
        raise ToolError("timeout must be a number of seconds greater than 0")
    if foreground and value > MAX_FOREGROUND_TIMEOUT:
        raise ToolError(f"foreground timeout must be at most {MAX_FOREGROUND_TIMEOUT:g}s; use background=true for longer work")
    return float(value)


def seconds(args: dict[str, Any], key: str) -> Any:
    if key in args and "timeout_s" in args:
        raise ToolError(f"use only one of {key} and timeout_s")
    return args.get(key, args.get("timeout_s"))


def _capture(args: dict[str, Any], ctx: ToolContext) -> bool:
    capture = args.get("capture", False)
    if not isinstance(capture, bool) or (capture and ctx.model_visible):
        raise ToolError("capture=True is only available inside code")
    return capture


_PROGRESS = re.compile(r"^ *(?:Compiling|Downloaded|Checking|Fresh) [\w-]+ v\d+\.\d+\.\d+[\w.+-]*(?: \([^\n]*\))?\n", re.MULTILINE)


def _collapse(text: str) -> str:
    remaining, count = _PROGRESS.subn("", text)
    return f"[{count} cargo progress lines collapsed]\n{remaining}" if count >= 3 else text


def _facts(code: int | None, status: str, hidden: str, job_id: str | None) -> dict[str, Any]:
    return {"status": status, "exit_code": code if code is not None and code >= 0 else None,
            "signal": -code if code is not None and code < 0 else None, "warning": hidden, "job_id": job_id}


async def run(args: dict[str, Any], ctx: ToolContext, *, archive: Callable[..., Any] | None = None,
              check: Callable[..., Any] | None = None) -> str:
    command = args.get("command")
    if not isinstance(command, str) or not command.strip():
        raise ToolError("command must be a non-empty string")
    background = args.get("background", False)
    if not isinstance(background, bool):
        raise ToolError("background must be a boolean")
    if background:
        raise ToolError("background bash requires the daemon's job registry")
    capture = _capture(args, ctx)
    timeout = timeout_value(seconds(args, "timeout"), foreground=True)
    start = time.time()
    timed_out = False
    hidden = pipestatus = ""
    pending = await check(command, ctx.workspace, ctx.call_id) if check else None
    fd, status_file = tempfile.mkstemp(prefix="nexus-pipestatus-")
    os.close(fd)
    try:
        proc = await asyncio.create_subprocess_exec(
            # Same line as the command, so bash's "line N" in error messages is unchanged.
            "/bin/bash", "-c", PIPESTATUS_TRAP + command,
            cwd=ctx.workspace, stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.STDOUT,
            start_new_session=True,
            env={**os.environ, **cargo_env.extra_env(ctx.workspace), "NEXUS_PIPESTATUS_FILE": status_file},
        )
        try:
            drain = asyncio.create_task(proc.communicate())
            out, _ = await asyncio.wait_for(asyncio.shield(drain), timeout=timeout)
            status = f"exit code {proc.returncode}"
        except TimeoutError:
            _kill(proc)
            timed_out = True
            out, _ = await drain
            status = f"killed after {timeout:g}s timeout"
        except asyncio.CancelledError:
            # A cancelled call must stop its command too; otherwise it keeps changing the workspace.
            _kill(proc)
            raise
        text = out.decode("utf-8", "replace")
        pipestatus = await asyncio.to_thread(Path(status_file).read_text, encoding="utf-8", errors="replace")
        if proc.returncode == 0:
            hidden = hidden_failures(pipestatus, text)
            status += hidden
    except BaseException:
        if pending:
            pending.abort()
        raise
    finally:
        os.unlink(status_file)
    if pending:
        await pending.finish(proc.returncode, timed_out=timed_out, hidden=hidden, pipestatus=pipestatus)
    prefix = f"[cwd: {ctx.workspace}]\n" if ctx.cwd_changed else ""
    shown = text if capture or not archive or not re.search(r"\bcargo\b", command) else _collapse(text)
    filtered = None
    if not capture:
        # Test/build filter: runs after cargo progress folding and before the clip.
        filtered = filter_build_output(command, shown)
        if filtered is not None:
            shown = filtered
    body = prefix + (f"[{status}]\n{shown}" if shown else f"[{status}, no output]")
    cut = not capture and len(body) > BASH_OUTPUT_CHARS
    changed = shown != text or cut
    job = None
    if archive and (changed or len(text if capture else body) > MAX_OUTPUT_CHARS):
        job = archive(command=command, started=start, text=text, code=proc.returncode, timed_out=timed_out, hidden=hidden)
    facts = _facts(proc.returncode, "timeout" if timed_out else "done", hidden, job.id if job else None)
    if capture:
        end = min(len(text), MAX_OUTPUT_CHARS)
        kept = job.size if job else end
        facts.update(capture=True, next_offset=end, remaining=kept - end, dropped=len(text) - kept)
        return ToolOutput(text[:end], shell=facts)
    if changed:
        ref = None
        if ctx.model_visible and ctx.store_output is not None and ctx.call_id:
            ref = await ctx.store_output(f"bash:{ctx.call_id}", text)
        verb = "filtered" if filtered is not None else "clipped"
        shown_chars = min(len(body), BASH_OUTPUT_CHARS)
        dropped = f"; retained prefix, {job.dropped:,} characters dropped" if job and job.dropped else ""
        note = f"[{verb} {len(text):,} → {shown_chars:,} chars"
        if ref:
            note += f"; full output in code as {ref.expr}"
            if job:
                note += f" (also bash_output job={job.id} offset=0{dropped})"
        elif job:
            note += f'; full output: bash_output(job_id="{job.id}", offset=0{dropped})'
        body = clip(body, BASH_OUTPUT_CHARS) + "\n" + note + "]"
    elif job:
        body = clip(body) + f'\n[full output: bash_output(job_id="{job.id}", offset=0)]'
    else:
        body = clip(body)
    return ToolOutput(body, shell=facts)


# Records the exit codes of the command's last pipeline, so `cmd 2>&1 | tail` cannot report a failing
# `cmd` as plain "exit code 0" (280 such test-failure outputs in one week of sessions, 2026-11).
PIPESTATUS_TRAP = "trap 'printf \"%s\" \"${PIPESTATUS[*]}\" > \"$NEXUS_PIPESTATUS_FILE\" 2>/dev/null' EXIT; "
_NOT_FOUND = re.compile(r"^/bin/bash: (?:line \d+: )?([^\s:]+): command not found$", re.MULTILINE)


def hidden_failures(pipestatus: str, output: str) -> str:
    """A note for a successful exit that hides a failure: a failing earlier stage of the last
    pipeline, or a command bash could not find anywhere in the list. 141 (SIGPIPE, from a reader
    such as `head` closing early) is normal and not reported."""
    notes = []
    codes = pipestatus.split()
    if len(codes) > 1 and any(code not in ("0", "141") for code in codes[:-1]):
        notes.append(f"pipeline exit codes {' '.join(codes)}")
    missing = list(dict.fromkeys(_NOT_FOUND.findall(output)))
    if missing:
        notes.append("command not found: " + ", ".join(missing[:5]))
    return "".join(f" · {note}" for note in notes)


async def unbound_output(args: dict[str, Any], ctx: ToolContext) -> str:
    raise ToolError("bash_output requires the daemon's job registry")


async def unbound_kill(args: dict[str, Any], ctx: ToolContext) -> str:
    raise ToolError("bash_kill requires the daemon's job registry")


def started(job: Any) -> str:
    return (f"started background job {job.id} (pid {job.process.pid}) in {job.directory}\n{JOB_ID_HINT}")


def _page(args: dict[str, Any]) -> tuple[int, int]:
    offset = args.get("offset", 0)
    limit = args.get("limit", 30_000)
    if isinstance(offset, bool) or not isinstance(offset, int) or offset < 0:
        raise ToolError("offset must be an integer of 0 or more")
    if isinstance(limit, bool) or not isinstance(limit, int) or not 1 <= limit <= 30_000:
        raise ToolError("limit must be an integer from 1 to 30000")
    return offset, limit


async def read_job(job: Any, args: dict[str, Any], ctx: ToolContext, *, reader: str | None,
                   steering: bool = False) -> str:
    capture = _capture(args, ctx)
    seconds_to_wait = seconds(args, "wait")
    if seconds_to_wait is None:
        seconds_to_wait = 0
    if (isinstance(seconds_to_wait, bool) or not isinstance(seconds_to_wait, (int, float))
            or not 0 <= seconds_to_wait <= 600):
        raise ToolError("wait must be from 0 to 600 seconds")
    offset, limit = _page({"offset": job.cursors.get(reader, 0), **args})
    if not steering:
        await job.wait(offset, seconds_to_wait)
    # Concurrent reads using the same cursor must not consume the same page twice.
    if "offset" not in args and reader:
        offset = job.cursors.get(reader, 0)
    result = report(job, {"offset": offset, "limit": limit}, capture=capture)
    if reader:
        job.cursors[reader] = result.shell["next_offset"]
        if ctx.model_visible and not capture:
            end = result.shell["next_offset"]
            job.note_shown(reader, min(offset, end), end)
    return result


def report(job: Any, args: dict[str, Any], *, capture: bool = False) -> ToolOutput:
    offset, limit = _page(args)
    output = job.output
    offset = min(offset, len(output))
    part = output[offset:offset + limit]
    end = offset + len(part)
    facts = _facts(job.exit_code, job.status, job.hidden, job.id)
    facts.update(next_offset=end, remaining=len(output) - end, dropped=job.dropped, error=job.error)
    if capture:
        facts["capture"] = True
        return ToolOutput(part, shell=facts)
    status = job.status
    header = f"job {job.id} · {status}"
    if job.exit_code is not None:
        header += f" · exit code {job.exit_code}{job.hidden}"
    if job.timeout is not None:
        header += f" · timeout {job.timeout:g}s"
    header += f" · {job.json()['duration_s']:.1f}s · {len(output)} chars"
    if job.dropped:
        header += f" · {job.dropped} chars dropped (output limit reached)"
    lines = [header, f"command: {clip(job.command, 500)}", f"directory: {job.directory}"]
    if job.error:
        lines.append(f"error: {job.error}")
    if not part:
        lines.append("(no new output)" if output else "(no output yet)" if status == "running" else "(no output)")
        return ToolOutput("\n".join(lines), shell=facts)
    if offset or len(part) < len(output):
        part = f"[showing {offset}–{offset + len(part)} of {len(output)} characters]\n{part}"
        remaining = len(output) - (offset + limit)
        if remaining > 0:
            part += f"\n[… {remaining} more characters; call bash_output with offset={offset + limit} …]"
    lines.append(part)
    return ToolOutput("\n".join(lines), shell=facts)


def killed(job: Any) -> str:
    if job.status == "running":  # the process was signalled, but its reader has not finished yet
        return f"stopping job {job.id} (pid {job.process.pid}); its status will become 'killed'"
    text = (f"job {job.id} · {job.status}"
            + (f" · exit code {job.exit_code}{job.hidden}" if job.exit_code is not None else "")
            + f"\ncommand: {clip(job.command, 500)}")
    return ToolOutput(text, shell=_facts(job.exit_code, job.status, job.hidden, job.id))


TOOL = Tool(
    ToolSpec(
        name="bash",
        description=(
            "Run a bash command. Every call starts fresh in the workspace directory (a `cd` does not carry over "
            "to the next call), so never `cd` to the workspace itself; `cd sub && …` is fine. stdout and "
            "stderr are combined; commands have no stdin. "
            "If an earlier stage of a pipeline fails (`cmd | tail`), the status line says so. "
            "Do not wrap commands in `timeout` (missing on macOS); use the timeout parameter. "
            "Use it for git, tests, linters and builds, and for anything the other tools cannot do. "
            "Read files with `read` (offset, limit) and search with `grep`/`glob` (`grep` with `context` also shows the lines around each match), not `cat`/`head`/`tail`/`sed -n`. "
            "Start git review with `git diff --stat`, then diff only the files you need; do not re-diff unchanged work. "
            "Run tests and builds with quiet flags; their output is filtered to the decisive lines and the full text is "
            "kept in `outputs[\"bash:<call id>\"]` (alias `outputs[\"bash:last\"]`) in `code` — search it there instead of "
            "re-running. If you can launch sub agents, give long test or build runs whose output you only need "
            "summarized to a `quick` sub agent. "
            "Never change a file from the shell (`sed -i`, redirects, heredocs, python scripts that rewrite it); "
            "use `edit`, `patch` or `write`. A script is acceptable only for a mechanical change across many files "
            "or an encoding transform those tools cannot express. Foreground timeout defaults to 120 seconds, maximum 600. "
            "Use background=true for servers or longer work; it returns a job id immediately. "
            "Read it with bash_output and stop it with bash_kill. Do not wait with long sleep commands."
        ),
        parameters={
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "timeout": {"type": "number", "description": "Seconds; foreground default 120, maximum 600. Background jobs have no default timeout."},
                "background": {"type": "boolean", "description": "Return a job id at once instead of waiting."},
            },
            "required": ["command"],
        },
    ),
    run,
)

OUTPUT_TOOL = Tool(
    ToolSpec(
        name="bash_output",
        description=(
            "Read a bash job or retained foreground log. Wait for output or completion with wait; you are notified when background jobs finish. "
            "Use offset and limit (at most 30000 characters) to page through long output."
        ),
        parameters={
            "type": "object",
            "properties": {
                "job_id": {"type": "string"},
                "wait": {"type": "number", "minimum": 0, "maximum": 600, "description": "Wait up to this many seconds."},
                "offset": {"type": "integer", "description": "Start character (default: continue last read; 0 replays)."},
                "limit": {"type": "integer", "description": "Characters to return (default and maximum 30000)."},
            },
            "required": ["job_id"],
        },
    ),
    unbound_output,
)

KILL_TOOL = Tool(
    ToolSpec(
        name="bash_kill",
        description="Stop a background bash job started with background=true.",
        parameters={"type": "object", "properties": {"job_id": {"type": "string"}}, "required": ["job_id"]},
    ),
    unbound_kill,
)
