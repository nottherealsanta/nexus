"""Command line for Nexus Core.

Local commands (no daemon): `login`, `logout`, `status`, `models`, `serve`,
`daemon start|stop|restart|status`.

`manager` is a typed chat with the Manager (docs/manager.md): it holds the call like a client,
prints the Manager's sentences and cards, and answers navigation requests as a client with no screen.

Daemon clients (they start the daemon if it is not running and talk to it over
`/api/*`): `project`, `session`, `workspace`, `run`, `chat`. They render the daemon's event
stream. `session` can archive/unarchive a whole tree, filter lists by archive
state and export a session or tree as Markdown or JSON. Every tool call is shown
with each argument labelled, every result with
its size, and any clipping is announced. `--wire` also prints the exact
request (credentials redacted) and every server-sent event from the provider;
`--wire-file` appends the same as JSONL. In chat, `/context` prints the request
body the next turn would send, `/model provider/model` and `/agent name` switch
the session's model and agent.
"""
from __future__ import annotations

import argparse
import codecs
import contextlib
import io
import json
import os
import re
import select
import signal
import sys
import tempfile
import threading
import time
import webbrowser
from pathlib import Path
from typing import Any, TextIO

from . import daemon
from .migrate import MigrationError
from .paths import HomeNotMigrated


class _LazyAsyncio:
    """`asyncio`, imported on first use: ~14 ms the commands that never run a loop (`--help`, `config`) skip."""

    def __getattr__(self, name: str) -> Any:
        import asyncio as real

        return getattr(real, name)


asyncio = _LazyAsyncio()

# httpx, the client and the provider registry cost ~40 ms to import; main() binds these globals only for the
# commands that use them (`_load_net`, `_load_hub`), so `--help`, `daemon`, `db` and friends skip them.


def _load_net() -> None:
    global httpx, Client, ApiError
    if "Client" not in globals():
        import httpx as _httpx

        from .client import ApiError as _ApiError
        from .client import Client as _Client
        httpx, Client, ApiError = _httpx, _Client, _ApiError


def _load_hub() -> None:
    global catalog, accounts, hub, sign_in_for, SIGN_INS, AuthError, CredentialError, connected, PROVIDERS
    if "PROVIDERS" not in globals():
        from .llmhub import accounts as _accounts
        from .llmhub import catalog as _catalog
        from .llmhub import hub as _hub
        from .llmhub.auth import SIGN_INS as _sign_ins
        from .llmhub.auth import AuthError as _auth_error
        from .llmhub.auth import CredentialError as _credential_error
        from .llmhub.auth import sign_in_for as _sign_in_for
        from .llmhub.hub import connected as _connected
        from .llmhub.providers import PROVIDERS as _providers
        catalog, SIGN_INS, AuthError, CredentialError = _catalog, _sign_ins, _auth_error, _credential_error
        connected, PROVIDERS = _connected, _providers
        accounts, hub, sign_in_for = _accounts, _hub, _sign_in_for


def _provider_ids() -> list[str]:
    """Every provider, each followed by its extra accounts."""
    _load_hub()
    return [pid for base in PROVIDERS for pid in (base, *(a.id for a in hub.extras(base)))]


def _choice_ids() -> list[str]:
    """For argparse, which runs before errors are handled: a home not migrated yet lists no accounts."""
    from .paths import HomeNotMigrated

    try:
        return _provider_ids()
    except HomeNotMigrated:
        return list(PROVIDERS)


class _ProviderChoices:
    """argparse `choices` that import the provider registry only when a value is checked or listed."""

    def __iter__(self):
        return iter(_choice_ids())

    def __contains__(self, value: object) -> bool:
        _load_hub()
        return value in PROVIDERS or value in _choice_ids()

    def __len__(self) -> int:
        return len(_choice_ids())


def __getattr__(name: str) -> Any:
    if name in ("httpx", "Client", "ApiError"):
        _load_net()
    elif name in ("catalog", "accounts", "hub", "sign_in_for", "SIGN_INS", "AuthError", "CredentialError", "connected", "PROVIDERS"):
        _load_hub()
    else:
        raise AttributeError(name)
    return globals()[name]


def _expected_errors() -> tuple[type[BaseException], ...]:
    _load_net()
    _load_hub()
    return (AuthError, CredentialError, ApiError, HomeNotMigrated, MigrationError, ValueError, TypeError, OSError)

DISPLAY_RESULT_LINES = 40
WIRE_TYPES = {"wire_request", "wire_response", "wire_event"}

DIM, BOLD, CYAN, GREEN, YELLOW, RED, RESET = "\033[2m", "\033[1m", "\033[36m", "\033[32m", "\033[33m", "\033[31m", "\033[0m"


# -- rendering the daemon's event stream -------------------------------------


class Renderer:
    def __init__(self, *, wire: bool, wire_file: TextIO | None, out: TextIO = sys.stdout) -> None:
        self.wire = wire
        self.wire_file = wire_file
        self.out = out
        self.mode = ""  # "", "text" or "reasoning": what is streaming right now

    def _print(self, text: str = "", end: str = "\n") -> None:
        self.out.write(text + end)
        self.out.flush()

    def _break(self) -> None:
        if self.mode:
            self._print(RESET)
            self.mode = ""

    def event(self, event: dict[str, Any]) -> None:
        kind, data = event["type"], event.get("data") or {}
        if kind in WIRE_TYPES and self.wire_file is not None:
            self.wire_file.write(json.dumps(data) + "\n")
            self.wire_file.flush()
        if kind == "wire_request":
            if self.wire:
                self._break()
                self._print(f"{CYAN}→ {data['method']} {data['url']}{RESET}")
                for key, value in data["headers"].items():
                    self._print(f"{CYAN}  {key}: {value}{RESET}")
                self._print(f"{CYAN}{json.dumps(data['body'], indent=2)}{RESET}")
        elif kind == "wire_response":
            if self.wire:
                self._print(f"{CYAN}← HTTP {data['status']}{RESET}")
        elif kind == "wire_event":
            if self.wire:
                self._break()
                self._print(f"{CYAN}← {data['name']} {json.dumps(data['data'], separators=(',', ':'))}{RESET}")
        elif kind == "reasoning_delta":
            if self.wire:
                return
            if self.mode != "reasoning":
                self._break()
                self._print(f"{DIM}thinking: ", end="")
                self.mode = "reasoning"
            self._print(data["text"], end="")
        elif kind == "text_delta":
            if self.wire:
                return
            if self.mode != "text":
                self._break()
                self.mode = "text"
            self._print(data["text"], end="")
        elif kind == "usage":
            self._break()
            self._print(
                f"{DIM}tokens  in {data['input_tokens']} (cached {data['cached_input_tokens']})"
                f" · out {data['output_tokens']} (reasoning {data['reasoning_tokens']}){RESET}"
            )
        elif kind == "done":
            if data["stop"] not in ("end_turn", "tool_calls"):
                self._print(f"{YELLOW}stopped: {data['stop']} {data.get('detail') or ''}{RESET}")
        elif kind == "step_start":
            if data["step"] > 1:
                self._print(f"{DIM}— step {data['step']} —{RESET}")
        elif kind == "tool_start":
            self._break()
            call = data["call"]
            self._print(f"{BOLD}▸ {call['name']}{RESET} {DIM}{call['id']}{RESET}")
            if data["args"] is None:
                self._print(f"  {RED}invalid JSON arguments:{RESET} {call['arguments']}")
            for key, value in (data["args"] or {}).items():
                lines = (value if isinstance(value, str) else json.dumps(value)).split("\n")
                self._print(f"  {DIM}{key}:{RESET} {lines[0]}")
                for line in lines[1:]:
                    self._print(f"    {line}")
        elif kind == "tool_end":
            result = data["result"]
            lines = result["output"].split("\n")
            label = f"{RED}error{RESET}" if result["is_error"] else "result"
            self._print(f"  ↳ {label} {DIM}({len(lines)} lines, {len(result['output'])} chars){RESET}")
            for line in lines[:DISPLAY_RESULT_LINES]:
                self._print(f"    {DIM}{line}{RESET}")
            if len(lines) > DISPLAY_RESULT_LINES:
                self._print(f"    {YELLOW}[display clipped: {len(lines) - DISPLAY_RESULT_LINES} more lines sent to the model]{RESET}")
        elif kind == "turn_end":
            self._break()
            if data["stop"] == "max_steps":
                self._print(f"{YELLOW}stopped after {data['steps']} steps (limit){RESET}")
        elif kind == "session.status" and data.get("status") == "busy" and data.get("origin") == "continuation":
            self._break()
            predecessor = (data.get("continuation") or {}).get("predecessor") or {}
            if predecessor.get("turn_id"):
                where = f"turn {predecessor['turn_id']}"
                if predecessor.get("request_id"):
                    where += f" · request {predecessor['request_id']}"
                if predecessor.get("status"):
                    where += f" · {predecessor['status']}"
                self._print(f"{CYAN}⌁ manual continuation of {where}{RESET}")
            else:
                self._print(f"{CYAN}⌁ manual continuation; no durable preceding turn to link{RESET}")
            reconciled = data.get("reconciled") or {}
            if reconciled.get("calls"):
                self._print(
                    f"{YELLOW}  reconciled {len(reconciled['calls'])} unresolved tool call(s) before sending{RESET}")
        elif kind == "session.error":
            self._break()
            self._print(f"{RED}{data['message']}{RESET}")
            if data.get("body"):
                self._print(f"{DIM}{data['body']}{RESET}")
        elif kind == "retry_scheduled":
            self._break()
            status = f" · HTTP {data['status']}" if data.get("status") is not None else ""
            self._print(f"{YELLOW}provider retry {data['next_attempt']}/{data['max_attempts']} "
                        f"in {data['delay']:.1f}s{status}: {data['reason'][:200]}{RESET}")
        elif kind == "retry_started":
            self._break()
            self._print(f"{CYAN}provider retry {data['attempt']} starting{RESET}")
        elif kind == "retry_exhausted":
            self._break()
            self._print(f"{RED}provider retries exhausted after {data['attempts']} attempt(s): "
                        f"{data['reason'][:200]}{RESET}")
        elif kind == "question.replied":
            self._break()
            if data.get("outcome") == "answered":
                self._print(f"{DIM}question answered{RESET}")
            else:
                self._print(f"{YELLOW}question cancelled: {data.get('reason') or 'no answer'}{RESET}")
        elif kind == "session.workspace_tools":
            self._break()
            self._print(f"{CYAN}⌂ workspace control tools activated{RESET}")
        elif kind == "session.message_tool":
            self._break()
            self._print(f"{CYAN}✉ message_session exposed{RESET}")
        elif kind == "session.directory_changed":
            self._break()
            branch = f" · branch {data['branch']}" if data.get("branch") else ""
            self._print(f"{CYAN}⌂ directory {data['from']} → {data['to']}{branch}{RESET}")
        elif kind in ("worktree.created", "worktree.deleted"):
            self._break()
            verb = "created" if kind == "worktree.created" else "deleted"
            branch = f" on branch {data['branch']}" if data.get("branch") else ""
            self._print(f"{CYAN}⌂ worktree {verb} {data['path']}{branch} (session directory unchanged){RESET}")
        elif kind == "bus.overflow":
            self._break()
            after = data.get("dropped_after")
            where = f" after event {after}" if after is not None else ""
            self._print(f"{RED}event stream overflowed{where}; reconnect from the last applied cursor to catch up{RESET}")


# -- daemon client flows -----------------------------------------------------


async def _open_session(client: Client, args: argparse.Namespace) -> dict[str, Any]:
    if args.session:
        session = await client.call("GET", f"/api/session/{args.session}")
        if session["archived"]:
            root = session
            while root.get("parent_id"):
                root = await client.call("GET", f"/api/session/{root['parent_id']}")
            raise ValueError(
                f"session {args.session} is archived; unarchive its root tree first: "
                f"nexus session unarchive {root['id']}")
    else:
        project = await client.call("POST", "/api/project", {"path": str(Path(args.workspace).resolve())})
        existing = (await client.call("GET", "/api/session", project=project["id"], archived="exclude")
                    if getattr(args, "cont", False) else [])
        session = existing[0] if existing else await client.call(
            "POST", "/api/session", {"project": project["id"], "model": args.model, "effort": args.effort, "agent": args.agent})
    if args.agent and session["agent"] != args.agent:
        session = await client.call("POST", f"/api/session/{session['id']}/agent", {"agent": args.agent})
    if args.model and session["model"] != args.model:
        session = await client.call("POST", f"/api/session/{session['id']}/model", {"model": args.model})
    if args.effort is not None and session["effort"] != (args.effort or None):
        session = await client.call("PATCH", f"/api/session/{session['id']}", {"effort": args.effort})
    if args.yes and session["permission"] != "allow":
        session = await client.call("PATCH", f"/api/session/{session['id']}", {"permission": "allow"})
    if args.disable is not None:
        disabled = sorted({t.strip() for t in args.disable.split(",") if t.strip()})
        if disabled != session["disabled_tools"]:
            session = await client.call("PATCH", f"/api/session/{session['id']}", {"disabled_tools": disabled})
    return session


async def _stream_turn(client: Client, session_id: str, renderer: Renderer, start, *, label: str) -> None:
    """Subscribe, start one turn, then render its tree until every session is idle.

    The subscription is established before `start()` so the busy status, early
    deltas and a tool call that runs immediately cannot be missed. A network
    failure while posting is reported as ambiguous and is never retried here.
    Ctrl-C interrupts the turn (and its children) and abandons a question prompt
    without submitting an answer.
    """
    _load_net()
    loop = asyncio.get_running_loop()
    answering = threading.Event()
    input_readers: dict[str, threading.Event] = {}
    input_queue: asyncio.Queue[tuple[str, str, dict[str, Any], threading.Event]] = asyncio.Queue()

    async def answer_requests() -> None:
        # Keep consuming SSE while one stdin reader serves queued questions.
        while True:
            kind, sid, request, cancelled = await input_queue.get()
            if not cancelled.is_set():
                if kind == "question":
                    await _question(client, sid, request, renderer, cancelled)
                else:
                    await _ask(client, sid, request, renderer, cancelled)

    input_task = asyncio.create_task(answer_requests())

    def interrupt() -> None:
        answering.set()
        for cancelled in input_readers.values():
            cancelled.set()
        asyncio.ensure_future(client.call("POST", f"/api/session/{session_id}/interrupt"))

    loop.add_signal_handler(signal.SIGINT, interrupt)
    busy: set[str] = set()
    labels: dict[str, str] = {}
    current = session_id
    try:
        stream = client.watch(session_id) if hasattr(client, "watch") else client.events(session_id)
        async with contextlib.aclosing(stream) as events:
            await anext(events)  # server.connected: subscribed before the turn starts
            try:
                started = await start()
            except httpx.HTTPError as exc:
                raise ValueError(
                    f"{label} request failed ({type(exc).__name__}); it may or may not have started. It was "
                    "not resubmitted as a new action; check the session or inspector before retrying."
                ) from exc
            busy.add(session_id)
            target_turn = started.get("turn_id") if isinstance(started, dict) else None
            root_started = False
            async for event in events:
                if event["type"] == "client.resync":
                    snapshot = event["data"]["snapshot"]
                    members = {session_id}
                    sessions = snapshot.get("sessions", [])
                    while True:
                        descendants = {row["id"] for row in sessions if row.get("parent_id") in members}
                        if descendants <= members:
                            break
                        members |= descendants
                    busy = {row["session_id"] for row in snapshot.get("running", []) if row["session_id"] in members}
                    approvals = [item for item in snapshot.get("approvals", []) if item["session_id"] in members]
                    questions = [item for item in snapshot.get("questions", []) if item["session_id"] in members]
                    root_started = True  # the snapshot supersedes the missed busy event
                    pending = {item["id"] for item in approvals + questions}
                    for wait_id, cancelled in list(input_readers.items()):
                        if wait_id not in pending:  # cancelled while the stream was away
                            cancelled.set()
                            input_readers.pop(wait_id, None)
                    for approve in approvals:
                        if approve["id"] not in input_readers:
                            cancelled = threading.Event()
                            if answering.is_set():
                                cancelled.set()
                            input_readers[approve["id"]] = cancelled
                            input_queue.put_nowait(("permission", approve["session_id"], approve, cancelled))
                    for question in questions:
                        if question["id"] not in input_readers:
                            cancelled = threading.Event()
                            if answering.is_set():
                                cancelled.set()
                            input_readers[question["id"]] = cancelled
                            input_queue.put_nowait(("question", question["session_id"], question, cancelled))
                    renderer._break()
                    print(f"{YELLOW}event stream resynced ({event['data'].get('reason')}); "
                          f"rebuilt state at event {snapshot['watermark']['head']}{RESET}")
                    if not busy:
                        renderer._break()
                        return
                    continue
                sid = event.get("session_id") or session_id
                if sid == session_id and event["type"] == "session.status" and not root_started:
                    if event["data"]["status"] == "busy" and (
                            target_turn is None or event["data"].get("turn_id") == target_turn):
                        root_started = True
                    else:
                        continue  # a previous turn may finish between subscription and the POST
                if event["type"] == "session.created" and event["data"]["parent_id"]:
                    labels[sid] = f"child {sid} · agent {event['data']['agent']} · {event['data']['model']}"
                if sid != current and event["type"] not in ("session.status", "session.created", "session.updated"):
                    renderer._break()
                    header = labels.get(sid, sid) if sid != session_id else "back to the parent session"
                    print(f"{CYAN}── {header} ──{RESET}")
                    current = sid
                if event["type"] in ("permission.asked", "question.asked"):
                    cancelled = threading.Event()
                    if answering.is_set():
                        cancelled.set()
                    input_readers[event["data"]["id"]] = cancelled
                    input_queue.put_nowait(("question" if event["type"] == "question.asked" else "permission",
                                            sid, event["data"], cancelled))
                    continue
                if event["type"] in ("question.replied", "permission.replied"):
                    cancelled = input_readers.pop(event["data"]["id"], None)
                    if cancelled is not None:
                        cancelled.set()
                if event["type"] == "session.notified":
                    renderer._break()
                    print(f"{CYAN}↩ child {event['data']['from']} finished; its answer goes to the parent{RESET}")
                    continue
                renderer.event(event)
                if event["type"] == "session.status":
                    (busy.add if event["data"]["status"] == "busy" else busy.discard)(sid)
                    if not busy:
                        renderer._break()
                        return
    finally:
        for cancelled in input_readers.values():
            cancelled.set()
        input_task.cancel()
        with contextlib.suppress(asyncio.CancelledError):
            await input_task
        loop.remove_signal_handler(signal.SIGINT)


async def _send(client: Client, session_id: str, text: str, renderer: Renderer) -> None:
    """Prompt, then render the events of this session and its children."""
    _load_net()
    key = Client.new_idempotency_key()
    await _stream_turn(
        client, session_id, renderer, label="prompt",
        start=lambda: client.call("POST", f"/api/session/{session_id}/prompt", {"text": text},
                                  idempotency_key=key),
    )


async def _continue(client: Client, session_id: str, renderer: Renderer) -> None:
    """Continue from the stored context; the daemon adds no user message."""
    _load_net()
    key = Client.new_idempotency_key()
    await _stream_turn(
        client, session_id, renderer, label="continuation",
        start=lambda: client.call("POST", f"/api/session/{session_id}/continue", {},
                                  idempotency_key=key),
    )


async def _read_answer(prompt: str, cancelled: threading.Event) -> str | None:
    """Cancellable stdin read without a background thread that can steal later input."""
    sys.stdout.write(prompt)
    sys.stdout.flush()
    if isinstance(sys.stdin, io.StringIO):
        line = sys.stdin.readline() if not cancelled.is_set() else ""
        return line.rstrip("\r\n") if line else None
    try:
        fd = sys.stdin.fileno()
        pending = bytearray()
        while not cancelled.is_set():
            ready, _, _ = select.select([fd], [], [], 0)
            if not ready:
                await asyncio.sleep(0.02)
                continue
            chunk = os.read(fd, 1)
            if not chunk or chunk == b"\n":
                if not chunk and not pending:
                    return None
                return pending.decode(sys.stdin.encoding or "utf-8", "replace").rstrip("\r")
            pending.extend(chunk)
        return None
    except (OSError, TypeError, ValueError):
        return None


def _option_tokens(line: str, question: dict[str, Any]) -> list[str] | None:
    """The option ids named by `line` (numbers or ids), or None when it is not a selection."""
    options = question["options"]
    by_number = {str(i + 1): option["id"] for i, option in enumerate(options)}
    by_id = {option["id"]: option["id"] for option in options}
    tokens = [token for token in re.split(r"[,\s]+", line) if token]
    chosen: list[str] = []
    for token in tokens:
        option_id = by_number.get(token) or by_id.get(token)
        if option_id is None:
            return None
        if option_id not in chosen:
            chosen.append(option_id)
    return chosen


async def _question(client: Client, session_id: str, request: dict[str, Any], renderer: Renderer,
                    cancelled: threading.Event) -> None:
    """Show one `question.asked` request and submit the answers through Core."""
    _load_net()
    renderer._break()
    renderer._print(f"{BOLD}? The agent asks{RESET} {DIM}{request['id']} · call {request.get('call_id') or '-'}{RESET}")
    answers: list[dict[str, Any]] = []
    for question in request["questions"]:
        options = question["options"]
        how_many = "one or more" if question["multiple"] else "one"
        free = " or leave blank for free text" if question["allow_free_text"] else ""
        while True:
            renderer._print(f"{BOLD}  {question['question']}{RESET}")
            for i, option in enumerate(options, 1):
                renderer._print(f"    {i}. {option['label']} {DIM}(id {option['id']}){RESET}")
                if option.get("preview"):
                    for line in str(option["preview"]).split("\n"):
                        renderer._print(f"       {DIM}{line}{RESET}")
            selected: list[str] = []
            text: str | None = None
            if options:
                prompt = f"  select {how_many} (numbers or ids, comma-separated){free} > "
                line = await _read_answer(prompt, cancelled)
                if line is None:
                    if not cancelled.is_set():
                        await _abandon_question(client, session_id, renderer)
                    return
                line = line.strip()
                if line:
                    selected = _option_tokens(line, question) or []
                    if not selected:
                        if question["allow_free_text"]:
                            text = line
                        else:
                            renderer._print(f"{RED}  choose an option or its id{RESET}")
                            continue
                    elif not question["multiple"] and len(selected) > 1:
                        renderer._print(f"{RED}  this question is single-select{RESET}")
                        continue
                elif not question["allow_free_text"]:
                    renderer._print(f"{RED}  an option is required{RESET}")
                    continue
            if question["allow_free_text"]:
                note = await _read_answer("  text (optional) > " if options else "  answer > ", cancelled)
                if note is None:
                    if not cancelled.is_set():
                        await _abandon_question(client, session_id, renderer)
                    return
                if note.strip():
                    text = note.strip()
            if not selected and not text:
                renderer._print(f"{RED}  an answer is required{RESET}")
                continue
            answers.append({"question_id": question["id"], "selected": selected, "text": text})
            break
    if cancelled.is_set():
        return
    try:
        await client.call("POST", f"/api/session/{session_id}/question/{request['id']}", {"answers": answers})
    except ApiError as exc:
        renderer._print(f"{RED}answer rejected: {exc}{RESET}")
        if exc.status == 400:  # the CLI could not produce an acceptable answer; do not leave the ask pending
            await _abandon_question(client, session_id, renderer)


async def _abandon_question(client: Client, session_id: str, renderer: Renderer) -> None:
    renderer._print(f"{YELLOW}no answer submitted; interrupting the turn{RESET}")
    await client.call("POST", f"/api/session/{session_id}/interrupt")


async def _ask(client: Client, session_id: str, request: dict[str, Any], renderer: Renderer,
               cancelled: threading.Event) -> None:
    _load_net()
    renderer._break()
    answer = await _read_answer(f"  {YELLOW}allow {request['tool']}? [y/N] {RESET}", cancelled)
    if cancelled.is_set():
        return
    if answer is None:
        await _abandon_question(client, session_id, renderer)
        return
    reply = "allow" if answer.strip().lower() in ("y", "yes") else "deny"
    try:
        await client.call("POST", f"/api/session/{session_id}/permission/{request['id']}", {"reply": reply})
    except ApiError as exc:
        renderer._print(f"{RED}approval rejected: {exc}{RESET}")


async def _run(args: argparse.Namespace, renderer: Renderer) -> None:
    _load_net()
    client = Client.connect()
    try:
        session = await _open_session(client, args)
        await _send(client, session["id"], args.prompt, renderer)
        print(f"{DIM}session {session['id']}{RESET}")
    finally:
        await client.close()


async def _chat_line(client: Client, session: dict[str, Any], text: str,
                     renderer: Renderer) -> tuple[dict[str, Any], bool]:
    """Handle one chat line. Returns (session, keep_going)."""
    if text in ("/exit", "/quit"):
        return session, False
    if text == "/continue":
        await _continue(client, session["id"], renderer)
        return session, True
    if text == "/context":
        print(json.dumps(await client.call("GET", f"/api/session/{session['id']}/context"), indent=2))
        return session, True
    if text.startswith("/model"):
        ref = text.removeprefix("/model").strip()
        if ref:
            session = await client.call("POST", f"/api/session/{session['id']}/model",
                                        {"model": "" if ref == "default" else ref})
        print(f"{DIM}{_describe(session)}  (/model default returns to the agent's own model){RESET}")
        return session, True
    if text == "/tools":
        off = ", ".join(session["disabled_tools"]) or "none"
        print(f"{DIM}tools: {', '.join(session['tools']) or 'none'} · switched off: {off}{RESET}")
        return session, True
    if text.startswith("/agent"):
        name = text.removeprefix("/agent").strip()
        if name:
            session = await client.call("POST", f"/api/session/{session['id']}/agent", {"agent": name})
        else:
            await _agent_list(client, session["directory"], child=bool(session.get("parent_id")))
        print(f"{DIM}{_describe(session)}{RESET}")
        return session, True
    await _send(client, session["id"], text, renderer)
    return session, True


async def _chat(args: argparse.Namespace, renderer: Renderer) -> None:
    _load_net()
    client = Client.connect()
    try:
        session = await _open_session(client, args)
        print(f"{DIM}nexus · {_describe(session)} · {session['directory']} · session {session['id']}  "
              f"(/continue, /context, /tools, /agent, /model, /exit){RESET}")
        for message in await client.call("GET", f"/api/session/{session['id']}/message"):
            text = "".join(p.get("text", "") for p in message["parts"] if p["type"] == "text")
            if text and message["role"] in ("user", "assistant"):
                print(f"{DIM}{'›' if message['role'] == 'user' else ' '} {text[:200]}{RESET}")
        while True:
            try:
                line = await _read_answer(f"{BOLD}› {RESET}", threading.Event())
                if line is None:
                    return
                text = line.strip()
            except (EOFError, KeyboardInterrupt):
                print()
                return
            if not text:
                continue
            try:
                session, keep_going = await _chat_line(client, session, text, renderer)
            except (ApiError, ValueError) as exc:
                print(f"{RED}{exc}{RESET}")
                continue
            if not keep_going:
                return
    finally:
        await client.close()


def render_card(card: dict[str, Any]) -> list[str]:
    """A card as plain text lines, for the CLI and for reading a scripted run."""
    kind = card.get("type")
    title = f" - {card['title']}" if card.get("title") else ""
    lines = [f"[{kind} card{title}]"]

    def row(item: dict[str, Any]) -> str:
        why = f" ({item['why']})" if item.get("why") else ""
        return f"  {item['n']}. {item['handle']} - {item['title']} [{item['project']}, {item['state']}]{why}"

    if kind == "board":
        for name, rows in card["columns"].items():
            lines.append(f" {name.replace('_', ' ')}: {len(rows) or 'none'}" + (f" (+{card['more'][name]} more)" if card["more"][name] else ""))
            lines.extend(row(item) for item in rows)
    elif kind == "sessions":
        lines.extend(row(item) for item in card["rows"])
        if card["more"]:
            lines.append(f"  +{card['more']} more")
    elif kind == "approval":
        lines.append(f"  {card['handle']} wants to {card['summary']}" + (" (clipped)" if card["clipped"] else ""))
        lines.extend("    " + part for part in card["detail"].splitlines())
    elif kind == "question":
        lines.append(f"  {card['handle']} asks: {card['question']}")
        lines.extend(f"    - {option}" for option in card["options"])
    elif kind == "diagram":
        lines.extend("    " + part for part in card["source"].splitlines())
    elif kind in ("excerpt", "note"):
        lines.append(f"  from {card['handle']}:" if kind == "excerpt" else "  note:")
        lines.extend("    " + part for part in card["markdown"].splitlines())
        if card["clipped"]:
            lines.append("    [clipped]")
    return lines


async def _manager(args: argparse.Namespace) -> None:
    _load_net()
    client = Client.connect()
    try:
        if args.action == "episodes":
            for episode in await client.call("GET", "/api/manager/episode"):
                follows = f" (continues {episode['continued_from']})" if episode["continued_from"] else ""
                print(f"{episode['id']}  {time.strftime('%Y-%m-%d %H:%M', time.localtime(episode['updated']))}  "
                      f"{episode['model']}{follows}")
            return
        if args.action == "audit":
            for item in reversed(await client.call("GET", "/api/manager/audit", limit=args.limit)):
                mark = f"{GREEN}ok{RESET}" if item["ok"] else f"{RED}refused{RESET}"
                print(f"{time.strftime('%H:%M:%S', time.localtime(item['time']))} {mark} {item['tool']} "
                      f"{item['target'] or ''}  heard: {item['heard']!r}  {item['result']}")
            return
        status = await client.call("GET", "/api/manager")
        if not status["enabled"]:
            raise ValueError("the Manager is off; set `enabled = true` under [manager] in the config "
                             "(Settings, Manager), then run this again")
        events = client.events()
        connected_event = await anext(events)
        stream_id = connected_event["stream_id"]
        started = await client.call("POST", "/api/manager/start", {"stream_id": stream_id, "client_id": "cli"})
        call_id = started["call_id"]
        idle = asyncio.Event()
        idle.set()
        busy = {"turn": False}

        async def watch() -> None:
            async for event in events:
                data = event.get("data") or {}
                if data.get("call_id") != call_id:
                    continue
                kind = event["type"]
                if kind == "manager.speech":
                    print(f"{CYAN}{data['text']}{RESET}")
                elif kind == "manager.card" and data.get("card"):
                    print(DIM + "\n".join(render_card(data["card"])) + RESET)
                elif kind == "manager.caption" and data["role"] == "manager":
                    print(f"{RED}{data['text']}{RESET}")
                elif kind == "manager.navigate":
                    print(f"{DIM}(the Manager asked to open {data.get('session') or data.get('project') or 'a view'}; "
                          f"the CLI has no screen){RESET}")
                    await client.call("POST", "/api/manager/navigate/result", {
                        "stream_id": stream_id, "request_id": data["request_id"], "ok": False,
                        "reason": "the CLI has no screen to move"})
                elif kind == "manager.state":
                    if data["error"]:
                        print(f"{RED}{data['error']['message']} {data['error']['fix']}{RESET}")
                    if not data["active"]:
                        return
                    busy["turn"] = data["phase"] != "idle"
                    if data["phase"] == "idle":
                        idle.set()
                    else:
                        idle.clear()

        watcher = asyncio.ensure_future(watch())
        print(f"{DIM}nexus manager · {status['model']} · typed chat (/cancel, /exit){RESET}")

        async def say(text: str) -> None:
            idle.clear()
            await client.call("POST", "/api/manager/say", {"stream_id": stream_id, "text": text, "source": "typed"})
            await asyncio.sleep(0.2)
            await idle.wait()

        try:
            if args.text:
                await say(args.text)
                return
            while not watcher.done():
                try:
                    line = await _read_answer(f"{BOLD}› {RESET}", threading.Event())
                except (EOFError, KeyboardInterrupt):
                    print()
                    return
                if line is None or line.strip() in ("/exit", "/quit"):
                    return
                if not line.strip():
                    continue
                if line.strip() == "/cancel":
                    print(await client.call("POST", "/api/manager/cancel", {"stream_id": stream_id}))
                    continue
                try:
                    await say(line.strip())
                except ApiError as exc:
                    print(f"{RED}{exc}{RESET}")
        finally:
            with contextlib.suppress(ApiError, httpx.HTTPError):
                await client.call("POST", "/api/manager/stop", {"stream_id": stream_id})
            watcher.cancel()
            await asyncio.gather(watcher, return_exceptions=True)
    finally:
        await client.close()


def _describe(session: dict[str, Any]) -> str:
    effort = f" effort {session['effort']} ({session['effort_source']})" if session["effort"] else ""
    off = f" · off: {','.join(session['disabled_tools'])}" if session["disabled_tools"] else ""
    model = f"{session['model']} ({session['model_source']})" if session["model"] else "no model: choose one with --model or /model provider/model"
    return f"agent {session['agent']} · {model}{effort}{off}"


async def _agent_list(client: Client, directory: str, *, child: bool | None = None) -> None:
    found = await client.call("GET", "/api/agent", directory=directory)
    for a in found["agents"]:
        if child is not None and a["mode"] not in ("all", "subagent" if child else "primary"):
            continue
        prefs = " ".join(f"{k}={a[k]}" for k in ("model", "effort", "steps") if a[k])
        tools = ",".join(a["tools"]) if a["tools"] is not None else "all"
        print(f"{BOLD}{a['name']:<12}{RESET} {DIM}{a['source']:<8} tools {tools:<16} {prefs}{RESET}\n  {a['description']}")
    for problem in found["problems"]:
        print(f"{RED}{problem['path']}: {problem['error']}{RESET}")


async def _agent(args: argparse.Namespace) -> None:
    _load_net()
    client = Client.connect()
    try:
        directory = str(Path(args.workspace).resolve())
        if args.name:
            a = await client.call("GET", f"/api/agent/{args.name}", directory=directory)
            print(f"{BOLD}{a['name']}{RESET} {DIM}{a['source']} · {a['path']}{RESET}\n{a['description']}\n")
            print(f"{DIM}model {a['model'] or '-'} · effort {a['effort'] or '-'} · steps {a['steps'] or 'default'} · "
                  f"tools {', '.join(a['tools']) if a['tools'] is not None else 'all'}{RESET}\n")
            print(a["prompt"])
        else:
            await _agent_list(client, directory)
    finally:
        await client.close()


def _agents_reinit() -> None:
    """Reset to the built-in agents: move global files in <home>/agents that shadow a built-in into a backup.

    Built-ins are never copied into the home; a global file is only for an agent the user chose to customize.
    Agents with no built-in of the same name are left alone.
    """
    from . import agent_overrides
    from .paths import home

    target = home() / "agents"
    names, backup = agent_overrides.reinit()
    if not names:
        print(f"no global copies of built-in agents in {target}; the built-ins are in use")
        return
    print(f"removed {len(names)} global copies of built-in agents ({', '.join(names)}); moved to {backup}")


async def _project(args: argparse.Namespace) -> None:
    _load_net()
    client = Client.connect()
    try:
        if args.action == "open":
            project = await client.call("POST", "/api/project", {"path": str(Path(args.path or ".").resolve())})
            print(f"{project['id']}  {project['name']}  {project['path']}")
        else:
            for project in await client.call("GET", "/api/project"):
                print(f"{project['id']}  {project['name']:<24} {project['path']}")
    finally:
        await client.close()


def _mcp_headers(items: list[str]) -> dict[str, str]:
    """`--header "Name: value"` or `Name=value`; a value may be `${env:VAR}` so no secret is written down."""
    headers: dict[str, str] = {}
    for item in items:
        sep = ":" if ":" in item and (item.find(":") < item.find("=") or "=" not in item) else "="
        name, found, value = item.partition(sep)
        if not found or not name.strip():
            raise ValueError(f"header {item!r} must look like 'Name: value'")
        headers[name.strip()] = value.strip()
    return headers


def _mcp_row_line(row: dict[str, Any]) -> str:
    where = row.get("url") or (f"{row.get('command', '')} ({row.get('arg_count', 0)} args)" if row.get("transport") == "stdio" else "")
    auth = f"  auth: {row['auth']}" if row.get("auth") else ""
    state = row["state"] + (f" ({row['error']})" if row.get("error") and row["state"] in ("failed", "invalid") else "")
    return f"{row['server']:<24} {state:<12} {row.get('transport', ''):<6} {where}{auth}"


async def _mcp(args: argparse.Namespace) -> None:
    """Manage MCP servers through the daemon, so a running Core sees the change at once and holds the sign-in."""
    _load_net()
    client = Client.connect()
    try:
        project = None
        if args.project:
            project = (await client.call("POST", "/api/project", {"path": str(Path(args.workspace).resolve())}))["id"]
        base = f"/api/project/{project}/mcp" if project else "/api/mcp"
        scope = "project" if project else "global"
        if args.action == "list":
            data = await client.call("GET", base)
            for row in data["servers"]:
                print(_mcp_row_line(row))
            if not data["servers"]:
                print(f"No {scope} MCP servers. Add one with `nexus mcp add <name> <url>`.")
        elif args.action == "add":
            if not args.name or not args.url:
                raise ValueError("usage: nexus mcp add <name> <url> [--header 'Name: value'] [--project]")
            entry: dict[str, Any] = {"url": args.url}
            if args.transport:
                entry["transport"] = args.transport
            headers = _mcp_headers(args.header)
            if headers:
                entry["headers"] = headers
            if args.no_oauth:
                entry["oauth"] = False
            elif args.client_id or args.scope:
                entry["oauth"] = {k: v for k, v in (("client_id", args.client_id), ("client_secret", args.client_secret),
                                                    ("scope", args.scope)) if v}
            if project and any("${" not in v for v in headers.values()):
                print(f"{YELLOW}Project servers are written to a file that may be committed. "
                      f"Use ${{env:NAME}} for secrets in --header.{RESET}", file=sys.stderr)
            row = await client.call("POST", base, {"name": args.name, "entry": entry})
            print(f"Added {scope} server {args.name} ({row['state']}).")
            if row.get("oauth") and not headers:
                print(f"If it asks you to sign in, run `nexus mcp login {args.name}{' --project' if project else ''}`.")
        elif args.action == "remove":
            if not args.name:
                raise ValueError("usage: nexus mcp remove <name> [--project]")
            await client.call("DELETE", f"{base}/{args.name}")
            print(f"Removed {scope} server {args.name}.")
        elif args.action == "restart":
            if not args.name:
                raise ValueError("usage: nexus mcp restart <name> [--project]")
            print(_mcp_row_line(await client.call("POST", f"{base}/{args.name}/restart")))
        elif args.action == "logout":
            if not args.name:
                raise ValueError("usage: nexus mcp logout <name> [--project]")
            await client.call("DELETE", f"{base}/{args.name}/login")
            print(f"Signed out of {args.name}.")
        elif args.action == "login":
            if not args.name:
                raise ValueError("usage: nexus mcp login <name> [--project]")
            state = await client.call("POST", f"{base}/{args.name}/login")
            opened = False
            for _ in range(600):
                if state.get("verification_uri") and not opened:
                    opened = True
                    print(f"Open this link to sign in to {args.name}:\n  {state['verification_uri']}")
                    if not args.no_open:
                        webbrowser.open(state["verification_uri"])
                if state["status"] != "pending":
                    break
                await asyncio.sleep(0.5)
                state = await client.call("GET", f"{base}/{args.name}/login")
            if state["status"] != "signed_in":
                raise ValueError(state.get("message") or f"sign-in {state['status']}")
            print(f"Signed in to {args.name}.")
    finally:
        await client.close()


async def _session(args: argparse.Namespace) -> None:
    _load_net()
    client = Client.connect()
    try:
        if args.action == "list":
            project = None if args.all else (await client.call("POST", "/api/project", {"path": str(Path(args.workspace).resolve())}))["id"]
            archived = "only" if args.archived_only else ("include" if args.include_archived else "exclude")
            found = await client.call("GET", "/api/session", project=project, archived=archived)
            kids: dict[str | None, list[dict[str, Any]]] = {}
            for s in found:
                kids.setdefault(s["parent_id"], []).append(s)

            def show(s: dict[str, Any], depth: int) -> None:
                who = ("" if s["launched_by"] == "user"
                       else f" {DIM}(automation {(s.get('automation') or {}).get('name', '')}){RESET}" if s["launched_by"] == "automation"
                       else f" {DIM}(launched by agent, call {s['parent_call_id']}){RESET}")
                archived_mark = f" {YELLOW}[archived]{RESET}" if s["archived"] else ""
                print(f"{'  ' * depth}{'└ ' if depth else ''}{s['id']}  {s['status']:<4}  {s['agent']:<8} {s['model']:<28} {s['title']}{who}{archived_mark}")
                for child in sorted(kids.get(s["id"], []), key=lambda c: c["created"]):
                    show(child, depth + 1)
            for s in kids.get(None, []):
                show(s, 0)
        elif args.action == "show":
            for m in await client.call("GET", f"/api/session/{args.id}/message"):
                print(f"{BOLD}#{m['seq']} {m['role']}{RESET}")
                for part in m["parts"]:
                    body = part.get("text") or part.get("summary") or part.get("output") or f"{part.get('name')}({part.get('arguments')})"
                    print(f"  {DIM}{part['type']}:{RESET} {body}")
        elif args.action == "rm":
            await client.call("DELETE", f"/api/session/{args.id}")
            print(f"deleted {args.id}")
        elif args.action == "export":
            await _export(client, args)
        elif args.action == "continue":
            with contextlib.ExitStack() as stack:
                wire_file = stack.enter_context(open(args.wire_file, "a")) if args.wire_file else None  # noqa: ASYNC230
                await _continue(client, args.id, Renderer(wire=args.wire, wire_file=wire_file))
            print(f"{DIM}session {args.id}{RESET}")
        else:  # archive | unarchive
            session = await client.call("POST", f"/api/session/{args.id}/{args.action}")
            state = "archived" if session["archived"] else "unarchived"
            print(f"{state} {session['id']} (whole tree)")
    finally:
        await client.close()


async def _export(client: Client, args: argparse.Namespace) -> None:
    """Download an export through the API, atomically when writing a file.

    The file is written to a temporary name in the destination directory and
    renamed only after the whole response succeeded, so a failed or interrupted
    download never leaves a partial file that looks like a finished export.
    """
    if not args.format:
        raise ValueError("session export needs --format markdown or json")
    target = Path(args.output).expanduser() if args.output and args.output != "-" else None
    if target is not None:
        if target.is_dir():
            raise ValueError(f"{target} is a directory")
        if (target.exists() or target.is_symlink()) and not args.force:
            raise ValueError(f"{target} already exists; pass --force to overwrite it")
        if not target.parent.is_dir():
            raise ValueError(f"directory does not exist: {target.parent}")
    temp: Path | None = None
    handle = None
    written = 0
    try:
        if target is not None:
            fd, name = tempfile.mkstemp(prefix=f".{target.name}.", suffix=".part", dir=target.parent)
            temp = Path(name)
            handle = os.fdopen(fd, "wb")
        async with client.download(
            f"/api/session/{args.id}/export", format=args.format, scope=args.scope
        ) as response:
            if handle is None:
                decoder = codecs.getincrementaldecoder("utf-8")("replace")
                async for chunk in response.aiter_bytes():
                    written += len(chunk)
                    sys.stdout.write(decoder.decode(chunk))
                sys.stdout.write(decoder.decode(b"", final=True))
                sys.stdout.flush()
            else:
                async for chunk in response.aiter_bytes():
                    written += len(chunk)
                    handle.write(chunk)
                handle.flush()
                os.fsync(handle.fileno())
                handle.close()
                handle = None
        if temp is not None and target is not None:
            if not args.force and (target.exists() or target.is_symlink()):
                raise ValueError(f"{target} appeared while exporting; pass --force to overwrite it")
            if args.force:
                os.replace(temp, target)
            else:
                # Same-directory hard linking publishes atomically without ever
                # replacing a destination that appears after the final check.
                try:
                    os.link(temp, target)
                except FileExistsError as exc:
                    raise ValueError(f"{target} appeared while exporting; pass --force to overwrite it") from exc
                temp.unlink()
            temp = None
            print(f"exported {args.id} ({args.scope}, {args.format}, {written} bytes) to {target}")
    finally:
        if handle is not None:
            handle.close()
        if temp is not None:
            temp.unlink(missing_ok=True)


async def _perf(args: argparse.Namespace) -> int:
    """Core's /api/debug/perf next to the TUI's logs/tui-perf.jsonl (docs/api.md#performance)."""
    _load_net()
    from . import perf
    from .paths import home

    core = None
    found = daemon.discover()
    if found is not None:
        client = Client(found["url"], found["token"])
        try:
            core = await client.call("GET", "/api/debug/perf")
        except (ApiError, httpx.HTTPError) as exc:
            print(f"{YELLOW}Core did not answer /api/debug/perf ({exc}){RESET}", file=sys.stderr)
        finally:
            await client.close()
    tui = perf.read_client_log(home() / "logs" / "tui-perf.jsonl")
    if args.json:
        print(json.dumps({"core": core, "tui": tui}, indent=2))
    else:
        print(perf.render(core, tui, top=args.top))
    return 0


async def _workspace(args: argparse.Namespace) -> None:
    """Workspace controls through the API: activation, a directory move, worktrees."""
    _load_net()
    client = Client.connect()
    try:
        sid = args.session
        if args.action == "expose":
            session = await client.call("POST", f"/api/session/{sid}/workspace-tools", {})
            if args.json:
                print(json.dumps(session, indent=2))
                return
            state = session["workspace"]
            print(f"{DIM}workspace tools {'active' if state['active'] else 'not active'} · "
                  f"entry {'available' if state['entry'] else 'not available (older session)'}{RESET}")
            print(f"{DIM}{', '.join(t for t in session['tools'] if t in ('change_session_directory', 'worktree', 'expose_workspace_tools')) or 'none'}{RESET}")
            return
        if args.action == "directory":
            if not args.argument:
                raise ValueError("workspace directory needs a path")
            target = str(Path(args.argument).expanduser().resolve())
            session = await client.call("POST", f"/api/session/{sid}/directory", {"directory": target})
            change = session.get("change") or {}
            if args.json:
                print(json.dumps(session, indent=2))
            elif change.get("status") == "pending":
                print(f"{YELLOW}pending: {session['directory']} → {change.get('to')} "
                      f"(applies at the next tool boundary or when the turn ends){RESET}")
            elif change.get("status") == "unchanged":
                print(f"{DIM}already in {session['directory']}{RESET}")
            else:
                branch = f" · branch {change['branch']}" if change.get("branch") else ""
                print(f"{session['directory']}{branch}")
            return
        if args.action == "list":
            data = await client.call("GET", f"/api/session/{sid}/worktrees")
            if args.json:
                print(json.dumps(data, indent=2))
                return
            print(f"{BOLD}{data['repository']}{RESET} {DIM}(main checkout){RESET}")
            for item in data["worktrees"]:
                flags = " main" if item["main"] else ""
                if item.get("dirty"):
                    state = f"{item['changes']} uncommitted"
                elif item.get("dirty") is False:
                    state = "clean"
                else:
                    state = "status unavailable"
                print(f"  {item['path']}{flags}  {DIM}{item.get('branch') or 'no branch'} · {state}{RESET}")
            return
        if not args.argument:
            raise ValueError(f"workspace {args.action} needs a worktree path")
        body: dict[str, Any] = {"action": args.action, "path": str(Path(args.argument).expanduser().resolve())}
        if args.branch:
            body["branch"] = args.branch
        if args.base:
            body["base"] = args.base
        data = await client.call("POST", f"/api/session/{sid}/worktrees", body)
        if args.json:
            print(json.dumps(data, indent=2))
        elif args.action == "create":
            verb = "reused" if data.get("reused") else "created"
            print(f"{verb} {data['path']} on {data.get('branch') or 'no branch'} "
                  f"{DIM}(session directory unchanged: {data['session_directory']}){RESET}")
        else:
            print(f"deleted {data['path']} {DIM}(branch {data.get('branch') or 'none'} kept){RESET}")
    finally:
        await client.close()


# -- local commands ----------------------------------------------------------


async def _login(args: argparse.Namespace) -> None:
    if args.label is not None and not args.new:
        raise ValueError("--label goes with --new")
    if args.new:
        if args.provider not in SIGN_INS:
            raise ValueError(f"--new adds an account to a provider, not to {args.provider}")
        account = accounts.create(args.provider, args.label)
        print(f"Adding {account.label} ({account.id}).")
        try:
            await _sign_in(args, account.id)
        except BaseException:  # Ctrl-C included: an unfinished account is not kept
            accounts.drop_pending(account.id)
            raise
    else:
        await _sign_in(args, args.provider)
    print(f"Logged in to {account.id if args.new else args.provider} "
          f"({accounts.label_of(account.id if args.new else args.provider)}).")


async def _sign_in(args: argparse.Namespace, provider: str) -> None:
    auth = sign_in_for(provider)
    method = "device" if args.device else (args.method or auth.methods[0])
    if method not in auth.methods:
        raise AuthError(f"{provider}: sign-in methods are {', '.join(auth.methods)}")
    await auth.login(method)
    hub.forget(provider)
    if provider not in PROVIDERS:
        accounts.activate(provider)


def _migrate(yes: bool) -> int:
    from . import migrate

    def confirm(plan: migrate.Plan) -> bool:
        print(migrate.describe(plan))
        if yes:
            return True
        if not sys.stdin.isatty():
            raise MigrationError("confirmation needs a terminal; pass --yes to proceed")
        return input("Proceed? [y/N] ").strip().lower() in ("y", "yes")

    done = migrate.migrate(confirm)
    if not done.needed:
        print(f"{done.target} is already set up for Nexus 0.10.")
        return 0
    print(f"Done. Nexus 0.10 now uses {done.target}.")
    if done.aside_to:
        print(f"Old Nexus's data is kept at {done.aside_to}.")
    return 0


def _tokens(value: Any) -> str:
    if not isinstance(value, (int, float)):
        return "?"
    return f"{value / 1_000_000:.3g}M" if value >= 1_000_000 else f"{value / 1000:.0f}k"


def _price(value: Any) -> str:
    return f"${value:g}" if isinstance(value, (int, float)) else "?"


async def _models(args: argparse.Namespace) -> None:
    data, source = await catalog.load(refresh=args.refresh)
    print(f"{DIM}catalog: {source} · {catalog.CATALOG_URL}{RESET}")
    live = set(connected())
    for pid in _provider_ids():
        if args.provider and pid != args.provider:
            continue
        info, label = PROVIDERS[accounts.base_of(pid)], accounts.label_of(pid)
        if pid not in live and not args.all:
            print(f"\n{BOLD}{pid}{RESET} {DIM}{label} · not connected (nexus login {pid}){RESET}")
            continue
        models = await catalog.list_models(data, pid)
        state = "connected" if pid in live else "not connected"
        print(f"\n{BOLD}{pid}{RESET} {DIM}{label} · {state} · {len(models)} models from {'the OpenDesign API' if info.id == 'opendesign' else 'models.dev/' + info.catalog_id}{RESET}")
        width = max((len(m.id) for m in models), default=0)
        for m in models:
            efforts = " ".join(m.efforts) if m.efforts else ("yes" if m.reasoning else "no")
            print(
                f"  {m.id:<{width}}  {DIM}context{RESET} {_tokens(m.context):>5}  {DIM}output{RESET} {_tokens(m.max_output):>5}"
                f"  {DIM}in/out{RESET} {_price(m.input_cost)}/{_price(m.output_cost)}"
                f"  {DIM}reasoning{RESET} {efforts}  {DIM}{m.released or ''}{RESET}"
            )
        if info.id == "codex":
            print(f"  {YELLOW}Codex has no models.dev entry; this is the openai list filtered to reasoning gpt-* models.{RESET}")


def _daemon(action: str) -> None:
    if action == "start":
        found = daemon.ensure()
        print(f"running at {found['url']} (pid {found['pid']})")
        host = daemon._host()
        if not daemon.is_loopback(host):
            print(f"the network reaches it at http://<this machine>:{daemon._port()} without a token "
                  f"({host}); only on a trusted LAN or Tailscale network")
    elif action == "stop":
        print("stopped" if daemon.stop() else "not running")
    elif action == "restart":
        daemon.stop()
        found = daemon.start()
        print(f"restarted; running at {found['url']} (pid {found['pid']})")
    else:
        found = daemon.discover()
        if found:
            print(f"running at {found['url']} (pid {found['pid']}) · logs {daemon.log_path()}")
        else:
            conflict = daemon.port_conflict()
            print(f"not running · {conflict}" if conflict else "not running")


def _doctor(as_json: bool) -> int:
    from . import doctor
    rows = doctor.run()
    if as_json:
        print(json.dumps(rows, indent=2))
    else:
        marks = {"ok": f"{GREEN}ok{RESET}  ", "warn": f"{YELLOW}warn{RESET}", "fail": f"{RED}FAIL{RESET}"}
        for row in rows:
            print(f"{marks[row['status']]}  {row['name']:<14} {row['detail']}")
    return 1 if any(r["status"] == "fail" for r in rows) else 0


def main(argv: list[str] | None = None) -> int:
    raw = list(sys.argv[1:] if argv is None else argv)
    if not raw or raw[0] == "tui":  # plain `nexus` opens the terminal client
        from .entry import launch_tui

        return launch_tui(raw[1:])
    parser = argparse.ArgumentParser(prog="nexus")
    from importlib.metadata import version as _dist_version
    parser.add_argument("--version", action="version", version=f"nexus {_dist_version('nexus10')}")
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("tui", help="open the terminal client (also what plain `nexus` does); flags go to nexus-tui")
    web = sub.add_parser("web", help="serve the installed NSH web client")
    web.add_argument("--port", type=int, choices=range(1, 65536), metavar="PORT")
    web.add_argument("--allow-host", action="append", default=[], metavar="HOST", help="allow an additional Host header (repeatable)")
    web.add_argument("--open", action="store_true", help="open the browser")

    config = sub.add_parser("config", help="configuration utilities")
    config.add_argument("action", choices=["import-mcp"])
    config.add_argument("path")

    login = sub.add_parser("login", help="sign in to a provider")
    login.add_argument("provider", choices=_ProviderChoices())
    login.add_argument("--method", help="browser | device | api_key (default: the provider's first)")
    login.add_argument("--device", action="store_true", help="shorthand for --method device")
    login.add_argument("--new", action="store_true", help="add another account of this provider and sign in to it")
    login.add_argument("--label", help="with --new: the account's name (default: e.g. \"Claude 2\")")
    logout = sub.add_parser("logout", help="forget a provider's stored credentials")
    logout.add_argument("provider", choices=_ProviderChoices())
    sub.add_parser("status", help="which providers are connected")
    migrate = sub.add_parser("migrate", help="make ~/.nexus Nexus 0.10's home: move old Nexus aside, adopt ~/.nexus10")
    migrate.add_argument("--yes", action="store_true", help="do not ask for confirmation")
    models = sub.add_parser("models", help="models available on connected providers (models.dev)")
    models.add_argument("provider", nargs="?", choices=_ProviderChoices())
    models.add_argument("--all", action="store_true", help="also list providers that are not connected")
    models.add_argument("--refresh", action="store_true", help="download the catalog now")

    doctor = sub.add_parser("doctor", help="check the install: daemon code, sign-ins, catalog, config, search, MCP, voice, rg")
    doctor.add_argument("--json", action="store_true", help="print the rows as JSON")
    perf = sub.add_parser("perf", help="where time goes: Core request timings, event-loop stalls and the TUI's own timings")
    perf.add_argument("--json", action="store_true", help="print Core's report and the TUI lines as JSON")
    perf.add_argument("--top", type=int, default=12, help="rows per section")
    bench = sub.add_parser("bench", help="performance benchmark: `fixture` writes a large synthetic database, `run` drives Core against it (plan 50)")
    bench.add_argument("action", choices=["fixture", "run"])
    bench.add_argument("--out", type=Path, help="fixture: where to write the database (a manifest goes beside it)")
    bench.add_argument("--scale", choices=["small", "large"], default="small")
    bench.add_argument("--fixture", type=Path, help="run: use this fixture database (copied; default: generate one in a scratch dir)")
    bench.add_argument("--seconds", type=float, help="run: length of the load phase (default 4 small, 20 large)")
    bench.add_argument("--seed", type=int, default=1)
    bench.add_argument("--no-maintenance", action="store_true", help="run: leave Core's retention loop off")
    bench.add_argument("--json", action="store_true", help="run: print the report as JSON")
    bench.add_argument("--quiet", action="store_true", help="no progress on stderr")
    workers = sub.add_parser("workers", help="external worker CLI processes that outlived Nexus")
    workers.add_argument("action", choices=["list", "clean"], help="`clean` stops listed processes whose pid and start time still match")
    update = sub.add_parser("update", help="update Nexus (a release, or a checkout from its upstream); --check only reports")
    update.add_argument("--check", action="store_true", help="report whether an update is available; change nothing")
    update.add_argument("--json", action="store_true", help="print the release check as JSON; change nothing")
    update.add_argument("--yes", action="store_true", help="do not ask for confirmation (for automation)")
    serve = sub.add_parser("serve", help="run the daemon in the foreground")
    serve.add_argument("--port", type=int)
    serve.add_argument("--host", help="address to bind (default 0.0.0.0, or $NEXUS_HOST); serves without a token off loopback: trusted networks only; use 127.0.0.1 for local-only access")
    voice = sub.add_parser("voice", help="speech to text and text to speech")
    voice.add_argument("action", choices=["init", "status"], help="init installs the voice runtime; status shows the models")
    fire = sub.add_parser("firecrawl", help="the optional local Firecrawl behind the firecrawl tool")
    fire.add_argument("action", choices=["init", "status"], help="init builds and installs firecrawl-local with cargo; status shows whether it is installed")
    browser_cmd = sub.add_parser("browser", help="Nexus Browser, the browser the agent tools drive")
    browser_cmd.add_argument("action", choices=["init", "status"], help="init downloads and verifies the pinned browser; status shows whether it is installed")
    browser_cmd.add_argument("--engine", choices=["cef", "chrome-for-testing"],
                             help="init: install only this engine (default: CEF, falling back to Chrome for Testing when no engine build exists for this platform)")
    search = sub.add_parser("search", help="the local SearXNG behind web_search")
    search.add_argument("action", choices=["status", "start"])
    pair = sub.add_parser("pair", help="print the address, token and a QR code a phone uses to connect to this Core")
    pair.add_argument("--no-qr", action="store_true", help="print the link without the QR code")
    pair.add_argument("--json", action="store_true", help="print the addresses and links as JSON")
    dmn = sub.add_parser("daemon", help="start, stop, restart or check the background daemon")
    dmn.add_argument("action", choices=["start", "stop", "restart", "status"])

    project = sub.add_parser("project", help="projects (a project is a directory)")
    project.add_argument("action", choices=["list", "open"])
    project.add_argument("path", nargs="?")
    mcp = sub.add_parser("mcp", help="MCP servers: list, add a remote one, remove, sign in (OAuth), restart")
    mcp.add_argument("action", choices=["list", "add", "remove", "login", "logout", "restart"])
    mcp.add_argument("name", nargs="?")
    mcp.add_argument("url", nargs="?", help="add: the server's https:// address")
    mcp.add_argument("--header", action="append", default=[], metavar="'NAME: VALUE'",
                     help="add: a request header; write secrets as ${env:VAR} (repeatable)")
    mcp.add_argument("--transport", choices=["http", "sse"], help="add: default is inferred from the address")
    mcp.add_argument("--no-oauth", action="store_true", help="add: never sign in through OAuth (use --header for a token)")
    mcp.add_argument("--client-id", help="add: a pre-registered OAuth client, for servers without dynamic registration")
    mcp.add_argument("--client-secret", help="add: with --client-id; write it as ${env:VAR}")
    mcp.add_argument("--scope", help="add: OAuth scopes to ask for")
    mcp.add_argument("--project", action="store_true", help="the project's .mcp.json instead of ~/.nexus/config.toml")
    mcp.add_argument("--workspace", default=".", help="with --project: the project directory")
    mcp.add_argument("--no-open", action="store_true", help="login: print the link without opening a browser")
    agents_cmd = sub.add_parser("agents", help="manage agent files")
    agents_cmd.add_argument("action", choices=["reinit"], help="reinit removes global copies of built-in agents from <home>/agents (backed up), so the built-ins apply")
    agent = sub.add_parser("agent", help="agents available in the current project, or one agent's prompt")
    agent.add_argument("name", nargs="?")
    agent.add_argument("--workspace", default=".")
    session = sub.add_parser("session", aliases=["sessions"], help="sessions of the current project; `sessions inspector` opens the web inspector")
    session.add_argument("action", choices=["list", "show", "rm", "export", "continue", "archive", "unarchive", "inspector"])
    session.add_argument("id", nargs="?")
    session.add_argument("--all", action="store_true", help="sessions of every project")
    archive_filter = session.add_mutually_exclusive_group()
    archive_filter.add_argument("--archived-only", action="store_true", help="list only archived trees")
    archive_filter.add_argument("--include-archived", action="store_true", help="include archived and unarchived trees")
    session.add_argument("--workspace", default=".")
    session.add_argument("--no-open", action="store_true", help="inspector: print the URL instead of opening a browser")
    session.add_argument("--format", choices=["markdown", "json"], help="export: markdown transcript or structured JSON")
    session.add_argument("--scope", choices=["session", "tree"], default="session",
                         help="export: just this session (default), or it and its descendants")
    session.add_argument("--output", "-o", help="export: write here instead of stdout; '-' means stdout")
    session.add_argument("--force", action="store_true", help="export: overwrite an existing output file")
    session.add_argument("--wire", action="store_true", help="continue: print the raw request and every provider event")
    session.add_argument("--wire-file", help="continue: append wire traffic to this JSONL file")
    manager = sub.add_parser("manager", help="typed chat with the Manager, which sees all sessions (docs/manager.md)")
    manager.add_argument("action", nargs="?", choices=["chat", "episodes", "audit"], default="chat",
                         help="chat (default), episodes (its past conversations, for the inspector), audit (what it did)")
    manager.add_argument("text", nargs="?", help="chat: send this one line, print the answer, and exit")
    manager.add_argument("--limit", type=int, default=30, help="audit: how many rows")
    workspace = sub.add_parser("workspace", help="workspace controls through the API: expose, directory, worktrees")
    workspace.add_argument("action", choices=["expose", "directory", "list", "create", "delete"])
    workspace.add_argument("argument", nargs="?", help="directory (directory) or worktree path (create/delete)")
    workspace.add_argument("--session", required=True, help="the session to change")
    workspace.add_argument("--branch", help="create: reuse or create this branch")
    workspace.add_argument("--base", help="create: commit or branch to start a new branch from")
    workspace.add_argument("--json", action="store_true", help="print the API JSON")

    for name in ("chat", "run"):
        cmd = sub.add_parser(name)
        if name == "run":
            cmd.add_argument("prompt")
        cmd.add_argument("--agent", help="agent for the session (default: build; see `nexus agent`)")
        cmd.add_argument("-m", "--model", help="provider/model; overrides the agent's preference (see `nexus models`)")
        cmd.add_argument("--effort", help="reasoning effort for the session, e.g. low | high (see `nexus models`); '' clears it")
        cmd.add_argument("--disable", metavar="TOOLS", help="comma-separated tools to switch off for the session, e.g. bash,write; '' turns all back on")
        cmd.add_argument("--session", help="continue this session id")
        cmd.add_argument("-c", "--continue", dest="cont", action="store_true", help="continue the project's latest session")
        cmd.add_argument("--workspace", default=".", help="the project directory")
        cmd.add_argument("--wire", action="store_true", help="print the raw request and every provider event")
        cmd.add_argument("--wire-file", help="append wire traffic to this JSONL file")
        cmd.add_argument("--yes", action="store_true", help="set the session to run bash/edit/write without asking")
    db = sub.add_parser("db", help="offline database maintenance (daemon must be stopped)")
    db.add_argument("action", choices=["compact"])
    db.add_argument("--apply", action="store_true", help="back up, compact and atomically replace; default is dry-run")
    db.add_argument("--path", type=Path, help="database path; defaults to the Nexus home database")
    args = parser.parse_args(argv)

    if args.command in ("login", "logout", "status", "models"):
        _load_hub()
    if args.command not in ("db", "config", "migrate", "daemon", "serve", "doctor", "voice", "tui", "web"):
        _load_net()
    try:
        if args.command == "web":
            from .web import run
            return run(args.port, args.allow_host, args.open)
        if args.command == "db":
            from .db_maintenance import compact_database
            from .paths import home
            from .store import StoreError
            path = args.path or home() / "nexus.db"
            if args.apply and path.resolve() == (home() / "nexus.db").resolve() and daemon._registered_pid() is not None:
                raise ValueError("stop the daemon before running nexus db compact --apply")
            try:
                print(json.dumps(compact_database(path, apply=args.apply), indent=2))
            except StoreError as exc:
                raise ValueError(str(exc)) from exc
        elif args.command == "config":
            from .config import import_mcp
            names = import_mcp(Path(args.path))
            print(f"Imported {len(names)} MCP server(s): {', '.join(names)}")
        elif args.command == "login":
            asyncio.run(_login(args))
        elif args.command == "logout":
            hub.sign_out(args.provider)
            suffix = "" if args.provider in PROVIDERS else f" ({accounts.label_of(args.provider)})"
            print(f"Logged out of {args.provider}{suffix}.")
        elif args.command == "migrate":
            return _migrate(args.yes)
        elif args.command == "status":
            live = set(connected())
            rows = [(pid, accounts.label_of(pid), PROVIDERS[accounts.base_of(pid)]) for pid in _provider_ids()]
            wide_id = max(len(pid) for pid, _, _ in rows)
            wide_label = max(len(label) for _, label, _ in rows)
            wide_dialect = max(len(info.dialect) for info in PROVIDERS.values())
            for pid, label, info in rows:
                state = "connected" if pid in live else f"not connected (nexus login {pid})"
                print(f"{pid:<{wide_id}}  {label:<{wide_label}}  {info.dialect:<{wide_dialect}}  {state}")
        elif args.command == "models":
            asyncio.run(_models(args))
        elif args.command == "voice":
            from .voice import install
            from .voice import status as voice_status
            if args.action == "init":
                return install.init()
            for name, entry in voice_status.status().items():
                print(f"{name}: {entry['state']} ({entry['repo']})" + (f" - {entry['error']}" if entry["error"] else ""))
        elif args.command == "firecrawl":
            from . import firecrawl
            if args.action == "init":
                return firecrawl.init()
            found = firecrawl.status()
            print(f"firecrawl-local: {found['state']}" + (f" ({found['version']} at {found['path']})" if found["state"] == "ready" else f" - {found['detail']}"))
        elif args.command == "browser":
            from . import browser_install, browser_launcher
            if args.action == "init":
                return browser_install.init(args.engine)
            found = browser_install.status()
            print(f"Nexus Browser {browser_install.VERSION}: {found['state']}"
                  + (f" ({found['path']})" if found["state"] == "ready" else f" - {found.get('error') or found.get('path')}"))
            engine = browser_launcher.engine_status()
            print(f"browser.engine: {engine['selected']} -> "
                  + (engine["resolved"] if engine["resolved"] else "not installed")
                  + (f" ({engine['label']})" if engine["resolved"] else ""))
            print(f"live viewer: {'available' if engine['live_viewer'] else 'not available'}")
            if engine["error"]:
                print(f"engine: {engine['error']}")
        elif args.command == "search":
            from . import searchservice
            if args.action == "status":
                found = searchservice.services()
                runtime = found["runtime"]
                row = found["services"][0]
                print(f"search: {row['state']} at {row['url']}" + (f" - {row['detail']}" if row["detail"] else ""))
                print(f"runtime: {runtime['kind'] or 'none'} ({runtime['state']})"
                      + (f" - {runtime['detail']}" if runtime["detail"] else ""))
            else:
                try:
                    row = searchservice.start_async()
                except RuntimeError as exc:
                    print(f"search: {exc}", file=sys.stderr)
                    return 1
                step = None
                while row["state"] == "starting":
                    if row["detail"] != step:
                        step = row["detail"]
                        print(f"search: starting - {step}", flush=True)
                    time.sleep(1)
                    row = searchservice.status()
                print(f"search: {row['state']} at {row['url']}" + (f" - {row['detail']}" if row["detail"] else ""))
                if row["state"] != "running":
                    return 1
        elif args.command == "doctor":
            return _doctor(args.json)
        elif args.command == "perf":
            return asyncio.run(_perf(args))
        elif args.command == "bench":
            from .bench import run as bench_run
            return bench_run.main(args)
        elif args.command == "workers":
            from .workers import records
            found = records.orphans()
            for record in found:
                stopped = records.terminate(record) if args.action == "clean" else None
                print(f"{record['provider']} pid {record['pid']} started {record['started']} in {record.get('directory', '?')}"
                      + ("" if stopped is None else " stopped" if stopped else " not stopped (identity changed)"))
                if stopped:
                    records.clear(record["session_id"])
            if not found:
                print("no external worker processes are running outside Nexus")
        elif args.command == "update":
            from . import update as updater
            from .server import VERSION
            return updater.run(VERSION, check_only=args.check, as_json=args.json, yes=args.yes)
        elif args.command == "serve":
            daemon.serve(args.port, args.host)
        elif args.command == "pair":
            from . import pair as pairing
            info = pairing.pairing()
            print(json.dumps(info, indent=2) if args.json else pairing.render(info, qr=not args.no_qr))
        elif args.command == "daemon":
            _daemon(args.action)
        elif args.command == "agents":
            _agents_reinit()
        elif args.command == "agent":
            asyncio.run(_agent(args))
        elif args.command == "project":
            asyncio.run(_project(args))
        elif args.command == "mcp":
            asyncio.run(_mcp(args))
        elif args.command in ("session", "sessions") and args.action == "inspector":
            found = daemon.ensure()
            url = f"{found['url']}/inspector#token={found['token']}" + (f"&session={args.id}" if args.id else "")
            print(f"Session inspector: {url}")
            if not args.no_open:
                webbrowser.open(url)
        elif args.command in ("session", "sessions"):
            if args.action in ("show", "rm", "export", "continue", "archive", "unarchive") and not args.id:
                parser.error(f"session {args.action} needs an id")
            asyncio.run(_session(args))
        elif args.command == "workspace":
            asyncio.run(_workspace(args))
        elif args.command == "manager":
            asyncio.run(_manager(args))
        else:
            with contextlib.ExitStack() as stack:
                wire_file = stack.enter_context(open(args.wire_file, "a")) if args.wire_file else None
                renderer = Renderer(wire=args.wire, wire_file=wire_file)
                asyncio.run(_chat(args, renderer) if args.command == "chat" else _run(args, renderer))
    except Exception as exc:
        if not isinstance(exc, _expected_errors()):
            raise
        print(f"{RED}{exc}{RESET}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        return 130
    return 0
