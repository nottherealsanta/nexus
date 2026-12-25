r"""The daemon's HTTP API, modelled on OpenCode's `/api/*` (opencode.ai/v2/docs/api).

All IPv4 interfaces by default, without a token: trusted networks only. An explicit
loopback bind (`NEXUS_HOST=127.0.0.1` or `--host 127.0.0.1`) requires
`Authorization: Bearer <token>` (in `<home>/daemon.json`, mode 0600).
`GET /api/event` also accepts `?token=` for browser `EventSource`.
Errors are `{"error": "..."}`
with 400, 401, 404, 409, 410, 413, 422 or 502. The table is not the whole API:
files, git, pending inputs, draft context, provider login and the rest of voice
are in docs/api.md.

The recorder (plan 54) follows the same authentication policy: the bearer token
when one is configured, trusted networks only otherwise. With no token and an
all-interfaces bind, anyone on that network can list, download and delete
recordings and read their transcripts, exactly as they can already read sessions
and files. The recorder adds a lease capability for capture, not a second login.

| method | path | what |
| --- | --- | --- |
| GET | /api/info | daemon identity: version, pid, home, url, log generation and head |
| GET | /api/debug/perf | request timings per route, slow requests, event-loop stalls with the requests in flight (docs/api.md#performance) |
| GET | /api/provider | the provider table, with `connected`; extra accounts follow their base |
| POST/PATCH/DELETE | /api/provider/{id}/account | add (on a base id), rename or remove an extra account |
| GET | /api/model | models of connected providers (models.dev); `?provider=` |
| GET | /api/model/last | `{model, source}`: the remembered model for this agent, else the last selected anywhere |
| GET | /api/draft/agent | `{agent}`: the agent last selected for a root session, `""` when none or it cannot run here; `?project=` |
| GET | /api/agent | agents for `?project=` or `?directory=` (built-in, global, project) and file problems |
| GET | /api/agent/{name} | one agent, with its full prompt |
| POST | /api/agent/{name}/customize | copy the built-in into `<home>/agents` and record it (404 no built-in, 409 already customized) |
| POST | /api/agent/{name}/reset | move the customized copy to a backup (404 no built-in or no copy) |
| GET | /api/skill | skills for `?project=` or `?directory=` (project over global) and file problems |
| POST | /api/skill/preview | `{source, scope, project?}`: fetch a source and list its skills (`{fetch_id, found: [{name, description, installed}], problems}`); the fetch is kept 10 minutes |
| POST | /api/skill/install | `{source, scope: project or global, project?\|directory?, overwrite?}`: copy skills from a Git repo or folder (`/learn`); returns `{installed, skipped, problems, available}` |
| GET | /api/skill/{name} | one skill: frontmatter facts, body and bundled files |
| POST | /api/skill/{name}/reveal | show a skill's `SKILL.md` in the system file manager on the machine Core runs on (loopback only); `?project=` as for GET |
| GET | /api/mcp | MCP servers: state, tool count, error and (no secret) settings |
| GET | /api/mcp/{name} | one server: the same, plus its tool names once connected; never connects |
| POST | /api/mcp/{name}/restart | close and reconnect one server |
| POST | /api/mcp | add a global MCP server `{entry, name?}` (the name is made from the address when omitted); also PUT/PATCH/DELETE /api/mcp/{name} and POST/GET/DELETE /api/mcp/{name}/login (OAuth), and the same under /api/project/{id}/mcp |
| GET | /api/mcp/{name}/resources, /resource?uri=, /prompts, /prompt?name=&arguments= | read-only MCP resources and prompts (connects the server; fenced untrusted text; also under `/api/project/{id}/mcp/{name}/`) |
| GET | /api/lsp | `{enabled, servers}`: one row per language server; starts nothing |
| PATCH | /api/lsp/{language} | `{enabled}`: write only that language's switch in config.toml; a disabled one is stopped |
| POST | /api/lsp/{language}/stop | stop that language in every root (still enabled) → `{stopped, enabled, servers}` |
| GET | /api/extension | user tools for `?project=` or `?directory=` (global and project) and file problems |
| GET | /api/voice | offline voice model status |
| GET | /api/search/service | state of the local SearXNG behind `web_search` |
| GET | /api/browser | what the browser tools need here: `uvx`, a browser, `chrome` (Google Chrome if installed), `always_allow_chrome`, the Nexus Browser install, window and profile (`mode` is deprecated) |
| GET | /api/session/{id}/browser | `{browsers: ["nexus"\|"chrome", …], chrome_granted}`: the browsers this session used, and whether it holds a Chrome grant |
| DELETE | /api/session/{id}/browser/chrome | revoke the session's Chrome grant → 204 (closes nothing; the next `chrome` call asks again) |
| POST | /api/browser/install | consented Nexus Browser download → 202; progress is `browser.install`; 409 while installing |
| POST | /api/browser/clear | stop the Nexus browser and delete its persistent profile → 204; 409 while a browser call runs |
| POST | /api/browser/show | `{tab?}`: reconcile owned tabs, then restore and focus the Nexus window and bring that tab forward (another live tab of its session, else any live page, when it closed) → 204; 409 when headless, 404 unowned tab, 503 when the browser is not running (never starts it); publishes `browser.window` and `browser.tabs` for dropped stale tabs |
| POST | /api/browser/hide | minimise the Nexus window → 204 (409 headless, 503 not running); publishes `browser.window` |
| POST | /api/browser/client | `{stream_id}`: a local Rune app registers its event stream as able to show browser tabs, so Core opens them in a pane instead of `nexus-rune --browser-window`; 204 (404 remote, 409 stream gone) |
| WS | /api/browser/ext/connect | the Nexus extension's live channel: first frame `{type: "hello", token}` with the per-launch extension token (never the main token), then `{type: "state", targets}` out, `ping`/`pong`; loopback only |
| POST | /api/browser/ext/comment | the extension's point-and-comment post (extension token only) → one `origin: "browser"` user message in the tab's session; 404 unowned tab |
| POST | /api/browser/tabs/{id}/input | loopback only, main token: the user's real input in an owned Nexus-browser tab (soft yield) → `{target, input}`; 404 remote or unowned |
| GET | /api/browser/ext/state | the state the extension is pushed (extension token only) |
| GET | /api/browser/tabs | the tabs sessions own, in both browsers: `{tabs: [{id, session, browser, title, url, mode}]}`; never starts a browser |
| DELETE | /api/browser/tabs/{id} | close a session-owned tab → 204 (404 if none owns it) |
| POST | /api/browser/tabs/{id}/front | reconcile owned tabs, then bring the tab forward → 204; 410 when its page has closed (ownership is dropped), 409 when headless |
| GET | /api/browser/tabs/{id}/screenshot | the tab as `image/jpeg` or `image/png` (≤ 1280 wide), no focus change; 503 if it times out |
| POST | /api/search/service/start | start it and wait until it answers |
| GET | /api/services | local services: the container runtime and each service's state (`search` today) |
| POST | /api/services/{id}/start | start `search` in the background → 202 `starting`; poll `GET /api/services` |
| POST | /api/voice/transcribe | mono 16 kHz PCM16 WAV → `{text}`; `?partial=1` never queues |
| POST | /api/voice/stt/download | consented, pinned STT model download |
| POST | /api/voice/speak | `{session_id}` → streamed WAV; final answer only |
| POST | /api/voice/speak/stop | stop the active speech stream |
| GET | /api/project | all projects |
| POST | /api/project | `{path, name?}` → the project at that path (created if new; an existing inactive one restored to `current` in place) |
| POST | /api/project/pick | open a folder picker on the Core host → `{path}` or `{path: null}` |
| GET/PATCH/DELETE | /api/project/{id} | one project; PATCH `{name}` |
| GET | /api/project/{id}/worktrees | the project checkout's worktrees, before any session exists |
| GET | /api/project/{id}/worktree/review | `?worktree=`, `?base=`: what integrating the worktree's branch into its base would do (commits, files, conflicts, blockers) |
| POST | /api/project/{id}/worktree/integrate | keyed; `{worktree, expected_head, mode: ff or merge, base?, message?, remove?, confirmed_live?}`: merge the reviewed branch into its base checkout |
| GET | /api/project/{id}/mcp | this project's MCP files (.mcp.json, .agents/mcp.json): files, duplicates, revision, error, warnings and server rows |
| GET | /api/project/{id}/mcp/{name} | one project server, plus `tool_names` and `log`; never connects |
| POST | /api/project/{id}/mcp/{name}/restart | close and reconnect a project server |
| GET | /api/session | `?project=`, `?directory=` or `?parent=`; `?archived=` exclude/only/include |
| POST | /api/session | `{project? or directory? or parent?, agent?, title?, model?, permission?, effort?}` |
| GET/PATCH/DELETE | /api/session/{id} | one session; PATCH `{agent?, title?, model?, permission?, effort?}` |
| POST | /api/session/{id}/archive | archive the whole root tree (child ids get 400) |
| POST | /api/session/{id}/unarchive | unarchive the whole root tree |
| POST | /api/session/{id}/model | `{model}`; `""` returns to the agent's own model (400 if it names none) |
| POST | /api/session/{id}/agent | `{agent}` |
| POST | /api/session/{id}/workspace-tools | activate the two workspace control tools (idempotent) |
| POST | /api/session/{id}/directory | `{directory}`; 200 applied or 202 pending while a call runs |
| GET | /api/session/{id}/worktrees | list the repository's worktrees with branch and working-tree state |
| POST | /api/session/{id}/worktrees | `{action: "list" or "create" or "delete", path?, branch?, base?}` |
| POST | /api/session/{id}/prompt | `{text?, images?, mode?}` → 202; `send` is 409 while a turn runs, `steer`/`queue` return an input id, `interrupt` cancels the turn and runs this first (idle: `send`) |
| POST | /api/session/{id}/continue | start a turn from the stored context with no new user message → 202 |
| POST | /api/session/{id}/interrupt | cancel the running turn → 204 |
| POST | /api/session/{id}/seen | a client is showing the session: store it for the root and publish a live-only `session.seen` → 204 |
| GET | /api/attention | the sessions that need the user, across projects (docs/api.md) |
| POST | /api/attention/seen | `{ids?}`: mark these, or all, failed/finished results seen → `{seen: [id]}` |
| GET | /api/session/{id}/message | saved messages, in order |
| GET | /api/session/{id}/event | stored events: `?after=<event id>&limit=&type=a,b` (the durable log) |
| GET | /api/session/{id}/turn | turn summaries (usage, model, timings, retries) and the spend ledger: `?after=` or `?before=<turn id>&limit=` |
| GET | /api/session/{id}/checks | tests, linters and builds that ran for the newest turn of the session's tree, and whether each is stale |
| GET | /api/session/{id}/children | direct children |
| GET | /api/session/{id}/tree | the whole tree containing it, from its root, nested |
| POST | /api/session/{id}/btw | answer a side question from the context so far; nothing is stored |
| POST | /api/session/{id}/handoff | summarise, then start a continued root session → 201 |
| POST | /api/session/{id}/handoff/{hid}/stop | cancel a user-started handoff before its commit point → 200 `{id, status}` |
| POST | /api/session/{id}/handoff/{hid}/remove | forget a stopped handoff → 200 `{id, status: "removed"}` |
| GET/POST | /api/scheduled-sends | pending plus failed-and-not-dismissed scheduled sends (earliest due first), or schedule one for a new session (a model is required); `?all=1` adds finished ones from the last 7 days, dismissed included |
| DELETE | /api/scheduled-sends/{id} | cancel a pending scheduled send, or dismiss a failed one (409 otherwise) |
| POST | /api/scheduled-sends/{id}/send-now | fire a pending scheduled send immediately (409 when it is no longer pending) |
| GET | /api/session/{id}/context | the request body the next turn would send |
| GET | /api/session/{id}/snapshot | the full frozen session snapshot |
| GET | /api/session/{id}/export | `?format=markdown or json&scope=session or tree`: a read-only export of one session or its descendants |
| GET | /api/session/{id}/permission | pending tool approvals |
| POST | /api/session/{id}/permission/{pid} | `{reply: "allow" | "deny"}` → 204 |
| GET | /api/question | every pending `ask` question request |
| GET | /api/session/{id}/question | pending questions for that session |
| POST | /api/session/{id}/question/{qid} | `{answers: [...]}` → 204; 400 invalid, 404 unknown, 409 already resolved |
| GET | /inspector | the session inspector page (static; it reads the API with the token from its URL fragment) |
| POST | /api/client/view | ephemeral view per open event stream: `{stream_id, client_id, project, session, panel}`; there is no read route |
| GET/POST | /api/recordings | list states / create or look up an attempt (`{stream_id, client_id, title?, mode?}`; required `Idempotency-Key` and client-generated `X-Recorder-Recovery`; 201 new, 200 replay) |
| GET/DELETE | /api/recordings/{id} | one public recording state / delete a stopped recording (204; 409 while active or pinned by a WAV/transcript export) |
| PUT | /api/recordings/{id}/chunks/{seq} | bounded PCM16 chunk (`application/octet-stream`, at most 64 000 B); lease in `X-Recorder-Lease`, stream in `X-Recorder-Stream` |
| POST | /api/recordings/{id}/heartbeat | renew the lease (409 `lease_expired` tells the owner to stop its microphone) |
| POST | /api/recordings/{id}/rebind | reconnect an event stream to a still-valid lease |
| POST | /api/recordings/{id}/stop | idempotently seal the capture at a final sample count |
| POST | /api/recordings/{id}/recover, PUT …/recover/chunks/{seq} | recovery token: seal an interrupted capture's final offset, then upload its spooled chunks |
| GET | /api/recordings/{id}/audio.wav | stopped/sealed recordings only: verified contiguous PCM16 as a WAV attachment; 409 `recording_active` or `recording_not_stopped` |
| GET | /api/recordings/{id}/transcript | paged durable transcript: `?after=&limit=`; at most one live provisional tail; no transcript text in events |
| GET | /api/recordings/{id}/transcript.txt, /transcript.json | streamed transcript export; allowed while capturing with a `complete:false` marker |
| POST | /api/recordings/{id}/transcript/retry | retry failed/all/explicit transcript segments after capture; never downloads a model |
| GET | /api/manager | the Manager: `{enabled, mode, model, working, call}`; restores a call after a reconnect |
| GET, PUT | /api/manager/soul | `{text}`: read or replace the voice assistant's soul.md (PUT `{text}`); never part of the Manager's own context |
| GET, PUT | /api/manager/memory | `{text}`: read or replace memory.md (PUT `{text}`) |
| GET | /api/manager/episode | the Manager's own past conversations, newest first, so the inspector can open one by id |
| GET | /api/manager/audit | what the Manager did on the user's words: `?limit=&tool=` |
| POST | /api/manager/start | `{stream_id, client_id}` → start or move the Manager call (409 `manager_disabled`) |
| POST | /api/manager/consent | `{accept, version}` → the provider privacy notice acknowledged or revoked (`GET /api/manager` carries it) |
| POST | /api/voice/speak | `{session_id}` as before, or `{stream_id, text}`: one Manager sentence as a streamed WAV (holder only, redacted, 1200 characters at most) |
| POST | /api/manager/stop | `{stream_id, call_id?}` → end the call; never stops a session |
| POST | /api/manager/say | `{stream_id, text, source}` → 202 `{turn_id}`; the answer arrives as `manager.*` events |
| POST | /api/manager/cancel | `{stream_id}` → barge-in: mute speech, cancel the turn if nothing had side effects |
| POST | /api/manager/activity | `{stream_id, listening, speaking}` → 204 |
| POST | /api/manager/card/dismiss | `{card_id, stream_id?}` → 204; closes the card and keeps it as `last_card` for reopen; a stale card id changes nothing |
| POST | /api/manager/card/choose | `{card_id, option}` → 202 `{turn_id}`; validates a choices card, closes it and queues the user's typed pick |
| POST | /api/manager/navigate/result | `{stream_id, request_id, ok, reason?}` → 204 |
| GET | /api/event | server-sent events; `?session=` filters to that session and its descendants; `?cursor=` or `Last-Event-ID` replays from a durable cursor |
"""
from __future__ import annotations

import asyncio
import errno
import hashlib
import hmac
import json
import logging
import math
import mimetypes
import os
import re
import stat as stat_module
import time
from collections.abc import AsyncIterator, Awaitable, Callable, Iterable, Iterator
from contextlib import asynccontextmanager, suppress
from dataclasses import asdict
from email.utils import formatdate
from importlib.metadata import version
from pathlib import Path
from typing import Any
from urllib.parse import quote, unquote

from anyio import CancelScope
from starlette.applications import Starlette
from starlette.concurrency import run_in_threadpool
from starlette.middleware import Middleware
from starlette.middleware.gzip import GZipMiddleware
from starlette.requests import Request
from starlette.responses import HTMLResponse, Response, StreamingResponse
from starlette.routing import Route, WebSocketRoute
from starlette.websockets import WebSocket

from . import agent_overrides, diskspace, export, fs_api, git_ops, worktrees
from . import agents as agents_module
from . import extensions as extensions_module
from . import mcp as mcp_module
from . import skills as skills_module
from .bus import Bus
from .codec import to_json
from .config import ConfigConflict, ConfigFile
from .doctor import source_fingerprint
from .eventlog import CursorError, Stream, format_cursor, parse_cursor
from .inputs import InputBusy, InputNotFound
from .jsonenc import JSONResponse, ajson
from .jsonenc import dumps as json_dumps
from .llmhub import accounts, catalog, hub
from .llmhub.auth import SIGN_INS, ApiKeyAuth, AuthError, CredentialError, sign_in_for
from .llmhub.hub import connected
from .llmhub.providers import PROVIDERS
from .llmhub.types import ProviderError
from .manager.consent import NOTICE_VERSION
from .manager.redact import redact
from .manager.service import LIVE_CONSENT_REF, Forbidden
from .mcp import manager as mcp_manager
from .oneshot import OneshotError
from .paths import home
from .push import PushService, SessionInfo
from .pwa_host import PwaHost
from .recorder.host import RecorderHost
from .recorder.scheduler import RecorderScheduler
from .recorder_api import MAX_RECORDER_JSON
from .recorder_api import routes as recorder_routes
from .runtime import Busy, Conflict, NotFound, Runtime, message_json, project_json
from .skills import install as skills_install
from .store import TURN_PAGE, TURN_PAGE_MAX, Store
from .terminal_api import _loopback, _proxied
from .terminal_api import routes as terminal_routes
from .terminals import TerminalService
from .tools import ToolError
from .voice.audio import MAX_WAV_BYTES, VoiceAudioError, parse_wav
from .voice.manager import VoiceManager
from .voice.model import VoiceError
from .voice.speech import SpeechError, SpeechService, final_answer
from .wake import WakeService
from .wake import routes as wake_routes
from .workers.registry import unavailable as zmx_unavailable
from .workers.registry import visible as zmx_visible
from .workers.registry import warm_agy_models as zmx_warm_agy_models

VERSION = version("nexus10")
LOGIN_PORTS = {"codex": 1455, "claude": 54545}  # the loopback callback of each browser sign-in
MAX_SPEAK_CHARS = 1200  # one Manager sentence is at most 400; this leaves room for a coalesced line
# The HTTP API contract clients check before sending anything else. A change
# that a client written for an older major cannot survive is a new major; new
# fields and endpoints are a minor bump.
API_VERSION = {"major": 1, "minor": 8}
INSPECTOR = Path(__file__).parent / "inspector" / "index.html"
INSPECTOR_CSP = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:"
MAX_BODY_BYTES = 1024 * 1024
MAX_PROMPT_BYTES = 12 * 1024 * 1024
# A project file is limited to 1 MiB of UTF-8, but its JSON form can be larger:
# every control character becomes six bytes and a 4-byte character twelve. The
# route still enforces the content limit; only the envelope gets more room.
MAX_FILE_BODY_BYTES = 8 * 1024 * 1024


def _version(name: str) -> tuple[int, ...]:
    """The numbers in a model's display name, so "Sonnet 5.5" sorts above "Sonnet 5" and "Sonnet 4.6"."""
    return tuple(int(n) for n in re.findall(r"\d+", name.split("(")[0])[:3])


def _body_limit(request: Request) -> int:
    if request.url.path in ("/api/voice/transcribe", "/api/browser/ext/transcribe"):
        return MAX_WAV_BYTES
    if _is_recorder_path(request.url.path):
        return MAX_RECORDER_JSON
    if request.method == "PUT" and request.url.path.endswith("/file"):
        return MAX_FILE_BODY_BYTES
    if request.url.path == "/api/browser/ext/comment":
        return MAX_PROMPT_BYTES
    return MAX_PROMPT_BYTES if request.url.path.endswith("/prompt") else MAX_BODY_BYTES

IDEMPOTENCY_MAX = 128
_IDEMPOTENCY_KEY = re.compile(r"\A[A-Za-z0-9._:-]{1,128}\Z")
_MUTATING = frozenset({"POST", "PATCH", "DELETE"})
_KEYED = ("/prompt", "/continue")


def _is_recorder_path(path: str) -> bool:
    """The recorder API owns its idempotency, so the generic mutation journal must not see it."""
    return path == "/api/recordings" or path.startswith("/api/recordings/")


def _is_wake_path(path: str) -> bool:
    """Wake and playback state is in-memory and live-only, so the mutation journal must not see it."""
    return (path == "/api/wake" or path.startswith("/api/wake/")
            or path == "/api/voice/playback")


Handler = Callable[[Request], Awaitable[Response]]


def _missing(exc: ValueError) -> NotFound | None:
    """A path that does not exist is a 404, not a bad request."""
    return NotFound(str(exc)) if isinstance(exc.__cause__, FileNotFoundError) else None


def _error(status: int, message: str) -> JSONResponse:
    return JSONResponse({"error": message}, status_code=status)


async def _body(request: Request) -> dict[str, Any]:
    raw = await request.body()
    if len(raw) > _body_limit(request):
        raise ValueError("request body too large")
    if not raw:
        return {}
    data = json.loads(raw)
    if not isinstance(data, dict):
        raise TypeError("request body must be a JSON object")
    return data


def _archive_filter(request: Request) -> str:
    """`?archived=exclude` (default), `only` or `include` for session lists."""
    mode = request.query_params.get("archived") or "exclude"
    if mode not in ("exclude", "only", "include"):
        raise ValueError("archived must be 'exclude', 'only' or 'include'")
    return mode


def _idempotency_key(request: Request) -> str | None:
    key = request.headers.get("idempotency-key")
    if key is None:
        return None
    if not _IDEMPOTENCY_KEY.match(key):
        raise ValueError(
            "Idempotency-Key must be 1-128 characters from A-Z, a-z, 0-9, '.', '_', ':' or '-'")
    return key


def _fingerprint(request: Request, raw: bytes) -> str:
    """Stable hash of method, target and semantic body; credentials are not included."""
    try:
        body: Any = json.loads(raw) if raw else None
    except ValueError:
        body = raw.decode("utf-8", "replace")
    canonical = json.dumps(body, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    query = sorted(request.query_params.multi_items())
    target = json.dumps([request.method, request.url.path, query, _expected_revision(request)], separators=(",", ":"))
    return "sha256:" + hashlib.sha256((target + "\n" + canonical).encode("utf-8")).hexdigest()


def _expected_revision(request: Request, body: dict[str, Any] | None = None) -> int | None:
    raw: Any = request.headers.get("if-match")
    if raw is None and body is not None:
        raw = body.get("expected_revision")
    if raw is None:
        return None
    text = str(raw).strip()
    if text.startswith("W/"):
        text = text[2:].strip()
    if len(text) >= 2 and text[0] == text[-1] == '"':
        text = text[1:-1]
    try:
        value = int(text)
    except ValueError as exc:
        raise ValueError("If-Match/expected_revision must be a positive integer revision") from exc
    if value < 0:
        raise ValueError("If-Match/expected_revision must be a positive integer revision")
    return value


def _json_payload(response: Response) -> Any:
    if not response.body:
        return None
    try:
        return json.loads(response.body)
    except (ValueError, TypeError):
        return None


_EXHAUSTED = object()


def _next_chunk(iterator: Iterator[str]) -> Any:
    try:
        return next(iterator)
    except StopIteration:
        return _EXHAUSTED


async def _stream_export(iterator: Iterator[str]) -> AsyncIterator[str]:
    """Run the synchronous export generator off the event loop and always close it."""
    try:
        while True:
            pending = asyncio.create_task(run_in_threadpool(_next_chunk, iterator))
            try:
                chunk = await asyncio.shield(pending)
            except asyncio.CancelledError:
                # Do not close a generator/SQLite view while its worker is still
                # executing the current chunk.
                with CancelScope(shield=True), suppress(Exception):
                    await asyncio.shield(pending)
                raise
            if chunk is _EXHAUSTED:
                break
            yield chunk
    finally:
        iterator.close()


class ExportResponse(StreamingResponse):
    """Release the read transaction even when sending response headers fails."""

    def __init__(self, *args: Any, view: export.ExportView, **kwargs: Any) -> None:
        super().__init__(*args, **kwargs)
        self.export_view = view

    async def __call__(self, scope: Any, receive: Any, send: Any) -> None:
        try:
            await super().__call__(scope, receive, send)
        finally:
            self.export_view.close()


class EventStreamResponse(StreamingResponse):
    """Close the live subscription even if the response body never starts."""

    def __init__(self, *args: Any, stream: Stream, **kwargs: Any) -> None:
        super().__init__(*args, **kwargs)
        self.stream = stream

    async def __call__(self, scope: Any, receive: Any, send: Any) -> None:
        try:
            await super().__call__(scope, receive, send)
        finally:
            self.stream.close()


def sse(event: dict[str, Any]) -> str:
    """One SSE frame; live-only deltas and stream control carry no `id:` line."""
    lines = []
    if event.get("id") is not None:
        lines.append(f"id: {event.get('cursor') or event['id']}")
    lines.append(f"event: {event['type']}")
    lines.append("data: " + json_dumps(event).decode())
    return "\n".join(lines) + "\n\n"


_VIEW_TEXT = re.compile(r"\A[\x21-\x7e]{1,128}\Z")


def _view_text(value: Any, name: str, *, required: bool = False) -> str | None:
    """A short opaque view id, or `None` for an empty optional field."""
    if value is None or value == "":
        if required:
            raise ValueError(f"{name} is required")
        return None
    if not isinstance(value, str):
        raise TypeError(f"{name} must be a string or null")
    if not _VIEW_TEXT.match(value):
        raise ValueError(f"{name} must be 1-128 printable ASCII characters without spaces")
    return value


class ClientViews:
    """Ephemeral views reported by clients, one per open event stream.

    The key is the stream id issued in `server.connected`, never `client_id`:
    two windows can share a client id, and a reconnect is a new subscriber.
    Closing the stream drops only its view. Nothing here is durable, published
    as an event, or exposed through a read route. An in-process Manager may
    inspect `views()` but must decide which client holds the call itself.

    Threading: the recorder worker calls `has_stream` and `view_for` from its own
    thread. Both are single dict/set reads, and `report`/`_detach` replace
    entries instead of mutating them in place, so those reads stay consistent.
    Keep that rule if this class changes.
    """

    def __init__(self) -> None:
        self._streams: set[str] = set()
        self._views: dict[str, dict[str, Any]] = {}
        self._detach_listeners: list[Callable[[str], None]] = []
        self._sequence = 0

    def attach(self, stream: Stream) -> None:
        self._streams.add(stream.stream_id)
        stream.add_close_listener(self._detach)

    def _detach(self, stream: Stream) -> None:
        self._streams.discard(stream.stream_id)
        self._views.pop(stream.stream_id, None)
        for listener in list(self._detach_listeners):
            try:
                listener(stream.stream_id)
            except Exception:
                logging.getLogger(__name__).exception("client view close listener failed")

    def on_detach(self, listener: Callable[[str], None]) -> None:
        """Call ``listener(stream_id)`` when any stream closes (the Manager ends a call this way)."""
        self._detach_listeners.append(listener)

    def has_stream(self, stream_id: str) -> bool:
        return stream_id in self._streams

    def view_for(self, stream_id: str) -> dict[str, Any] | None:
        """One stream's view, for the in-process Manager. The HTTP API has no read route for it."""
        view = self._views.get(stream_id)
        return self._public(view) if view is not None else None

    def report(self, stream_id: str, client_id: str, *, project: str | None,
               session: str | None, panel: str | None) -> dict[str, Any]:
        if stream_id not in self._streams:
            raise Conflict(
                "the event stream for this view is not connected; "
                "reconnect and report its new stream_id",
                code="stream_closed")
        previous = self._views.get(stream_id)
        if previous is not None and previous["client_id"] != client_id:
            raise Conflict(
                "this event stream is already bound to another client; "
                "open a new event stream and report from it",
                code="client_mismatch")
        self._sequence += 1
        view = {"stream_id": stream_id, "client_id": client_id, "project": project,
                "session": session, "panel": panel, "updated": time.time(),
                "_sequence": self._sequence}
        self._views[stream_id] = view
        return self._public(view)

    @staticmethod
    def _public(view: dict[str, Any]) -> dict[str, Any]:
        return {key: value for key, value in view.items() if not key.startswith("_")}

    def views(self) -> list[dict[str, Any]]:
        return [self._public(view) for view in sorted(
            self._views.values(), key=lambda view: view["_sequence"])]


async def project_paths(runtime: Runtime) -> list[str]:
    """Registered project paths from a reader snapshot, for the config watcher."""
    return await runtime.read(lambda: [x.path for x in runtime.store.projects()])


def build_app(runtime: Runtime, *, token: str, url: str, voice_manager: VoiceManager | None = None) -> Starlette:
    runtime.browser.core_env = lambda: (url, token)
    config = ConfigFile()
    from .provider_usage import UsageCache

    usage_cache = UsageCache(runtime.store, lambda: config.read()["values"]["usage"]["refresh_minutes"])
    code_fingerprint = source_fingerprint()  # the code this process runs; `nexus doctor` compares it with the checkout

    def code_on_disk() -> str:
        """The checkout's fingerprint now (cached by mtime/size in `doctor.source_fingerprint`)."""
        try:
            return source_fingerprint()
        except OSError:
            # A file vanished or changed while being read: say nothing until the next ask.
            return code_fingerprint
    config_lock = asyncio.Lock()
    picker_lock = asyncio.Lock()
    manager_files_lock = asyncio.Lock()
    config_revision = config.read()["revision"]
    client_views = ClientViews()
    runtime.manager.attach_views(client_views)
    client_views.on_detach(runtime.browser.detach_viewer_client)
    # The scheduler is loop-owned and needs the voice manager, so build both before the recorder host.
    # Constructing these does no I/O; `lifespan` attaches the scheduler and starts the worker/sweeper.
    voice = voice_manager or VoiceManager(lambda: config.read()["values"]["voice"]["stt_model"])

    async def duplex_transcribe(wav: bytes) -> str:
        result = await voice.transcribe(wav)
        return result.text

    async def prepare_transcribe() -> None:
        await voice.prepare()

    duplex_transcribe.prepare = prepare_transcribe  # cascade warms the shared STT worker before the first turn

    runtime.manager.duplex_transcribe = duplex_transcribe
    scheduler = RecorderScheduler(voice)
    # One recorder worker owns every synchronous (and possibly fsyncing) recorder operation.
    recorder = RecorderHost(runtime.bus, client_views, scheduler=scheduler)
    wake = WakeService(runtime.bus, client_views)
    from .manager.live.warm import WarmPeer

    runtime.manager.live_warm_pool = WarmPeer(runtime.manager)
    terminal_service = TerminalService(runtime.store.db)
    from .file_watch import FileWatches

    runtime.bus.observers.append(worktrees.invalidate_event)
    file_watches = FileWatches(runtime.bus.apublish)
    push = PushService()
    pwa = PwaHost(runtime.bus)

    def push_session(session_id: str | None) -> SessionInfo | None:
        """A session's title and its root's, for a push notification (a deleted session is simply absent)."""
        if not session_id:
            return None
        session = runtime.store.session(session_id)
        if session is None:
            return None
        root = session
        seen: set[str] = set()
        while root.parent_id and root.id not in seen:
            seen.add(root.id)
            parent = runtime.store.session(root.parent_id)
            if parent is None:
                break
            root = parent
        return SessionInfo(id=session.id, title=session.title, root_id=root.id, root_title=root.title)

    def push_busy(root_id: str) -> bool:
        return runtime.session_busy(root_id)

    async def watch_push() -> None:
        try:
            async for event in runtime.bus.subscribe():
                push.observe(event, session=push_session, busy=push_busy)
        except asyncio.CancelledError:
            raise
        except Exception:
            logging.getLogger(__name__).exception("push watcher stopped")

    async def config_api(request: Request) -> Response:
        nonlocal config_revision
        async with config_lock:
            # Both GET and PATCH carry the platform reason: clients replace their config object on either response.
            reason = zmx_unavailable()
            if request.method == "GET":
                # The registry's reason when external workers cannot run here (Windows). `zmx_unavailable` is
                # the older key; clients that know the rename read `workers_unavailable`.
                return JSONResponse({**config.read(), "workers_unavailable": reason, "zmx_unavailable": reason})
            body = await _body(request)
            revision = body.get("expected_revision")
            set_values = body.get("set", {})
            unset = body.get("unset", [])
            if not isinstance(revision, str) or not isinstance(set_values, dict) or not isinstance(unset, list):
                raise TypeError("expected_revision must be a string, set an object, and unset an array")
            if not all(isinstance(key, str) for key in set_values) or not all(isinstance(key, str) for key in unset):
                raise ValueError("setting paths must be strings")
            try:
                result = config.patch(revision, set_values, unset)
            except ConfigConflict as exc:
                return JSONResponse({"error": str(exc), "code": "revision_conflict"}, status_code=409)
            config_revision = result["revision"]
            runtime.bus.publish("config.changed", {"revision": config_revision})
            await pwa.apply(bool(config.read()["values"]["pwa"]["enabled"]))
        # Outside the lock: stopping a server can take seconds.
        if any(key.startswith("lsp.") for key in (*set_values, *unset)):
            await reconcile_lsp()
        return JSONResponse({**result, "workers_unavailable": reason, "zmx_unavailable": reason})

    async def reconcile_lsp() -> None:
        if runtime._lsp_manager is not None:
            await runtime._lsp_manager.reconcile()

    async def publish_extension_problems() -> None:
        seen: set[str] = set()
        for path in [None, *(await project_paths(runtime))]:
            for problem in runtime.extensions(path).problems:
                if problem["path"] not in seen:
                    seen.add(problem["path"])
                    runtime.bus.publish("extension.failed", problem)

    def mcp_signature() -> str:
        servers = config.mcp_servers()
        modes = config.mcp_modes()
        return hashlib.sha256(json.dumps([servers, modes], sort_keys=True, default=str).encode()).hexdigest()[:16]

    async def watch_config() -> None:
        nonlocal config_revision
        def stamps(paths: list[str]) -> tuple[Any, Any, Any]:
            return (agents_module.fingerprint(paths), extensions_module.fingerprint(paths),
                    skills_module.fingerprint([None, *paths]))

        paths = await project_paths(runtime)
        agent_stamp, tool_stamp, skill_stamp = stamps(paths)  # baseline: before anything can change under it
        mcp_stamp = mcp_signature()
        while True:
            await asyncio.sleep(2)
            paths = await project_paths(runtime)
            agents_now, tools_now, skills_now = await asyncio.to_thread(stamps, paths)
            stamp = agents_now
            if stamp != agent_stamp:
                agent_stamp = stamp
                runtime.bus.publish("agents.changed", {})
            stamp = tools_now
            if stamp != tool_stamp:
                tool_stamp = stamp
                runtime.bus.publish("extensions.changed", {})
                await publish_extension_problems()
            stamp = skills_now
            if stamp != skill_stamp:
                skill_stamp = stamp
                runtime.bus.publish("skills.changed", {})
            signature = mcp_signature()
            if signature != mcp_stamp:
                mcp_stamp = signature
                runtime.bus.publish("mcp.changed", {})  # running sessions keep their servers; new ones use these
            async with config_lock:
                revision = config.read()["revision"]
                if revision != config_revision:
                    runtime.bus.publish("config.changed", {"revision": revision})
                    config_revision = revision
                    await pwa.apply(bool(config.read()["values"]["pwa"]["enabled"]))

    login_tasks: dict[str, asyncio.Task[None]] = {}
    login_states: dict[str, dict[str, Any]] = {}

    async def cancel_login(provider: str) -> None:
        task = login_tasks.pop(provider, None)
        if task is not None:
            task.cancel()
            with suppress(asyncio.CancelledError):
                await task

    def publish_account(account: accounts.Account, action: str) -> None:
        runtime.bus.publish("provider.account", {"provider": account.id, "base": account.base,
                                                 "label": account.label, "action": action})

    async def provider_login(request: Request) -> Response:
        provider = request.path_params["id"]
        account = None
        if provider not in SIGN_INS:
            account = accounts.get(provider)
            if account is None or account.state == "removed":
                raise NotFound(f"unknown provider {provider}")
        base = account.base if account else provider
        if request.method == "GET":
            return JSONResponse(login_states.get(provider, {"status": "idle"}))
        if request.method == "DELETE":
            await cancel_login(provider)
            dropped = account is not None and await asyncio.to_thread(accounts.drop_pending, provider)
            if not dropped:
                hub.forget(provider)
                await asyncio.to_thread(hub.sign_out, provider)
            login_states.pop(provider, None)
            runtime.bus.publish("provider.login", {"provider": provider, "status": "signed_out"})
            if dropped:
                publish_account(account, "removed")
            return Response(status_code=204)
        auth = sign_in_for(provider)
        body = await _body(request)
        if provider in login_tasks and not login_tasks[provider].done():
            raise Busy(f"{provider} sign-in already running")
        method = body.get("method", "device" if "device" in auth.methods else auth.methods[0])
        if method not in auth.methods:
            raise ValueError(f"{provider} sign-in methods are {', '.join(auth.methods)}")

        async def finish(state: dict[str, Any]) -> None:
            """Credentials are stored: the account exists before anyone hears `connected`."""
            hub.forget(provider)  # no token of an earlier sign-in survives
            if account is not None:
                try:
                    await asyncio.to_thread(accounts.activate, provider)
                except Exception:  # noqa: BLE001 - whatever failed, keep no credentials for it
                    with suppress(Exception):
                        await asyncio.to_thread(hub.sign_out, provider)
                    state.update(status="failed", message="Could not add the account; retry.",
                                 verification_uri=None, user_code=None)
                    return
            state.update(status="connected", message=None, verification_uri=None, user_code=None)

        if method == "api_key":
            key = body.get("api_key")
            if not isinstance(key, str):
                raise TypeError("api_key must be a string")
            try:
                await asyncio.to_thread(auth.set_key, key)
            except AuthError as exc:
                raise ValueError(str(exc)) from exc
            state = {"provider": provider}
            await finish(state)
            state = {k: v for k, v in state.items() if v is not None}
            login_states[provider] = state
            runtime.bus.publish("provider.login", state)
            return JSONResponse(state)
        state = {"provider": provider, "status": "pending", "message": None}
        login_states[provider] = state

        def notify(message: str) -> None:
            state["message"] = message
            # Device flows say "Open <url> and enter code <code>"; browser flows
            # say "Open <url> to sign in to ChatGPT.". Clients show both parts.
            found = re.search(r"Open (https?://\S+) and enter code (\S+)", message)
            if found:
                state["verification_uri"], state["user_code"] = found.group(1), found.group(2)
            else:
                found = re.search(r"(https?://\S+)", message)
                if found:
                    state["verification_uri"] = found.group(1).rstrip(".,;")
            runtime.bus.publish("provider.login", dict(state))

        def handoff(url: str) -> bool:
            # The daemon never launches a browser: the client opens the URL.
            notify(f"Open {url} to sign in to {'Claude' if base == 'claude' else 'ChatGPT'}.")
            return True

        async def run() -> None:
            try:
                if method == "browser" or (base == "claude" and method == "browser-long"):
                    await auth.login(method, notify=notify, browser_open=handoff)
                else:
                    await auth.login(method, notify=notify)
            except asyncio.CancelledError:
                raise
            except AuthError as exc:
                state.update(status="failed", message=str(exc), verification_uri=None, user_code=None)
            except OSError as exc:
                message = "Sign-in failed; retry or use the local login command."
                if exc.errno == errno.EADDRINUSE and base in LOGIN_PORTS:
                    other = "try the device code" if base == "codex" else "finish or cancel it and retry"
                    message = f"Port {LOGIN_PORTS[base]} is in use (another sign-in may be running); {other}."
                state.update(status="failed", verification_uri=None, user_code=None, message=message)
            except Exception:  # noqa: BLE001 - never leak provider failures or credentials
                state.update(status="failed", message="Sign-in failed; retry or use the local login command.",
                             verification_uri=None, user_code=None)
            else:
                await finish(state)
            runtime.bus.publish("provider.login", dict(state))

        login_tasks[provider] = asyncio.create_task(run())
        return JSONResponse(dict(state), status_code=202)

    runtime.browser.ext.core_url = url
    perf = runtime.perf
    perf.watch_lock("store lock", runtime._store._lock)

    def route(handler: Handler) -> Handler:
        async def inner(request: Request) -> Response:
            try:
                return await handler(request)
            except Forbidden as exc:
                return JSONResponse({"error": str(exc), "code": "not_holder"}, status_code=403)
            except (NotFound, InputNotFound) as exc:
                return _error(404, str(exc))
            except (Busy, InputBusy) as exc:
                return _error(409, str(exc))
            except Conflict as exc:
                payload: dict[str, Any] = {"error": str(exc)}
                if exc.code:
                    payload["code"] = exc.code
                if exc.payload:
                    payload.update(exc.payload)
                return JSONResponse(payload, status_code=409)
            except git_ops.GitError as exc:
                payload: dict[str, Any] = {"error": str(exc)}
                if exc.code:
                    payload["code"] = exc.code
                return JSONResponse(payload, status_code=exc.status_code)
            except CursorError as exc:
                payload = exc.payload(runtime.store)
                return JSONResponse(payload, status_code=exc.status,
                                    headers={"x-nexus-log-generation": payload["generation"]})
            except ToolError as exc:
                return _error(400, str(exc))
            except (ProviderError, AuthError, CredentialError, OneshotError) as exc:
                return _error(502, str(exc))
            except (ValueError, KeyError, TypeError) as exc:
                return _error(400, str(exc))

        def replay(entry: dict[str, Any]) -> Response:
            headers = {"idempotent-replayed": "true", "idempotency-key": entry["key"],
                       "cache-control": "no-store"}
            body = entry.get("body")
            status = entry.get("status") or 200
            if body is None:
                return Response(status_code=status, headers=headers)
            return JSONResponse(body, status_code=status, headers=headers)

        async def wrapped(request: Request) -> Response:
            if token:
                given = request.headers.get("authorization", "").removeprefix("Bearer ")
                if request.url.path == "/api/event":
                    given = given or request.query_params.get("token", "")
                if not hmac.compare_digest(given, token):
                    return _error(401, "missing or wrong token (see daemon.json)")
            try:
                key = _idempotency_key(request)
                # The recorder has its own create idempotency and natural idempotency for chunks/stop/delete;
                # journalling a create response would persist its raw lease/recovery tokens in `nexus.db`.
                if (key is None or request.method not in _MUTATING
                        or _is_recorder_path(request.url.path) or _is_wake_path(request.url.path)):
                    return await inner(request)
                raw = await request.body()
                if len(raw) > _body_limit(request):
                    raise ValueError("request body too large")
                fingerprint = _fingerprint(request, raw)
                async with runtime.mutation_lock(key):
                    entry = runtime.replay_mutation(key, fingerprint)
                    if entry is not None:
                        return replay(entry)
                    if request.url.path.endswith(_KEYED):
                        request.state.mutation = {
                            "key": key, "fingerprint": fingerprint,
                            "operation": "prompt" if request.url.path.endswith("/prompt") else "continue",
                            "target": request.url.path, "state": "accepted", "status": 202,
                            "body": {"status": "busy", "idempotency_key": key},
                        }
                    keyed_turn = request.url.path.endswith(_KEYED)
                    if not keyed_turn:
                        # Intent must precede *every* mutation, including ordinary
                        # SQLite changes whose helpers commit independently. A
                        # crash in the response-journal gap is unknown, never a
                        # license to repeat a create/delete or release a wait twice.
                        runtime.begin_external_mutation(
                            key, fingerprint, f"{request.method} {request.url.path}", request.url.path)
                    response = await inner(request)
                    if not keyed_turn:
                        payload = _json_payload(response)
                        resource = payload.get("id", payload.get("path")) if isinstance(payload, dict) else None
                        runtime.finish_external_mutation(
                            key, status=response.status_code, body=payload, resource=resource)
                    return response
            except Conflict as exc:
                payload = {"error": str(exc)}
                if exc.code:
                    payload["code"] = exc.code
                if exc.payload:
                    payload.update(exc.payload)
                return JSONResponse(payload, status_code=409)
            except git_ops.GitError as exc:
                payload = {"error": str(exc)}
                if exc.code:
                    payload["code"] = exc.code
                return JSONResponse(payload, status_code=exc.status_code)
            except (ValueError, TypeError) as exc:
                return _error(400, str(exc))

        name = handler.__name__

        async def timed(request: Request) -> Response:
            trace = (request.headers.get("x-nexus-trace") or "")[:64] or None
            started = perf.begin(name, trace)
            try:
                response = await wrapped(request)
            except BaseException:
                perf.end(started, method=request.method, status=500, size=None)
                raise
            body = getattr(response, "body", None)
            entry = perf.end(started, method=request.method, status=response.status_code,
                             size=len(body) if isinstance(body, (bytes, bytearray)) else None)
            response.headers["server-timing"] = f"app;dur={entry['ms']}, cpu;dur={entry['cpu_ms']}"
            if trace is not None:
                response.headers["x-nexus-trace"] = trace
            return response
        return timed

    p = lambda request, name: request.path_params[name]

    async def perf_report(request: Request) -> Response:
        return JSONResponse(perf.json())

    async def info(request: Request) -> Response:
        generation = runtime.store.log_generation()
        disk = await asyncio.to_thread(code_on_disk)
        head, floor, retention_status = await runtime.read(
            lambda: (runtime.store.log_head(), runtime.store.log_floor(), runtime.retention.metrics()))
        folders = request.query_params.get("disk_folders", "").lower() in ("1", "true", "yes")
        return JSONResponse({
            "name": "nexus", "version": VERSION, "api_version": API_VERSION, "code": code_fingerprint,
            "code_disk": disk, "stale": disk != code_fingerprint,
            "pid": os.getpid(), "home": str(home()), "url": url,
            "disk": await diskspace.status(include_folders=folders),
            "log": {"generation": generation, "head": head, "head_cursor": format_cursor(generation, head),
                    "floor": floor,
                    "floor_cursor": format_cursor(generation, floor)},
            "retention": asdict(runtime.retention.settings),
            "retention_status": retention_status,
            "retry": {"max_attempts": runtime.retry_policy.max_attempts,
                      "base_delay": runtime.retry_policy.base_delay,
                      "max_wait": runtime.retry_policy.max_wait,
                      "max_elapsed": runtime.retry_policy.max_elapsed},
            "idempotency": {"header": "Idempotency-Key", "max_length": IDEMPOTENCY_MAX,
                            "lifetime_seconds": runtime.mutation_lifetime},
        })

    async def restart(request: Request) -> Response:
        """Replace this daemon with the code on disk, after the client confirms running turns.

        The answer goes out first; `daemon.spawn_restart` then SIGTERMs this
        process and starts a fresh background daemon on the same home and port.
        Clients reconnect by themselves and resync on the new pid.
        """
        from . import daemon

        body: dict[str, Any] = {}
        with suppress(ValueError, TypeError):
            body = await request.json()
        force = bool(body.get("force"))
        running = await runtime.read(runtime.store.running_turns)
        if running and not force:
            raise Conflict(
                f"{len(running)} turn{'s are' if len(running) != 1 else ' is'} running; restarting interrupts "
                f"{'them' if len(running) != 1 else 'it'}",
                code="turns_running", payload={"turns": len(running)},
            )
        asyncio.get_running_loop().call_later(0.2, daemon.spawn_restart)
        return JSONResponse({"restarting": True, "interrupted": len(running)}, status_code=202)

    def sign_in(provider: str, account_id: str) -> dict[str, Any]:
        """How a client connects this provider: its methods and, for a pasted key,
        where to get one, its variable and whether the key in use is stored or
        from the environment. `browser` is a local loopback flow: the daemon
        starts the callback server and hands the URL to the client to open."""
        kind = SIGN_INS.get(provider)
        if kind is None:
            return {"methods": []}
        extra = account_id != provider
        out: dict[str, Any] = {"methods": list(sign_in_for(account_id).methods if extra else kind.methods)}
        if issubclass(kind, ApiKeyAuth):
            try:
                source = sign_in_for(account_id).key_source()
            except Exception:
                if not extra:
                    raise
                source = None
            out |= {"key_hint": kind.hint, "key_env": None if extra else kind.env, "key_source": source}
        if provider == "claude":
            out["note"] = ("Experimental direct OAuth.\nNexus stores and refreshes its own tokens." if extra else
                           "Experimental direct OAuth.\nBrowser login: Nexus stores and refreshes its own tokens.\nOtherwise: CLAUDE_CODE_OAUTH_TOKEN, then the CLI profile.\nCLI tokens are read-only; no Keychain access.")
        return out

    def provider_rows() -> list[dict[str, Any]]:
        """Every provider and, after it, its extra accounts. Reads credentials: run off the loop."""
        live = set(connected())  # may run the Claude CLI (cached)

        def row(info: Any, account_id: str, label: str, number: int) -> dict[str, Any]:
            return {"id": account_id, "label": label, "dialect": info.dialect, "base_url": info.base_url,
                    "catalog": info.catalog_id, "base": info.id, "account": number, "state": "active",
                    "connected": account_id in live, "verified": info.verified}

        rows = []
        for i in PROVIDERS.values():
            rows.append(row(i, i.id, i.label, 1) | sign_in(i.id, i.id))
            rows += [row(i, a.id, a.label, a.number) | {"state": a.state} | sign_in(i.id, a.id) for a in hub.extras(i.id)]
        return rows + [row(i, i.id, i.label, 1) | {"verified": False, "methods": [], "zmx": True}
                       for i in zmx_visible().values()]

    async def providers(request: Request) -> Response:
        return JSONResponse(await asyncio.to_thread(provider_rows))

    async def provider_account(request: Request) -> Response:
        provider = request.path_params["id"]
        other = provider in ("mock", "claude-code", "agy")
        if request.method == "POST":
            if provider not in SIGN_INS:
                if other or accounts.get(provider):
                    raise ValueError(f"accounts are added to a provider, not to {provider}")
                raise NotFound(f"unknown provider {provider}")
        else:
            if other or provider in PROVIDERS:
                raise ValueError(f"{provider} is not an extra account")
            account = accounts.get(provider)
            if account is None or account.state == "removed":
                raise NotFound(f"unknown account {provider}")
        if request.method == "DELETE":
            await cancel_login(provider)
            await asyncio.to_thread(accounts.remove, provider)
            await cancel_login(provider)  # one started while the account was being removed
            login_states.pop(provider, None)
            publish_account(account, "removed")
            return Response(status_code=204)
        label = (await _body(request)).get("label")
        if not isinstance(label, str) and not (label is None and request.method == "POST"):
            raise TypeError("label must be a string")
        if request.method == "POST":
            account = await asyncio.to_thread(accounts.create, provider, label)
        else:
            account = await asyncio.to_thread(accounts.rename, provider, label)
        publish_account(account, "added" if request.method == "POST" else "renamed")
        row = next(r for r in await asyncio.to_thread(provider_rows) if r["id"] == account.id)
        return JSONResponse(row, status_code=201 if request.method == "POST" else 200)

    async def provider_limits(request: Request) -> Response:
        if request.method == "POST":
            return JSONResponse(await usage_cache.refresh())
        return JSONResponse(usage_cache.snapshot())

    async def session_usage_totals(request: Request) -> Response:
        sid = p(request, "id")
        return JSONResponse(await runtime.read_session(sid, lambda: runtime.store.session_usage(sid)))

    async def models(request: Request) -> Response:
        data, source = await catalog.load()
        wanted = request.query_params.get("provider")
        pids = [pid for pid in await asyncio.to_thread(connected) if not wanted or pid == wanted]
        listed = await asyncio.gather(*(catalog.list_models(data, pid) for pid in pids))
        # External-worker models keep `zmx: true` as the API flag; clients list them in subagent pools only,
        # never in a root picker.
        out = [to_json(m) | {"ref": m.ref, "provider_label": accounts.label_of(pid), "provider_base": accounts.base_of(pid)}
               | ({"zmx": True} if pid in ("claude-code", "agy") else {})
               for pid, models in zip(pids, listed, strict=True) for m in models]
        out.sort(key=lambda m: (_version(m["name"]), m.get("released") or ""), reverse=True)
        return JSONResponse({"source": source, "models": out})

    async def last_model(request: Request) -> Response:
        """Read model preferences, independently of the agent's configured model."""
        if request.method == "POST":
            body = await _body(request)
            agent, model = body.get("agent"), body.get("model")
            if not isinstance(agent, str) or not agent.strip() or not isinstance(model, str) or not model.strip():
                raise ValueError("agent and model are required")
            if "effort" in body:
                effort = body["effort"]
                if not isinstance(effort, str):
                    raise ValueError("effort must be a string")
            runtime.remember_model(agent, model)
            runtime.remember_agent(agent)
            if "effort" in body:
                runtime.remember_effort(agent, effort, model)
            return JSONResponse({"model": model, "source": "agent"})
        query = request.query_params
        ref, source = runtime.remembered_model(query.get("agent"))
        return JSONResponse({"model": ref, "source": source})

    async def draft_agent(request: Request) -> Response:
        """The agent a new-session draft starts with: the last one selected for a root session."""
        return JSONResponse({"agent": runtime.remembered_agent(agent_project_path(request))})

    def agent_json(agent: Any, *, prompt: bool, found: Any, values: dict[str, Any] | None = None) -> dict[str, Any]:
        data = {k: getattr(agent, k) for k in ("name", "description", "source", "path", "mode", "color", "model", "effort", "tools", "steps")}
        data["permission"] = dict(agent.permission)
        data.update(agent_overrides.catalog_fields(agent.name))
        if delegates := found.delegates(agent):
            data["delegates"] = delegates  # clients warn while one has no model (docs/agents.md)
        if agent.mode in ("subagent", "all"):
            data["subagent"] = runtime.subagent_models(agent, values)  # pool, fallbacks and what an empty pool uses
        return data | ({"prompt": agent.prompt} if prompt else {})

    def agent_project_path(request: Request) -> str | None:
        if request.query_params.get("project"):
            return runtime.project(request.query_params["project"]).path
        if request.query_params.get("directory"):
            return runtime.open_project(request.query_params["directory"]).path
        return None

    async def agent_list(request: Request) -> Response:
        found = runtime.agents(agent_project_path(request))
        values = config.read()["values"]
        return JSONResponse({"agents": [agent_json(a, prompt=False, found=found, values=values) for a in found.agents.values()],
                             "problems": found.problems})

    async def extension_list(request: Request) -> Response:
        found = runtime.extensions(agent_project_path(request))
        tools = [{"name": t.name, "description": t.description, "scope": t.scope, "path": t.path,
                  "sha256": t.sha256, "timeout": t.timeout} for t in found.tools.values()]
        return JSONResponse({"tools": tools, "problems": found.problems})

    def skill_json(skill: skills_module.Skill) -> dict[str, Any]:
        return {"name": skill.name, "description": skill.description, "scope": skill.scope, "path": skill.path,
                "sha256": skill.sha256, "allowed_tools": list(skill.allowed_tools), "warnings": list(skill.warnings)}

    async def skill_list(request: Request) -> Response:
        found = runtime.skills(agent_project_path(request))
        return JSONResponse({"skills": [skill_json(s) for s in found.skills.values()], "problems": found.problems})

    async def skill_target(body: dict[str, Any], source: skills_install.Source | None) -> tuple[str, Path]:
        scope = body.get("scope") or (source.scope if source else None)
        project_path = None
        if body.get("project"):
            project_path = runtime.project(body["project"]).path
        elif body.get("directory"):
            project_path = runtime.open_project(body["directory"]).path
        return str(scope), skills_install.destination(str(scope), project_path)

    async def skill_preview(request: Request) -> Response:
        body = await _body(request)
        try:
            source = skills_install.parse(str(body.get("source") or ""))
            scope, dest = await skill_target(body, source)
            held = await skills_install.stage(source)
        except skills_install.LearnError as exc:
            raise ValueError(str(exc)) from exc
        return JSONResponse({"fetch_id": held.id, "source": source.label, "scope": scope, "problems": held.problems,
                             "requested": list(source.skills),
                             "found": skills_install.preview(held, dest)})

    async def skill_install(request: Request) -> Response:
        body = await _body(request)
        overwrite = bool(body.get("overwrite"))
        session_id = body.get("session")
        if session_id is not None and (not isinstance(session_id, str) or not session_id):
            raise ValueError("session must be a session id")
        if session_id is not None:
            runtime.session(session_id)  # a bad id fails before anything is copied
        try:
            if body.get("fetch_id"):
                held = skills_install.staged(str(body["fetch_id"]))
                scope, dest = await skill_target(body, held.source)
                names = body.get("skills")
                if names is not None and (not isinstance(names, list) or not all(isinstance(n, str) for n in names)):
                    raise ValueError("skills must be a list of names")
                if names is not None and not names:
                    raise ValueError("choose at least one skill")
                result = await skills_install.install_staged(held, dest, names, overwrite=overwrite)
                skills_install.release(held.id)  # a failed install keeps the fetch, so the user can choose again
            else:
                source = skills_install.parse(str(body.get("source") or ""))
                scope, dest = await skill_target(body, source)
                result = await skills_install.learn(source, dest, overwrite=overwrite)
        except skills_install.LearnError as exc:
            raise ValueError(str(exc)) from exc
        runtime.bus.publish("skills.changed", {})
        if session_id is not None:
            runtime.announce_skills_added(session_id, [item["name"] for item in result["installed"]],
                                          str(dest.resolve()))
        return JSONResponse(result | {"scope": scope})

    async def skill_one(request: Request) -> Response:
        found = runtime.skills(agent_project_path(request))
        skill = found.skills.get(p(request, "name"))
        if skill is None:
            raise NotFound(f"no skill {p(request, 'name')}")
        content = Path(skill.path).read_text(encoding="utf-8")
        parsed = skills_module.frontmatter.parse(content.encode("utf-8"))
        return JSONResponse(skill_json(skill) | {
            "body": parsed.body, "content": content, "extra": parsed.extra,
            "children": [entry.name + ("/" if not entry.is_symlink() and entry.is_dir() else "")
                         for entry in sorted(Path(skill.directory).iterdir(), key=lambda entry: entry.name)
                         if entry.name != "SKILL.md"],
            "files": skills_module.resources.listing(skill.directory)})

    async def skill_reveal(request: Request) -> Response:
        """Show a skill's SKILL.md in the system file manager on the machine Core runs on (loopback only)."""
        from nexus import files
        peer = request.client
        if peer is None or not _loopback(peer.host) or _proxied(request.headers):
            return _error(403, "Open location only works from the machine Core runs on")
        found = runtime.skills(agent_project_path(request))
        skill = found.skills.get(p(request, "name"))
        if skill is None:
            raise NotFound(f"no skill {p(request, 'name')}")
        path = await asyncio.to_thread(files.reveal_in_file_manager, Path(skill.directory), Path(skill.path).name)
        return JSONResponse({"path": path})

    async def voice_status(request: Request) -> Response:
        from .voice import status as voice_status_module
        result = await asyncio.to_thread(voice_status_module.status)
        stt = result["stt"]
        if voice.downloading:
            stt.update(state="downloading", error=None)
        elif voice.error is not None:
            stt.update(state="error", error=voice.error)
        elif voice.loaded and stt["state"] != "unsupported":
            stt.update(state="loaded", error=None)
        tts = result["tts"]
        job = tts_job["task"]
        if job is not None and not job.done():
            tts.update(state="downloading", error=None)
        elif tts_job["error"] is not None and tts["state"] == "absent":
            tts.update(state="error", error=tts_job["error"])
        return JSONResponse(result)

    def voice_error(exc: VoiceError) -> JSONResponse:
        status = 409 if exc.code in {"voice_busy", "voice_model_not_cached"} else 422
        return JSONResponse({"error": str(exc), "code": exc.code}, status_code=status)

    async def voice_transcribe(request: Request) -> Response:
        raw = await request.body()
        if len(raw) > MAX_WAV_BYTES:
            return JSONResponse({"error": "audio exceeds the 60 minute limit", "code": "voice_too_long"}, status_code=413)
        partial_value = request.query_params.get("partial")
        if partial_value not in (None, "0", "1"):
            return _error(400, "partial must be 0 or 1")
        try:
            parse_wav(raw)
            result = await voice.transcribe(raw, partial=partial_value == "1")
        except VoiceAudioError as exc:
            status = 413 if exc.code == "voice_too_long" else 400
            return JSONResponse({"error": str(exc), "code": exc.code}, status_code=status)
        except VoiceError as exc:
            return voice_error(exc)
        return JSONResponse({"text": result.text})

    async def voice_stt_prepare(request: Request) -> Response:
        try:
            await voice.prepare()
        except VoiceError as exc:
            return voice_error(exc)
        return JSONResponse({"state": "loaded"})

    async def voice_stt_download(request: Request) -> Response:
        try:
            state = await voice.start_download(lambda data: runtime.bus.publish("voice.progress", data))
        except VoiceError as exc:
            return voice_error(exc)
        return JSONResponse(state, status_code=202)

    speech = SpeechService()

    async def warm_wake_speech() -> None:
        speech_config = config.read()["values"]["speech"]
        try:
            await speech.warm(speech_config["tts_model"], speech_config.get("voice", "default"))
        except SpeechError:
            pass
        except Exception:
            logging.getLogger(__name__).warning("wake TTS warm failed", exc_info=True)

    wake_loop: asyncio.AbstractEventLoop | None = None
    wake_warm_tasks: set[asyncio.Task[None]] = set()

    async def warm_wake_stt() -> None:
        try:
            await voice.prepare()
        except Exception as exc:  # noqa: BLE001 - STT may be busy or downloading; the turn still loads it
            logging.getLogger(__name__).warning("wake STT warm failed: %s", type(exc).__name__)

    async def warm_wake_brain() -> None:
        try:
            from .manager.live.cascade_brain import CascadeBrain, llm_config_from_settings

            settings = config.read()["values"]["manager"]
            brain = CascadeBrain(config=llm_config_from_settings(settings), delegate=lambda *_: None)
            await brain.warm()
        except Exception as exc:  # noqa: BLE001 - remote cascade LLM may be down
            logging.getLogger(__name__).warning("wake brain warm failed: %s", type(exc).__name__)

    def schedule_wake_warm(coro: Any) -> None:
        task = asyncio.get_running_loop().create_task(coro)
        wake_warm_tasks.add(task)
        task.add_done_callback(wake_warm_tasks.discard)

    def apply_wake_hold(held: bool) -> None:
        speech.set_wake_hold(held)
        if not held:
            return
        schedule_wake_warm(warm_wake_speech())
        schedule_wake_warm(warm_wake_stt())
        schedule_wake_warm(warm_wake_brain())

    def on_wake_hold(held: bool) -> None:
        nonlocal wake_loop
        loop = wake_loop
        if loop is None:
            try:
                loop = asyncio.get_running_loop()
            except RuntimeError:
                return
            wake_loop = loop
        try:
            loop.call_soon_threadsafe(apply_wake_hold, held)
        except RuntimeError:
            pass

    wake.set_hold_callback(on_wake_hold)

    async def wake_acknowledge() -> Response:
        values = config.read()["values"]
        phrases = values["wake"]["acknowledgements"]
        if not phrases:
            return Response(status_code=204)
        phrase = wake.pick_acknowledgement(phrases)
        try:
            stream = await speech.speak(
                phrase, values["speech"]["tts_model"], values["speech"].get("voice", "default"))
        except SpeechError:
            return Response(status_code=204)
        return StreamingResponse(stream, media_type="audio/wav", headers={
            "cache-control": "no-store",
            "X-Nexus-Ack-Text": phrase.encode("latin-1", "replace").decode("latin-1"),
        })

    async def voice_speak(request: Request) -> Response:
        body = await _body(request)
        preview = body.get("preview") is True
        manager_text = not preview and "session_id" not in body and "text" in body
        if preview:
            # Settings > Voice: a made-up sentence in the chosen voice, so the user hears the assistant.
            from .voice.voices import preview_sentence
            text = preview_sentence()
        elif manager_text:
            # The Manager's sentences: holder only, redacted, bounded. Waits briefly for the previous sentence
            # to finish instead of answering 409, so a client may ask for the next one while one still plays.
            runtime.manager.require_holder(_view_text(body.get("stream_id"), "stream_id") or "")
            text = body.get("text")
            if not isinstance(text, str) or not text.strip():
                raise ValueError("text must be a non-empty string")
            text = redact(text).strip()
            if len(text) > MAX_SPEAK_CHARS:
                return JSONResponse({"error": f"text is {len(text)} characters; the limit is {MAX_SPEAK_CHARS}",
                                     "code": "speech_text_too_long"}, status_code=422)
            for _ in range(200):
                if not speech.busy:
                    break
                runtime.manager.require_holder(body["stream_id"])
                await asyncio.sleep(0.05)
        else:
            sid = str(body.get("session_id", ""))
            runtime.session(sid)
        try:
            if not manager_text and not preview:
                text = final_answer(runtime.store, sid)
            values = config.read()["values"]
            stream = await speech.speak(text, values["speech"]["tts_model"], values["speech"].get("voice", "default"))
        except SpeechError as exc:
            status = 409 if exc.code in ("speech_busy", "speech_turn_active") else 404 if exc.code == "speech_no_answer" else 422
            return JSONResponse({"error": str(exc), "code": exc.code}, status_code=status)
        return StreamingResponse(stream, media_type="audio/wav", headers={"cache-control": "no-store"})

    async def voice_speak_stop(request: Request) -> Response:
        return JSONResponse({"stopped": speech.stop()})

    tts_job: dict[str, Any] = {"task": None, "error": None}

    async def voice_tts_download(request: Request) -> Response:
        from .voice import download as voice_download
        from .voice import status as voice_status_module
        task = tts_job["task"]
        if task is not None and not task.done():
            return JSONResponse({"state": "downloading"}, status_code=202)
        repo = config.read()["values"]["speech"]["tts_model"]
        spec = voice_status_module._chosen(voice_status_module.TTS, repo)["repos"][0]

        async def run() -> None:
            runtime.bus.publish("voice.progress", {"target": "tts", "state": "downloading", "repo": repo})
            try:
                await asyncio.to_thread(voice_download.download_tts, spec[0], spec[1], spec[2])
                tts_job["error"] = None
                runtime.bus.publish("voice.progress", {"target": "tts", "state": "ready", "repo": repo})
            except Exception as exc:  # noqa: BLE001
                tts_job["error"] = f"{type(exc).__name__}: {exc}"[:300]
                runtime.bus.publish("voice.progress", {"target": "tts", "state": "error", "repo": repo, "error": tts_job["error"]})

        tts_job["task"] = asyncio.create_task(run())
        return JSONResponse({"state": "downloading"}, status_code=202)

    async def voice_remove(request: Request) -> Response:
        from .voice import download as voice_download
        from .voice import status as voice_status_module
        target = p(request, "target")
        if target not in ("stt", "tts"):
            raise NotFound(f"no voice model {target}")
        task = tts_job["task"]
        if voice.downloading or (target == "tts" and task is not None and not task.done()):
            raise Busy("a download is running")
        if target == "tts":
            if speech.busy:
                raise Busy("speech is playing")
            speech.unload()
            repo = config.read()["values"]["speech"]["tts_model"]
        else:
            await voice.unload()
            repo = config.read()["values"]["voice"]["stt_model"]
        freed = voice_download.remove(repo)
        return JSONResponse({"repo": repo, "freed": freed, **voice_status_module.status()[target]})

    async def browser_status(request: Request) -> Response:
        from . import browser as browser_control
        from . import browser_install, browser_launcher
        always_allow = bool(ConfigFile().read()["values"]["browser"]["always_allow_user"])
        body = await asyncio.to_thread(browser_control.requirements, always_allow)
        body["engine"] = await asyncio.to_thread(browser_launcher.engine_status)
        body["install"] = browser_install.status()
        try:
            body["profile"] = str(browser_install.profile_dir())
        except Exception:  # noqa: BLE001 - an unclaimed home reports no profile
            body["profile"] = None
        body["window"] = runtime.browser.window()
        body["extension"] = runtime.browser.extension
        body["extension_connected"] = runtime.browser.ext.connected
        return JSONResponse(body)

    async def session_browser(request: Request) -> Response:
        sid = p(request, "id")
        runtime.session(sid)
        return JSONResponse(runtime.browser_state(sid))

    async def session_image(request: Request) -> Response:
        """Serve a local image a session's own messages reference by markdown `src` (outside the root-confined file API)."""
        session = runtime.session(p(request, "id"))
        src = request.query_params.get("src", "")
        if not src:
            raise ValueError("src is required")
        text = src[7:] if src.lower().startswith("file://") else src
        text = unquote(text)
        if re.match(r"^[A-Za-z][A-Za-z0-9+.\-]+:", text):
            raise ValueError("only local image paths are served")
        if "\0" in text:
            raise ValueError("invalid src")
        base = Path(session.directory or runtime.project(session.project_id).path)
        target = Path(os.path.normpath(Path(text).expanduser() if text.startswith("~") else base / text))

        def referenced() -> bool:
            rows = runtime.store.db.execute("select parts from message where session_id = ?", (session.id,))

            def has(node: Any) -> bool:
                if isinstance(node, str):
                    return src in node
                if isinstance(node, list):
                    return any(has(item) for item in node)
                if isinstance(node, dict):
                    return any(has(item) for item in node.values())
                return False

            for row in rows:
                if has(json.loads(row["parts"])):
                    return True
            return False

        if not await asyncio.to_thread(referenced):
            return _error(403, "src is not referenced by this session's messages")
        media_type = {".png": "image/png", ".jpg": "image/jpeg", ".jpeg": "image/jpeg", ".gif": "image/gif",
                      ".webp": "image/webp"}.get(target.suffix.lower())
        if media_type is None:
            return _error(415, "only png, jpg, jpeg, gif and webp images are served")
        try:
            fd = await asyncio.to_thread(os.open, target, os.O_RDONLY | getattr(os, "O_NONBLOCK", 0))
        except OSError as exc:
            if isinstance(exc, FileNotFoundError | NotADirectoryError):
                raise NotFound("image not found") from exc
            raise ValueError(f"cannot open image: {exc.strerror}") from exc
        info = os.fstat(fd)
        if not stat_module.S_ISREG(info.st_mode):
            os.close(fd)
            raise ValueError("not a regular file")
        if info.st_size > 64 * 1024 * 1024:
            os.close(fd)
            return _error(413, "image exceeds 64 MiB")

        async def body() -> AsyncIterator[bytes]:
            try:
                while chunk := await asyncio.to_thread(os.read, fd, 65536):
                    yield chunk
            finally:
                os.close(fd)

        return StreamingResponse(body(), media_type=media_type, headers={
            "content-length": str(info.st_size), "x-content-type-options": "nosniff",
            "cache-control": "private, max-age=60", "content-security-policy": "sandbox"})

    async def session_browser_chrome(request: Request) -> Response:
        runtime.revoke_chrome(p(request, "id"))
        return Response(status_code=204)

    async def browser_install(request: Request) -> Response:
        from . import browser_install as installer
        try:
            result = installer.start(lambda data: runtime.bus.publish("browser.install", data))
        except installer.Busy as exc:
            return _error(409, str(exc))
        return JSONResponse(result, status_code=202)

    async def browser_clear(request: Request) -> Response:
        from . import browser as browser_control
        try:
            await runtime.browser.clear_profile()
        except browser_control.BrowserBusy as exc:
            return _error(409, str(exc))
        return Response(status_code=204)

    async def browser_viewer(request: Request) -> Response:
        peer = request.client
        if peer is None or not _loopback(peer.host) or _proxied(request.headers):
            return _error(404, "browser viewer is only available locally")
        info = runtime.browser.viewer()
        if info is None:
            return _error(404, "no live browser viewer is available")
        return JSONResponse(info)

    async def browser_client(request: Request) -> Response:
        """A local Rune app says it can show browser tabs on its event stream (plan 67 §4.2)."""
        peer = request.client
        if peer is None or not _loopback(peer.host) or _proxied(request.headers):
            return _error(404, "browser clients are only available locally")
        body = await _body(request)
        stream_id = _view_text(body.get("stream_id"), "stream_id", required=True) or ""
        if not client_views.has_stream(stream_id):
            return _error(409, "the event stream is not connected")
        await runtime.browser.register_viewer_client(stream_id)
        return Response(status_code=204)

    async def browser_show(request: Request) -> Response:
        from . import browser as browser_control
        body = await _body(request)
        tab = body.get("tab")
        if tab is not None and not isinstance(tab, str):
            raise TypeError("tab must be a CDP target id")
        try:
            await runtime.browser.show(tab)
        except browser_control.TabClosed as exc:
            return _error(410, str(exc))
        except browser_control.TabNotFound as exc:
            return _error(404, str(exc))
        except browser_control.TabHidden as exc:
            return _error(409, str(exc))
        except (browser_control.BrowserNotRunning, browser_control.TabUnavailable) as exc:
            return _error(503, str(exc))
        return Response(status_code=204)

    async def browser_hide(request: Request) -> Response:
        from . import browser as browser_control
        try:
            await runtime.browser.hide()
        except browser_control.TabHidden as exc:
            return _error(409, str(exc))
        except (browser_control.BrowserNotRunning, browser_control.TabUnavailable) as exc:
            return _error(503, str(exc))
        return Response(status_code=204)

    # The extension routes take the per-launch extension token and nothing else: not the main token, and only from
    # loopback. They are not wrapped by `route`, whose check is the main token's.
    def ext_route(handler: Handler) -> Handler:
        from . import browser_ext

        async def inner(request: Request) -> Response:
            if not browser_ext.is_loopback(request.client.host if request.client else None):
                return _error(403, "the extension channel is loopback only")
            if not runtime.browser.ext.authorized(request.headers.get("authorization", "").removeprefix("Bearer ")):
                return _error(401, "missing or wrong extension token")
            try:
                return await handler(request)
            except (NotFound, InputNotFound) as exc:
                return _error(404, str(exc))
            except (Busy, InputBusy, Conflict) as exc:
                return _error(409, str(exc))
            except (ValueError, KeyError, TypeError) as exc:
                return _error(400, str(exc))
        return inner

    async def browser_tab_input(request: Request) -> Response:
        peer = request.client
        if peer is None or not _loopback(peer.host) or _proxied(request.headers):
            return _error(404, "not found")
        target = p(request, "id")
        if runtime.browser.owner_of_target(target) is None:
            return _error(404, "no session owns that tab")
        runtime.browser.note_input(target)
        return JSONResponse({"target": target, "input": runtime.browser.input_wall.get(target)})

    async def browser_tab_comment(request: Request) -> Response:
        from . import browser as browser_control
        peer = request.client
        if peer is None or not _loopback(peer.host) or _proxied(request.headers):
            return _error(404, "not found")
        target = p(request, "id")
        try:
            body = await runtime.browser.comment_body(target, (await _body(request)).get("pins"))
            result = runtime.browser_comment(body)
        except browser_control.TabNotFound as exc:
            return _error(404, str(exc))
        return JSONResponse(result, status_code=202)

    def local_only(request: Request) -> Response | None:
        peer = request.client
        if peer is None or not _loopback(peer.host) or _proxied(request.headers):
            return _error(404, "not found")
        return None

    async def browser_tab_inspect(request: Request) -> Response:
        if (error := local_only(request)) is not None:
            return error
        target = p(request, "id")
        if runtime.browser.owner_of_target(target) is None:
            return _error(404, "no session owns that tab")
        await runtime.browser.inspect_target(target)
        return Response(status_code=204)

    def coordinate(body: dict[str, Any], key: str, *, positive: bool = False) -> float:
        value = body.get(key)
        if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value) \
                or abs(value) > 1e6 or (positive and value <= 0):
            raise ValueError(f"{key} must be {'a positive' if positive else 'a'} number of viewport CSS pixels")
        return float(value)

    async def hit_test(request: Request, command: dict[str, Any]) -> Response:
        from . import browser as browser_control
        from .browser_cdp import CDPError

        if (error := local_only(request)) is not None:
            return error
        try:
            return JSONResponse(await runtime.browser.hit_test(p(request, "id"), command))
        except browser_control.TabNotFound as exc:
            return _error(404, str(exc))
        except (CDPError, TimeoutError, OSError) as exc:
            return _error(503, f"the page did not answer the hit test: {exc}")

    async def browser_tab_hit_point(request: Request) -> Response:
        body = await _body(request)
        return await hit_test(request, {"action": "point", "x": coordinate(body, "x"),
                                        "y": coordinate(body, "y")})

    async def browser_tab_hit_rect(request: Request) -> Response:
        body = await _body(request)
        return await hit_test(request, {"action": "rect", "x": coordinate(body, "x"),
                                        "y": coordinate(body, "y"),
                                        "w": coordinate(body, "w", positive=True),
                                        "h": coordinate(body, "h", positive=True)})

    async def browser_tab_selection(request: Request) -> Response:
        body = await _body(request)
        command: dict[str, Any] = {"action": "selection"}
        if body.get("start") is not None or body.get("end") is not None:
            start, end = body.get("start"), body.get("end")
            if not isinstance(start, dict) or not isinstance(end, dict):
                raise ValueError("start and end must both be {x, y} points")
            command["start"] = {"x": coordinate(start, "x"), "y": coordinate(start, "y")}
            command["end"] = {"x": coordinate(end, "x"), "y": coordinate(end, "y")}
        return await hit_test(request, command)

    async def browser_tab_animations(request: Request) -> Response:
        body = await _body(request)
        action = body.get("action", "state")
        if action not in ("pause", "resume", "state"):
            raise ValueError("action must be pause, resume or state")
        return await hit_test(request, {"action": "animations", "animations": action})

    async def browser_ext_comment(request: Request) -> Response:
        return JSONResponse(runtime.browser_comment(await _body(request)), status_code=202)

    async def browser_ext_transcribe(request: Request) -> Response:
        raw = await request.body()
        if len(raw) > MAX_WAV_BYTES:
            return _error(400, "audio exceeds the 60 minute limit")
        partial = request.query_params.get("partial")
        if partial not in (None, "0", "1"):
            return _error(400, "partial must be 0 or 1")
        try:
            parse_wav(raw)
        except VoiceAudioError as exc:
            return _error(400, str(exc))
        try:
            ready = await voice.readiness()
            if ready == "voice_dependency_missing":
                try:
                    await asyncio.to_thread(voice.store.verified_paths)
                except FileNotFoundError:
                    ready = "voice_model_not_cached"
            if ready == "voice_model_not_cached":
                return JSONResponse({"code": "no_model", "error": "Voice needs the speech model: Settings > Voice"},
                                    status_code=503)
            if ready is not None:
                return JSONResponse({"code": "failed"}, status_code=500)
            result = await voice.transcribe(raw, partial=partial == "1")
        except VoiceError as exc:
            if exc.code == "voice_busy":
                return JSONResponse({"code": "busy"}, status_code=409)
            if exc.code == "voice_model_not_cached":
                return JSONResponse({"code": "no_model", "error": "Voice needs the speech model: Settings > Voice"},
                                    status_code=503)
            return JSONResponse({"code": "failed"}, status_code=500)
        except Exception:  # noqa: BLE001 - no internal errors or audio in the extension response
            return JSONResponse({"code": "failed"}, status_code=500)
        return JSONResponse({"text": result.text})

    async def browser_ext_state(request: Request) -> Response:
        return JSONResponse(runtime.browser.ext.snapshot())

    async def browser_ext_connect(websocket: WebSocket) -> None:
        await runtime.browser.ext.serve(websocket)

    async def browser_tabs(request: Request) -> Response:
        if request.method == "POST":
            from urllib.parse import urlsplit

            from . import browser as browser_control
            from .mcp.manager import McpUnavailable

            body = await _body(request)
            sid = _view_text(body.get("session_id"), "session_id", required=True) or ""
            url = _view_text(body.get("url"), "url", required=True) or ""
            parsed = urlsplit(url)
            if parsed.scheme not in ("http", "https") or not parsed.hostname or any(c.isspace() for c in url):
                raise ValueError("url must be an HTTP or HTTPS URL")
            runtime.session(sid)
            try:
                tab = await runtime.browser.open_user_tab(sid, url)
            except (McpUnavailable, browser_control.TabUnavailable, browser_control.browser_launcher.LaunchError) as exc:
                return _error(503, f"the Nexus browser could not open the link: {exc}")
            return JSONResponse({"tab_id": tab})
        return JSONResponse({"tabs": await runtime.browser.tabs()})

    async def browser_tab(request: Request) -> Response:
        from . import browser as browser_control
        try:
            await runtime.browser.close_tab(request.path_params["id"])
        except browser_control.TabNotFound as exc:
            return _error(404, str(exc))
        return Response(status_code=204)

    async def browser_tab_front(request: Request) -> Response:
        from . import browser as browser_control
        try:
            await runtime.browser.front(request.path_params["id"])
        except browser_control.TabClosed as exc:
            return _error(410, str(exc))
        except browser_control.TabNotFound as exc:
            return _error(404, str(exc))
        except browser_control.TabHidden as exc:
            return _error(409, str(exc))
        except browser_control.TabUnavailable as exc:
            return _error(503, str(exc))
        return Response(status_code=204)

    async def browser_tab_screenshot(request: Request) -> Response:
        from . import browser as browser_control
        try:
            data, kind = await runtime.browser.screenshot(request.path_params["id"])
        except browser_control.TabNotFound as exc:
            return _error(404, str(exc))
        except browser_control.TabUnavailable as exc:
            return _error(503, str(exc))
        return Response(data, media_type=kind, headers={"cache-control": "no-store"})

    async def lsp_payload() -> dict[str, Any]:
        from .lsp.servers import load_table
        manager = runtime.lsp
        try:
            enabled = (await asyncio.to_thread(load_table, manager.config)).enabled
        except Exception:  # noqa: BLE001 - status() reports the config error in its row
            enabled = False
        return {"enabled": enabled, "servers": await manager.status()}

    async def known_language(request: Request) -> str:
        from .lsp.servers import load_table
        language = p(request, "language")
        if language not in (await asyncio.to_thread(load_table, config)).specs:
            raise NotFound(f"no language server {language}")
        return language

    async def lsp_status(request: Request) -> Response:
        return JSONResponse(await lsp_payload())

    async def lsp_set(request: Request) -> Response:
        nonlocal config_revision
        language = await known_language(request)
        enabled = (await _body(request)).get("enabled")
        if not isinstance(enabled, bool):
            raise TypeError("enabled must be a boolean")
        async with config_lock:
            config_revision = config.set_lsp_server_enabled(language, enabled)["revision"]
            runtime.bus.publish("config.changed", {"revision": config_revision})
            await pwa.apply(bool(config.read()["values"]["pwa"]["enabled"]))
        await reconcile_lsp()
        return JSONResponse(await lsp_payload())

    async def lsp_stop(request: Request) -> Response:
        stopped = await runtime.lsp.stop(await known_language(request))
        return JSONResponse({"stopped": stopped, **await lsp_payload()})

    async def search_service_status(request: Request) -> Response:
        from . import searchservice
        return JSONResponse(await asyncio.to_thread(searchservice.status))

    async def search_service_start(request: Request) -> Response:
        from . import searchservice
        try:
            return JSONResponse(await asyncio.to_thread(searchservice.start))
        except RuntimeError as exc:
            return JSONResponse({"error": str(exc), "code": "search_start_failed"}, status_code=422)

    async def services_status(request: Request) -> Response:
        from . import executables, searchservice
        found = await asyncio.to_thread(searchservice.services)
        found["services"].append(pwa.service_row())
        found["services"].append({"id": "ripgrep", "label": "ripgrep",
                                  **await asyncio.to_thread(executables.ripgrep_status)})
        return JSONResponse(found)

    async def services_start(request: Request) -> Response:
        from . import searchservice
        if p(request, "id") != searchservice.SERVICE_ID:
            raise NotFound(f"no service {p(request, 'id')}")
        try:
            found = await asyncio.to_thread(searchservice.start_async)
        except RuntimeError as exc:
            return JSONResponse({"error": str(exc), "code": "search_start_failed"}, status_code=422)
        return JSONResponse({**found, **searchservice.service_row(found)}, status_code=202)

    async def mcp_list(request: Request) -> Response:
        return JSONResponse({"servers": runtime.mcp.status()})

    async def mcp_one(request: Request) -> Response:
        name = p(request, "name")
        row = next((r for r in runtime.mcp.status() if r["server"] == name), None)
        if row is None:
            raise NotFound(f"no MCP server {name}")
        conn = runtime.mcp.connections.get(name)
        return JSONResponse(row | {"tool_names": [t.name for t in conn.tools] if conn else [],
                                   "log": str(mcp_manager.log_path(name))})

    async def mcp_restart(request: Request) -> Response:
        try:
            return JSONResponse(await runtime.mcp.restart(p(request, "name")))
        except mcp_module.McpUnavailable as exc:
            raise NotFound(str(exc)) from exc

    def automation_call(call: Callable[[], Any]) -> Any:
        try:
            return call()
        except KeyError as exc:
            raise NotFound(str(exc).strip("'\"")) from exc
        except FileExistsError as exc:
            raise Conflict(str(exc)) from exc

    async def automations(request: Request) -> Response:
        service = runtime.automations
        if request.method == "GET":
            project_id = request.query_params.get("project")
            if project_id:
                runtime.project(project_id)
            return JSONResponse({"automations": service.listing(project_id or None)})
        body = await _body(request)
        scope = body.get("scope") or "project"
        detail = automation_call(lambda: service.write(scope, body.get("name"), body.get("content"),
                                                       body.get("project") if scope == "project" else None, create=True))
        return JSONResponse(detail, status_code=201)

    async def automation_one(request: Request) -> Response:
        service = runtime.automations
        ident = p(request, "id")
        if request.method == "GET":
            return JSONResponse(automation_call(lambda: service.detail(ident)))
        if request.method == "DELETE":
            automation_call(lambda: service.delete(ident))
            return JSONResponse({"deleted": ident})
        body = await _body(request)
        current = automation_call(lambda: service.detail(ident))
        detail = automation_call(lambda: service.write(current["scope"], current["name"], body.get("content"),
                                                       current["project_id"], create=False))
        return JSONResponse(detail)

    def automation_action(action: str) -> Handler:
        async def handler(request: Request) -> Response:
            service, ident = runtime.automations, p(request, "id")
            if action == "run":
                try:
                    firing = await service.run_now(ident)
                except KeyError as exc:
                    raise NotFound(str(exc).strip("'\"")) from exc
                except RuntimeError as exc:
                    raise Conflict(str(exc)) from exc
                return JSONResponse(firing)
            return JSONResponse(automation_call(lambda: service.set_paused(ident, action == "pause")))
        return handler

    async def scheduled_sends(request: Request) -> Response:
        service = runtime.scheduled_sends
        if request.method == "GET":
            include_finished = request.query_params.get("all") in ("1", "true", "yes")
            return JSONResponse({"scheduled_sends": service.listing(include_finished)})
        body = await _body(request)
        record = service.create(
            project=body.get("project"), directory=body.get("directory"), agent=body.get("agent"),
            model=body.get("model"), effort=body.get("effort"), worktree=body.get("worktree", False),
            text=body.get("text"), deliver_at=body.get("deliver_at"))
        return JSONResponse({"scheduled_send": record}, status_code=201)

    async def scheduled_send_one(request: Request) -> Response:
        try:
            record = runtime.scheduled_sends.cancel(p(request, "id"))
        except KeyError as exc:
            raise NotFound(str(exc).strip("'\"")) from exc
        return JSONResponse({"scheduled_send": record})

    async def scheduled_send_now(request: Request) -> Response:
        try:
            record = await runtime.scheduled_sends.send_now(p(request, "id"))
        except KeyError as exc:
            raise NotFound(str(exc).strip("'\"")) from exc
        return JSONResponse({"scheduled_send": record})

    async def mcp_extra(manager: Any, request: Request, name: str, what: str) -> Response:
        """Read-only MCP resources and prompts of one server. These connect it; nothing reaches a session."""
        try:
            if what == "resources":
                return JSONResponse({"server": name, "resources": await manager.resources(name)})
            if what == "prompts":
                return JSONResponse({"server": name, "prompts": await manager.prompts(name)})
            if what == "resource":
                uri = request.query_params.get("uri", "")
                if not uri or len(uri) > 2000:
                    raise ValueError("uri is required (at most 2000 characters)")
                return JSONResponse({"server": name, "uri": uri, "text": await manager.read_resource(name, uri)})
            prompt = request.query_params.get("name", "")
            raw = request.query_params.get("arguments", "")
            arguments = json.loads(raw) if raw else {}
            if not prompt or len(prompt) > 200:
                raise ValueError("name is required (at most 200 characters)")
            if not isinstance(arguments, dict) or not all(isinstance(k, str) and isinstance(v, str)
                                                          for k, v in arguments.items()) or len(arguments) > 50:
                raise ValueError("arguments must be a JSON object of strings (at most 50)")
            return JSONResponse({"server": name, "prompt": prompt,
                                 "text": await manager.get_prompt(name, prompt, arguments)})
        except mcp_module.McpUnavailable as exc:
            raise NotFound(str(exc)) from exc
        except json.JSONDecodeError as exc:
            raise ValueError("arguments must be JSON") from exc

    def mcp_extra_route(what: str) -> Any:
        async def handler(request: Request) -> Response:
            return await mcp_extra(runtime.mcp, request, p(request, "name"), what)
        return handler

    def project_mcp_extra_route(what: str) -> Any:
        async def handler(request: Request) -> Response:
            scope = project_mcp_scope(runtime.project(p(request, "id")))
            return await mcp_extra(scope.manager, request, p(request, "name"), what)
        return handler

    def project_mcp_scope(project: Any) -> Any:
        """The project's MCP scope, with its project-scoped event sink attached."""
        scope = runtime.project_mcp(project)
        return scope

    async def project_mcp_list(request: Request) -> Response:
        project = runtime.project(p(request, "id"))
        project_mcp_scope(project)
        return JSONResponse(runtime.project_mcp_summary(project))

    async def project_mcp_one(request: Request) -> Response:
        project, name = runtime.project(p(request, "id")), p(request, "name")
        scope = project_mcp_scope(project)
        row = scope.row(name)
        if row is None:
            raise NotFound(f"no MCP server {name!r} in this project")
        conn = scope.manager.connections.get(name)
        return JSONResponse(row | {"tool_names": [t.name for t in conn.tools] if conn else [],
                                   "log": str(scope.log_path(name))})

    async def project_mcp_restart(request: Request) -> Response:
        project, name = runtime.project(p(request, "id")), p(request, "name")
        project_mcp_scope(project)
        try:
            return JSONResponse(await runtime.restart_project_mcp(project, name))
        except mcp_module.McpUnavailable as exc:
            raise NotFound(str(exc)) from exc

    # -- adding, editing, removing and signing in to MCP servers (docs/mcp.md#managing-servers) ----------------

    async def mcp_changed(project: Any) -> None:
        """After a write: apply the new file now (a removed or changed server closes) and tell the clients."""
        if project is None:
            runtime.mcp._ready()
            await runtime.mcp.settle()
            runtime.bus.publish("mcp.changed", {})
        else:
            scope = runtime.project_mcp(project)
            await scope.sync()
            scope.emit("mcp.changed", {"file": scope.definition().file})

    def mcp_forget_unused(scope_name: str, name: str, config: Any) -> None:
        """Drop stored OAuth entries for this name except the one for its current address."""
        from .mcp import oauth_store
        keep = oauth_store.key(scope_name, config) if config is not None and config.oauth is not None else None
        store = oauth_store.CredentialStore()
        with store.locked():
            for stored in [k for k in store.names() if k.startswith(oauth_store.prefix(scope_name, name)) and k != keep]:
                store.write(stored, None)

    async def mcp_try_connect(owner: Any, name: str) -> None:
        """A newly added remote server connects now, so its row says `connected` or `sign-in required`, not `idle`."""
        try:
            config_now = owner.config_for(name) if hasattr(owner, "config_for") else owner.manager.config_for(name)
        except mcp_module.McpUnavailable:
            return
        if config_now.enabled and config_now.transport != "stdio":
            with suppress(mcp_module.McpUnavailable, TimeoutError):
                await asyncio.wait_for(owner.restart(name), config_now.connect_timeout + 10)

    async def mcp_write(request: Request, project: Any, name: str, *, create: bool) -> Response:
        """Add (`create`), replace (PUT) or remove (DELETE) one server in the global table or a project file."""
        nonlocal config_revision
        entry: dict[str, Any] | None = None
        merge = request.method == "PATCH"
        if request.method != "DELETE":
            entry = (await _body(request)).get("entry")
            if not isinstance(entry, dict):
                raise TypeError("entry must be an object")
        if project is None:
            if merge:
                stored = config.mcp_servers().get(name)
                if stored is None:
                    raise NotFound(f"no MCP server {name}")
                entry = merged_entry(stored, entry)
            if entry is not None:
                from .mcp.config import McpConfigError, validate
                try:
                    validate(name, entry)
                except McpConfigError as exc:
                    raise ValueError(str(exc)) from exc
            async with config_lock:
                try:
                    config.edit_mcp_server(name, entry, create=create)
                except KeyError:
                    raise NotFound(f"no MCP server {name}") from None
                except ValueError as exc:
                    if "already exists" in str(exc):
                        raise Conflict(str(exc)) from None
                    raise
                config_revision = config.read()["revision"]
            runtime.bus.publish("config.changed", {"revision": config_revision})
            await mcp_changed(None)
            if create:
                await mcp_try_connect(runtime.mcp, name)
            live = runtime.mcp.connections.get(name)
            mcp_forget_unused("global", name, live.config if live else None)
            row = next((r for r in runtime.mcp.status() if r["server"] == name), None)
        else:
            from .mcp import project_edit
            scope = runtime.project_mcp(project)
            scope.refresh()
            try:
                if merge:
                    found = project_edit.locate(scope, name)
                    if found is None:
                        raise KeyError(name)
                    entry = merged_entry(found[1][found[2]][name], entry)
                project_edit.edit(scope, name, entry, create=create, keep_secrets=merge)
            except KeyError:
                raise NotFound(f"no MCP server {name!r} in this project") from None
            except project_edit.ProjectEditError as exc:
                if "already exists" in str(exc):
                    raise Conflict(str(exc)) from None
                raise ValueError(str(exc)) from None
            await mcp_changed(project)
            scope.refresh()
            if create:
                await mcp_try_connect(scope, name)
            live = scope.manager.connections.get(name)
            mcp_forget_unused(scope.manager.connections_scope, name, live.config if live else None)
            row = scope.row(name)
        return JSONResponse(row or {"server": name, "removed": True}, status_code=201 if create else 200)

    def mcp_new_name(body: dict[str, Any], taken: Iterable[str]) -> str:
        """The body's `name`, else one made from the entry's address."""
        name = body.get("name")
        if name is None:
            entry = body.get("entry")
            address = next((entry[k] for k in ("url", "serverUrl", "httpUrl") if isinstance(entry, dict) and isinstance(entry.get(k), str)), None)
            if address is None:
                raise TypeError("name must be a string")
            from .mcp.config import name_from_url
            return name_from_url(address, taken)
        if not isinstance(name, str):
            raise TypeError("name must be a string")
        return name

    def mcp_global_names() -> set[str]:
        return {r["server"] for r in runtime.mcp.status()} | set(config.mcp_servers())

    async def mcp_add(request: Request) -> Response:
        return await mcp_write(request, None, mcp_new_name(await _body(request), mcp_global_names()), create=True)

    def merged_entry(stored: dict[str, Any], patch: dict[str, Any]) -> dict[str, Any]:
        """`stored` with `patch` applied: a null deletes a key, a table merges one level deep (so a header can be set alone)."""
        out = dict(stored)
        for key, value in patch.items():
            if value is None:
                out.pop(key, None)
            elif isinstance(value, dict) and isinstance(out.get(key), dict):
                inner = {**out[key], **{k: v for k, v in value.items() if v is not None}}
                out[key] = {k: v for k, v in inner.items() if not (k in value and value[k] is None)}
                if not out[key]:
                    del out[key]
            else:
                out[key] = value
        return out

    async def mcp_replace(request: Request) -> Response:
        return await mcp_write(request, None, p(request, "name"), create=False)

    async def project_mcp_add(request: Request) -> Response:
        project = runtime.project(p(request, "id"))
        scope = runtime.project_mcp(project)
        taken = {r["server"] for r in scope.status()} | mcp_global_names()
        return await mcp_write(request, project, mcp_new_name(await _body(request), taken), create=True)

    async def project_mcp_replace(request: Request) -> Response:
        return await mcp_write(request, runtime.project(p(request, "id")), p(request, "name"), create=False)

    def mcp_target(request: Request) -> tuple[Any, str, Any, Any]:
        """`(project or None, scope name, config, owner)` for a sign-in route."""
        name = p(request, "name")
        project = runtime.project(p(request, "id")) if "id" in request.path_params else None
        try:
            if project is None:
                return None, "global", runtime.mcp.config_for(name), runtime.mcp
            scope = runtime.project_mcp(project)
            scope.refresh()
            return project, scope.manager.connections_scope, scope.manager.config_for(name), scope
        except mcp_module.McpUnavailable as exc:
            raise NotFound(str(exc)) from exc

    async def mcp_login(request: Request) -> Response:
        project, scope_name, cfg, owner = mcp_target(request)
        name = cfg.name
        if request.method == "GET":
            return JSONResponse(runtime.mcp_logins.state(scope_name, name))
        if request.method == "DELETE":
            from .mcp import oauth_store
            await runtime.mcp_logins.cancel(scope_name, name)
            await asyncio.to_thread(oauth_store.clear, oauth_store.key(scope_name, cfg))
            if cfg.enabled:
                await owner.restart(name)
            runtime.mcp_logins.states[f"{scope_name}:{name}"] = {"server": name, "status": "signed_out"}
            runtime.bus.publish("mcp.login", {"server": name, "status": "signed_out"})
            return Response(status_code=204)
        if cfg.transport == "stdio" or cfg.oauth is None:
            raise ValueError(f"{name} does not use OAuth (a remote server without its own Authorization header does)")
        if runtime.mcp_logins.running(scope_name, name):
            raise Busy(f"sign-in to {name} is already running")

        async def finished() -> None:
            await owner.restart(name)

        extra = {"project_id": project.id, "scope": "project"} if project is not None else {}
        return JSONResponse(runtime.mcp_logins.start(scope_name, cfg, extra, finished), status_code=202)

    async def agent_one(request: Request) -> Response:
        found = runtime.agents(agent_project_path(request))
        return JSONResponse(agent_json(found.get(p(request, "name")), prompt=True, found=found))

    async def agent_customize(request: Request) -> Response:
        name = p(request, "name")
        try:
            await asyncio.to_thread(agent_overrides.customize, name)
        except FileNotFoundError as exc:
            raise NotFound(str(exc)) from exc
        except FileExistsError as exc:
            raise Conflict(str(exc)) from exc
        runtime.bus.publish("agents.changed", {})
        found = runtime.agents(agent_project_path(request))
        return JSONResponse(agent_json(found.get(name), prompt=True, found=found))

    async def agent_reset(request: Request) -> Response:
        name = p(request, "name")
        try:
            moved = await asyncio.to_thread(agent_overrides.reset, name)
        except FileNotFoundError as exc:
            raise NotFound(str(exc)) from exc
        runtime.bus.publish("agents.changed", {})
        return JSONResponse({"backup": str(moved)})

    async def projects(request: Request) -> Response:
        if request.method == "POST":
            body = await _body(request)
            return JSONResponse(project_json(
                runtime.open_project(body["path"], body.get("name"), restore=True)))
        return JSONResponse(await runtime.read(lambda: [project_json(x) for x in runtime.store.projects()]))

    async def project_pick(request: Request) -> Response:
        from . import folder_picker

        body = await _body(request)
        directory = body.get("directory")
        if directory is not None and not isinstance(directory, str):
            raise ValueError("directory must be a string")
        if picker_lock.locked():
            return _error(409, "A folder picker is already open")
        async with picker_lock:
            try:
                return JSONResponse({"path": await folder_picker.pick(directory)})
            except folder_picker.PickerUnavailable as exc:
                return _error(501, str(exc))

    async def project(request: Request) -> Response:
        pid = p(request, "id")
        if request.method == "PATCH":
            body = await _body(request)
            name = body.get("name")
            status = body.get("status")
            if name is None and status is None:
                raise ValueError("PATCH needs a name or a status")
            return JSONResponse(project_json(runtime.update_project(
                pid, name=name, status=status, expected_revision=_expected_revision(request, body))))
        if request.method == "DELETE":
            await runtime.delete_project(pid)
            return Response(status_code=204)
        return JSONResponse(project_json(runtime.project(pid)))

    async def project_remove(request: Request) -> Response:
        sessions = runtime.remove_project(p(request, "id"))
        return JSONResponse({"id": p(request, "id"), "removed": True, "sessions_kept": len(sessions)})

    async def project_move(request: Request) -> Response:
        body = await _body(request)
        has_before, has_after = "before" in body, "after" in body
        if has_before == has_after:
            raise ValueError("give exactly one of before or after (null means an end)")
        before = body.get("before")
        after = body.get("after")
        for value in (before, after):
            if value is not None and not isinstance(value, str):
                raise ValueError("before and after must be project ids or null")
        projects = runtime.move_project(p(request, "id"), before=before, after=after,
                                        use_before=has_before)
        return JSONResponse({"projects": [project_json(x) for x in projects]})

    async def project_git(request: Request) -> Response:
        project = runtime.project(p(request, "id"))
        target = request.query_params.get("worktree") or str(await git_ops.default_worktree(project.path))
        return JSONResponse(await git_ops.status(project.path, target))

    async def project_git_diff(request: Request) -> Response:
        project = runtime.project(p(request, "id"))
        target = request.query_params.get("worktree") or str(await git_ops.default_worktree(project.path))
        return JSONResponse(await git_ops.diff(project.path, target, request.query_params.get("path", "")))

    async def project_git_file(request: Request) -> Response:
        project = runtime.project(p(request, "id"))
        target = request.query_params.get("worktree") or str(await git_ops.default_worktree(project.path))
        return JSONResponse(await git_ops.file(project.path, target, request.query_params.get("path", ""),
                                              request.query_params.get("ref", "HEAD")))

    async def project_git_live(request: Request) -> Response:
        project = runtime.project(p(request, "id"))
        target = request.query_params.get("worktree") or str(await git_ops.default_worktree(project.path))
        async with runtime.worktree_lock:
            root = await git_ops.registered(project.path, target)
            return JSONResponse(runtime.git_live_sessions(root))

    async def project_git_log(request: Request) -> Response:
        from . import git_history

        project = runtime.project(p(request, "id"))
        target = request.query_params.get("worktree") or str(await git_ops.default_worktree(project.path))
        return JSONResponse(await git_history.log(
            project.path, target, path=request.query_params.get("path"),
            ref=request.query_params.get("ref") or "HEAD", skip=request.query_params.get("skip"),
            limit=request.query_params.get("limit")))

    async def project_git_commit(request: Request) -> Response:
        from . import git_history

        project = runtime.project(p(request, "id"))
        target = request.query_params.get("worktree") or str(await git_ops.default_worktree(project.path))
        return JSONResponse(await git_history.commit(project.path, target, request.query_params.get("sha")))

    async def project_git_commit_diff(request: Request) -> Response:
        from . import git_history

        project = runtime.project(p(request, "id"))
        target = request.query_params.get("worktree") or str(await git_ops.default_worktree(project.path))
        return JSONResponse(await git_history.commit_diff(
            project.path, target, request.query_params.get("sha"), request.query_params.get("path", "")))

    async def project_git_blame(request: Request) -> Response:
        from . import git_history

        project = runtime.project(p(request, "id"))
        target = request.query_params.get("worktree") or str(await git_ops.default_worktree(project.path))
        return JSONResponse(await git_history.blame(project.path, target, request.query_params.get("path", "")))

    async def project_git_stash(request: Request) -> Response:
        from . import git_history

        project = runtime.project(p(request, "id"))
        target = request.query_params.get("worktree") or str(await git_ops.default_worktree(project.path))
        return JSONResponse(await git_history.stash(project.path, target))

    async def project_git_output(request: Request) -> Response:
        project = runtime.project(p(request, "id"))
        target = request.query_params.get("worktree") or str(await git_ops.default_worktree(project.path))
        return JSONResponse(await git_ops.output(project.path, target))

    async def project_git_action(request: Request) -> Response:
        from . import git_patch

        if _idempotency_key(request) is None:
            raise ValueError("Idempotency-Key is required for Git actions")
        body = await _body(request)
        project = runtime.project(p(request, "id"))
        target = body.get("worktree")
        if target is None:
            target = str(await git_ops.default_worktree(project.path))
        if not isinstance(target, str):
            raise TypeError("worktree must be a path")
        action = body.get("action")
        if not isinstance(action, str):
            raise TypeError("action must be a string")
        async with runtime.worktree_lock:
            root = await git_ops.registered(project.path, target)
            op = body.get("op")
            needs_confirmation = action not in ("stage", "unstage", "stage_all", "unstage_all", "resolve")
            if action == "patch" and op in ("stage", "unstage"):
                needs_confirmation = False
            if needs_confirmation:
                confirmed = body.get("confirmed_live")
                if not isinstance(confirmed, list) or not all(isinstance(sid, str) for sid in confirmed):
                    raise ValueError("confirmed_live must be an array of session IDs")
                live = runtime.git_live_sessions(root)
                if {item["id"] for item in live["working"]} - set(confirmed):
                    raise Conflict("worktree has newly working sessions", code="worktree_live", payload=live)
                if action == "branch_delete_force" and body.get("force_confirmed") is not True:
                    raise ValueError("force_confirmed must be true for force deletion")
            if action in ("stage", "unstage"):
                result = await git_ops.index(project.path, root, action, body.get("paths"))
            elif action == "patch":
                result = await git_patch.patch(project.path, root, body)
            elif action == "discard":
                result = await git_ops.discard(project.path, root, body.get("paths"))
            else:
                result = await git_ops.action(project.path, root, action, value=body.get("value", ""),
                                              fields=body)
            runtime.bus.publish("git.changed", {"project_id": project.id, "worktree": str(root), "workspace": str(root), "source": "git", "action": action})
            files_changed = action in ("switch", "pull", "discard", "sync", "stash_push", "stash_apply",
                                       "stash_pop", "checkout_remote", "resolve")
            if action == "patch" and op == "discard":
                files_changed = True
            if files_changed:
                runtime.bus.publish("files.changed", {"project_id": project.id, "worktree": str(root), "workspace": str(root), "source": "git", "all": True})
            return JSONResponse(result)

    async def project_worktree_review(request: Request) -> Response:
        project = runtime.project(p(request, "id"))
        worktree = request.query_params.get("worktree")
        if not worktree:
            raise ValueError("worktree is required")
        return JSONResponse(await runtime.review_worktree(project.id, worktree, request.query_params.get("base") or None))

    async def project_worktree_integrate(request: Request) -> Response:
        if _idempotency_key(request) is None:
            raise ValueError("Idempotency-Key is required to integrate a worktree")
        body = await _body(request)
        project = runtime.project(p(request, "id"))
        for key in ("worktree", "expected_head", "mode"):
            if not isinstance(body.get(key), str):
                raise TypeError(f"{key} must be a string")
        for key in ("base", "message"):
            if body.get(key) is not None and not isinstance(body[key], str):
                raise TypeError(f"{key} must be a string")
        confirmed = body.get("confirmed_live", [])
        if not isinstance(confirmed, list) or not all(isinstance(sid, str) for sid in confirmed):
            raise ValueError("confirmed_live must be an array of session IDs")
        if body.get("remove", False) not in (True, False):
            raise TypeError("remove must be true or false")
        return JSONResponse(await runtime.integrate_worktree(
            project.id, body["worktree"], expected_head=body["expected_head"], mode=body["mode"],
            base=body.get("base"), message=body.get("message"), remove=bool(body.get("remove", False)),
            confirmed_live=confirmed))

    async def project_worktrees(request: Request) -> Response:
        return JSONResponse(await runtime.list_project_worktrees(p(request, "id")))

    def file_root(request: Request, session_id: str | None = None) -> Path:
        project = runtime.project(p(request, "id"))
        if session_id is None:
            session_id = request.query_params.get("session")
        if session_id:
            session = runtime.session(session_id)
            if session.project_id != project.id:
                raise ValueError("session does not belong to project")
            return Path(session.directory)
        return Path(project.path)

    async def project_files(request: Request) -> Response:
        from nexus import files
        if request.method == "POST":
            body = await _body(request)
            action, path, destination = body.get("action"), body.get("path"), body.get("to")
            if not isinstance(action, str) or not isinstance(path, str):
                raise ValueError("action and path are required")
            try:
                async with runtime.file_lock:
                    done = await asyncio.to_thread(files.mutate_path, file_root(request), action, path, destination)
            except files.FsError as exc:
                return JSONResponse({"error": str(exc), "code": exc.code}, status_code=exc.status)
            runtime.bus.publish("files.changed", {"project_id": p(request, "id"), "workspace": str(file_root(request)), **done, "source": "user"})
            return JSONResponse(done)
        if request.query_params.get("count") == "true":
            count = await asyncio.to_thread(files.count_entries, file_root(request), request.query_params.get("path", ""))
            return JSONResponse({"count": count})
        try:
            return JSONResponse(await files.list_directory(file_root(request), request.query_params.get("path", "")))
        except ValueError as exc:
            raise (_missing(exc) or exc) from exc

    async def project_watch(request: Request) -> Response:
        body = await _body(request)
        action = body.get("action", "renew")
        if action not in ("renew", "release"):
            raise ValueError("watch action must be renew or release")
        return JSONResponse(file_watches.renew(p(request, "id"), file_root(request), body.get("client_id"),
                                               release=action == "release"))

    async def project_file(request: Request) -> Response:
        from nexus import files
        if request.method == "PUT":
            return await project_file_write(request)
        try:
            return await ajson(await asyncio.to_thread(files.read_file, file_root(request), request.query_params.get("path", "")))
        except files.NotText as exc:
            return JSONResponse({"error": str(exc), "code": "not_text", "mime": exc.mime,
                                 "size": exc.size, "reason": exc.reason}, status_code=415)
        except ValueError as exc:
            raise (_missing(exc) or exc) from exc

    async def project_files_exists(request: Request) -> Response:
        """Report whether each workspace path is a file, a directory or missing."""
        from nexus import files
        body = await _body(request)
        paths = body.get("paths")
        if not isinstance(paths, list) or not all(isinstance(path, str) for path in paths):
            raise ValueError("paths must be an array of strings")
        if len(paths) > files.MAX_PATHS_EXIST:
            raise ValueError(f"at most {files.MAX_PATHS_EXIST} paths are allowed")
        session_id = body.get("session")
        if session_id is not None and not isinstance(session_id, str):
            raise TypeError("session must be a string")
        root = file_root(request, session_id)
        return JSONResponse({"paths": await asyncio.to_thread(files.paths_exist, root, paths)})

    async def project_file_raw(request: Request) -> Response:
        """Serve a workspace file's raw bytes, streaming it and honouring one HTTP byte range."""
        from nexus import files
        path = request.query_params.get("path", "")
        try:
            fd, size, mtime = await asyncio.to_thread(files.open_raw, file_root(request), path)
        except ValueError as exc:
            raise (_missing(exc) or exc) from exc
        media_type = mimetypes.guess_type(path)[0] or "application/octet-stream"
        filename = Path(path).name
        header_name = filename.replace("\\", "\\\\").replace('"', '\\"')
        try:
            disposition = f'inline; filename="{header_name}"'
            disposition.encode("latin-1")
        except UnicodeEncodeError:
            disposition = f"inline; filename*=utf-8''{quote(filename)}"
        headers = {
            "content-disposition": disposition,
            "x-content-type-options": "nosniff",
            "content-security-policy": "sandbox",
            "cache-control": "no-cache",
            "accept-ranges": "bytes",
            "etag": f'"{size:x}-{int(mtime * 1_000_000):x}"',
            "last-modified": formatdate(mtime, usegmt=True),
        }
        start, end = 0, size - 1
        status = 200
        range_header = request.headers.get("range", "")
        if range_header:
            spec = range_header.removeprefix("bytes=").strip()
            start_text, sep, end_text = spec.partition("-")
            try:
                if "," in spec or not sep or not spec:
                    raise ValueError
                if not start_text:
                    start = max(0, size - int(end_text))
                    end = size - 1
                else:
                    start = int(start_text)
                    end = int(end_text) if end_text else size - 1
            except ValueError:
                start = end = -1
            if start < 0 or end < start or start >= size:
                os.close(fd)
                return Response(status_code=416, headers={"content-range": f"bytes */{size}",
                                                          "accept-ranges": "bytes"})
            end = min(end, size - 1)
            status = 206
            headers["content-range"] = f"bytes {start}-{end}/{size}"
        length = max(0, end - start + 1) if size else 0
        headers["content-length"] = str(length)
        os.lseek(fd, start, os.SEEK_SET)

        async def body() -> AsyncIterator[bytes]:
            remaining = length
            try:
                while remaining > 0:
                    chunk = await asyncio.to_thread(os.read, fd, min(65536, remaining))
                    if not chunk:
                        break
                    remaining -= len(chunk)
                    yield chunk
            finally:
                os.close(fd)

        return StreamingResponse(body(), status_code=status, headers=headers, media_type=media_type)

    async def project_file_open(request: Request) -> Response:
        """Open a workspace file with the system's default application, or with `reveal=1` show a file, folder or the root in the file manager, on the machine Core runs on."""
        from nexus import files
        peer = request.client
        if peer is None or not _loopback(peer.host) or _proxied(request.headers):
            raise ValueError("Open with system only works from the machine Core runs on")
        reveal = request.query_params.get("reveal", "").lower() in ("1", "true")
        action = files.reveal_in_file_manager if reveal else files.open_with_system
        try:
            path = await asyncio.to_thread(action, file_root(request), request.query_params.get("path", ""))
        except ValueError as exc:
            raise (_missing(exc) or exc) from exc
        return JSONResponse({"revealed" if reveal else "opened": path})

    async def project_file_write(request: Request) -> Response:
        """K10: the built-in editor's save. `expected_revision` is the `revision` a read returned, or "new"."""
        from nexus import files
        body = await _body(request)
        path, content, expected = request.query_params.get("path", ""), body.get("content"), body.get("expected_revision")
        if not isinstance(content, str) or not isinstance(expected, str) or not expected:
            raise ValueError("content and expected_revision (a read's revision, or \"new\") are required")
        project = runtime.project(p(request, "id"))
        root = file_root(request)
        try:
            async with runtime.file_lock:
                done = await asyncio.to_thread(files.write_file, root, path, content, expected)
        except files.StaleFile as exc:
            raise Conflict(str(exc), code="stale_file", payload={"path": path, "current_revision": exc.revision}) from exc
        except ValueError as exc:
            raise (_missing(exc) or exc) from exc
        files.invalidate_index(root)
        runtime.bus.publish("files.changed", {"project_id": project.id, "path": path, "revision": done["revision"],
                                              "source": "editor", "workspace": str(root)})
        return JSONResponse(done)

    async def project_file_search(request: Request) -> Response:
        from nexus import files
        query = request.query_params.get("q", "")
        try:
            limit = int(request.query_params.get("limit", "30"))
        except ValueError:
            raise ValueError("limit must be a non-negative integer") from None
        directories = request.query_params.get("directories", "") in ("1", "true")
        paths = await files.search_files(
            file_root(request), query, limit, include_directories=directories)
        return JSONResponse({"query": query, "paths": paths})

    async def project_file_grep(request: Request) -> Response:
        from nexus import content_search
        params = request.query_params
        project = runtime.project(p(request, "id"))
        root = file_root(request)
        worktree = params.get("worktree")
        if worktree and not params.get("session"):
            if runtime.store.session(worktree) is not None:
                root = file_root(request, worktree)
            else:
                target = Path(worktree).expanduser().resolve()
                allowed = {Path(project.path).resolve()}
                from nexus import worktrees
                try:
                    listed = await runtime.list_project_worktrees(project.id)
                    allowed |= {Path(item["path"]).resolve() for item in listed.get("worktrees", [])}
                except worktrees.WorktreeError:
                    pass
                allowed |= {Path(session.directory).resolve()
                            for session in runtime.store.sessions(project_id=project.id, archived="include")}
                if target not in allowed:
                    raise ValueError("worktree is not a checkout or session worktree of this project")
                root = target
        try:
            limit = int(params.get("limit", str(content_search.DEFAULT_LIMIT)))
        except ValueError:
            raise ValueError("limit must be an integer") from None
        flag = lambda name: params.get(name, "0").lower() in ("1", "true")
        key = (project.id, params.get("session") or worktree or "", str(root))
        task = asyncio.create_task(content_search.search(
            root, params.get("q", ""), regex=flag("regex"), case=flag("case"), word=flag("word"),
            include=params.get("include"), exclude=params.get("exclude"), limit=limit))
        previous = _file_greps.get(key)
        if previous is not None and not previous.done():
            previous.cancel()
        _file_greps[key] = task
        try:
            while not task.done():
                if await request.is_disconnected():
                    task.cancel()
                    break
                await asyncio.wait({task}, timeout=0.05)
        except asyncio.CancelledError:
            task.cancel()
            raise
        finally:
            if _file_greps.get(key) is task:
                _file_greps.pop(key, None)
        try:
            result = await task
        except asyncio.CancelledError:
            raise ValueError("search was cancelled by a newer request or a dropped client") from None
        return JSONResponse(result)

    async def project_prompts(request: Request) -> Response:
        project = runtime.project(p(request, "id"))
        try:
            limit = max(1, min(200, int(request.query_params.get("limit", "50"))))
            before = int(request.query_params["before"]) if request.query_params.get("before") else None
        except ValueError:
            raise ValueError("limit and before must be integers") from None
        prompts = await runtime.store.r.prompt_history(
            project.id, q=request.query_params.get("q", ""), limit=limit, before=before)
        return JSONResponse({"prompts": prompts})

    async def search(request: Request) -> Response:
        try:
            limit = max(1, min(100, int(request.query_params.get("limit", "30"))))
        except ValueError:
            raise ValueError("limit must be an integer") from None
        project_id = request.query_params.get("project")
        if project_id:
            runtime.project(project_id)
        hits = await runtime.store.w.search(request.query_params.get("q", ""), project_id=project_id,
                                            archived=_archive_filter(request), limit=limit)

        def sessions_for_hits() -> list[dict[str, Any]]:
            found = []
            for hit in hits:
                session = runtime.store.session(hit["session_id"])
                if session is not None:
                    found.append({**hit, "session": runtime.session_json(session)})
            return found
        out = await runtime.read(sessions_for_hits)
        return JSONResponse({"query": request.query_params.get("q", ""), "hits": out})

    async def artifact_list(request: Request) -> Response:
        sid = p(request, "id")
        rows = await runtime.read_session(sid, lambda: runtime.store.artifacts(sid))
        return JSONResponse([{k: a[k] for k in ("id", "mime", "name", "bytes", "source", "created")} for a in rows])

    async def artifact_one(request: Request) -> Response:
        from nexus import artifacts
        record = runtime.store.artifact(p(request, "id"))
        if record is None:
            raise NotFound(f"no artifact {p(request, 'id')}")
        try:
            raw = artifacts.read_blob(record["sha"])
        except OSError:
            raise NotFound("the artifact's bytes are gone") from None
        # Served as an attachment with a fixed type and no sniffing: a server's SVG or HTML never runs on this origin.
        return Response(raw, media_type=record["mime"], headers={
            "content-disposition": "attachment", "x-content-type-options": "nosniff",
            "content-security-policy": "sandbox", "cache-control": "private, max-age=31536000, immutable"})

    async def session_git(request: Request) -> Response:
        from nexus import files
        session = runtime.session(p(request, "id"))
        return JSONResponse(await files.git_status(Path(session.directory)))

    async def session_git_diff(request: Request) -> Response:
        from nexus import files
        session = runtime.session(p(request, "id"))
        return JSONResponse(await files.git_diff(Path(session.directory), request.query_params.get("path", "")))

    async def sessions(request: Request) -> Response:
        if request.method == "POST":
            body = await _body(request)
            parent = runtime.session(body["parent"]) if body.get("parent") else None
            if parent:
                target = runtime.project(parent.project_id)
            else:
                target = runtime.project(body["project"]) if body.get("project") else runtime.open_project(body["directory"])
            session = await runtime.create_session_ready(
                target, title=body.get("title"), model=body.get("model"), permission=body.get("permission"),
                effort=body.get("effort"), agent=body.get("agent"), parent=parent, disabled_tools=body.get("disabled_tools"),
                worktree=body.get("worktree", False))
            if parent is None and body.get("agent"):
                runtime.remember_agent(session.agent)
            if parent is None and body.get("model"):
                runtime.remember_model(session.agent, body["model"])
            if parent is None and isinstance(body.get("effort"), str):
                runtime.remember_effort(session.agent, body["effort"], runtime.session_json(session)["model"])
            return JSONResponse(runtime.session_json(session))
        archived = _archive_filter(request)
        if request.query_params.get("parent"):
            parent_id = request.query_params["parent"]
            return JSONResponse(await runtime.read_session(parent_id, lambda: [
                runtime.session_json(s) for s in runtime.store.children(parent_id, archived=archived)]))
        project_id = request.query_params.get("project")
        kind = request.query_params.get("kind", "user")
        if kind not in ("user", "manager"):
            raise ValueError("kind must be 'user' or 'manager'")
        if kind == "manager" and (project_id or request.query_params.get("directory")):
            raise ValueError("Manager sessions do not belong to a project")
        if request.query_params.get("directory"):
            project_id = runtime.open_project(request.query_params["directory"]).id
        return JSONResponse(await runtime.read(
            lambda: runtime.sessions_json(runtime.store.sessions(project_id, archived=archived, kind=kind))))

    async def session(request: Request) -> Response:
        sid = p(request, "id")
        if request.method == "PATCH":
            body = await _body(request)
            fields = {k: body.get(k) for k in ("agent", "title", "model", "permission", "effort", "disabled_tools")}
            expected = _expected_revision(request, body)
            if expected is not None:
                fields["expected_revision"] = expected
            if body.get("model") and "effort" not in body and not runtime.session(sid).parent_id:
                fields["effort"] = runtime.model_effort(body["model"]) or None
            session = runtime.update_session(sid, **fields)
            if not session.parent_id and body.get("agent"):
                runtime.remember_agent(session.agent)
            if not session.parent_id and body.get("model"):
                runtime.remember_model(session.agent, body["model"])
            if not session.parent_id and isinstance(body.get("effort"), str):
                runtime.remember_effort(session.agent, body["effort"], runtime.session_json(session)["model"])
            return JSONResponse(runtime.session_json(session))
        if request.method == "DELETE":
            body = await _body(request)
            await runtime.delete_session(sid, drop_inputs=body.get("drop_inputs") is True)
            return Response(status_code=204)
        return JSONResponse(runtime.session_json(runtime.session(sid)))

    async def session_message_fork(request: Request) -> Response:
        if not request.headers.get("idempotency-key"):
            raise ValueError("Idempotency-Key is required for a message fork")
        body = await _body(request)
        message_id = body.get("message_id")
        if not isinstance(message_id, str) or not message_id:
            raise ValueError("message_id must be a non-empty string")
        return JSONResponse(runtime.fork_message(p(request, "id"), message_id), status_code=201)

    async def diagnostics(request: Request) -> Response:
        sid = p(request, "id")
        if request.method == "POST":
            runtime.session(sid)
            body = await request.json()
            if not isinstance(body.get("keep"), bool):
                raise ValueError("keep must be a boolean")
            await runtime.store.w.keep_diagnostics(sid, body["keep"])
        def view() -> dict[str, Any]:
            row = runtime.store.db.execute("select keep from session_diagnostics where session_id = ?", (sid,)).fetchone()
            return {"keep": bool(row and row[0]), "compaction": runtime.store.compaction(sid),
                    "waits": runtime.store.wait_lifecycle(sid)}
        return JSONResponse(await runtime.read_session(sid, view))

    async def stored_events(request: Request) -> Response:
        sid = p(request, "id")
        limit = min(int(request.query_params.get("limit") or 1000), 5000)
        types = [t for t in (request.query_params.get("type") or "").split(",") if t]
        after = int(request.query_params.get("after") or 0)

        def view() -> dict[str, Any]:
            store = runtime.store
            rows = store.events(sid, after=after, limit=limit, types=types or None)
            return {"events": rows, "counts": store.event_counts(sid), "more": len(rows) == limit,
                    "floor": store.log_floor(), "head": store.log_head(),
                    "generation": store.log_generation(),
                    "history_truncated": store.log_floor() > 0,
                    "compaction": store.compaction(sid)}
        return JSONResponse(await runtime.read_session(sid, view))

    def _inspector_target(request: Request) -> tuple[str, str | None]:
        sid = p(request, "id")
        runtime.session(sid)
        session = request.query_params.get("session") or None
        if session is not None:
            runtime.session(session)
        return sid, session

    async def native_inspector(request: Request) -> Response:
        from . import inspector_data as insp

        sid, session = _inspector_target(request)
        query = request.query_params
        if query.get("page") not in (None, "", "0"):
            raise ValueError("page was removed in inspector v2; use before=<next_before>")
        try:
            limit = int(query.get("limit") or insp.PAGE)
        except ValueError as exc:
            raise ValueError("limit must be an integer") from exc
        data = insp.inspect(
            runtime.store, sid, view=query.get("view", "Timing"), before=query.get("before") or None, limit=limit,
            session=session, q=query.get("q"), kind=query.get("kind"), status=query.get("status"),
            types=[t for t in (query.get("type") or "").split(",") if t])
        if not data["before"] and data["session"] == sid and data["view"] in ("Requests", "Raw"):
            if data["view"] == "Requests":
                parts = [("Snapshot", json.dumps(runtime.snapshot_json(sid), indent=2)),
                         ("Next request", json.dumps(await runtime.context_usage(sid), indent=2))]
                label = "Retained requests"
            else:
                parts = [("Session record", json.dumps(runtime.session_json(runtime.session(sid)), indent=2)),
                         ("Retained event counts", json.dumps(runtime.store.event_counts(sid), indent=2))]
                label = "Retained events"
            head = ""
            for name, body in parts:
                body, lost = insp.clip(body)
                head += f"{name}\n{body}\n\n"
                if lost:
                    data["omitted"].append({"kind": "section", "bytes": lost, "reason": f"{name} clipped to {insp.EXTRA_MAX} bytes"})
            data["text"] = head + label + "\n" + data["text"]
        return await ajson(data, headers={"cache-control": "no-store"})

    async def native_inspector_head(request: Request) -> Response:
        from . import inspector_data as insp

        sid, session = _inspector_target(request)
        return JSONResponse(insp.head(runtime.store, sid, session), headers={"cache-control": "no-store"})

    async def native_inspector_record(request: Request) -> Response:
        from . import inspector_data as insp

        sid = p(request, "id")
        runtime.session(sid)
        kind, ident = request.query_params.get("kind"), request.query_params.get("id")
        if not kind or not ident:
            raise ValueError("kind and id are required")
        found = insp.record(runtime.store, sid, kind, ident)
        if found is None:
            raise NotFound(f"no {kind} record {ident} in this session tree")
        return await ajson(found, headers={"cache-control": "no-store"})

    async def turns(request: Request) -> Response:
        """Turn summaries, oldest first: the newest page, or one page after/before a turn."""
        sid = p(request, "id")
        query = request.query_params
        return JSONResponse(await runtime.turn_summaries_async(
            sid, after=query.get("after") or None, before=query.get("before") or None,
            limit=min(int(query.get("limit") or TURN_PAGE), TURN_PAGE_MAX)))

    async def checks(request: Request) -> Response:
        """Which checks ran for the newest turn of this session's tree, and whether they still apply."""
        return JSONResponse(await runtime.checks.latest(p(request, "id")))

    async def snapshot(request: Request) -> Response:
        """A consistent view to rebuild client state, plus an event watermark.

        Apply events strictly after `watermark.head`. A selected session gets its
        last `message_limit` messages (default 200, at most 1,000); older history
        is available through the message endpoint.
        """
        sid = request.query_params.get("session") or None
        limit = max(1, min(int(request.query_params.get("message_limit") or 200), 1000))

        def view() -> dict[str, Any]:
            store = runtime.store
            selected = runtime.session(sid) if sid is not None else None  # NotFound for an unknown session
            data = store.state_snapshot(session_id=sid, message_limit=limit)
            data["_selected"] = selected
            data["running"] = store.running_turns()
            running = {turn["session_id"] for turn in data["running"]}
            busy = running | {s["parent_id"] for s in data["sessions"]
                              if s["id"] in running and s["parent_id"]}
            for session in data["sessions"]:
                session["status"] = "busy" if session["id"] in busy else "idle"
            data["held_sessions"] = [r["session_id"] for r in store.db.execute("select session_id from input_hold")]
            data["inputs"] = runtime.inputs.list()
            return data
        data = await runtime.read(view)
        data.pop("_selected")
        for session in data["sessions"]:
            session["attention"] = runtime.attention.peek(session["id"])
        data["approvals"] = [request_ for sid_, _, request_ in runtime.approvals.values()]
        data["questions"] = runtime.pending_questions()
        return await ajson(data, headers={"x-nexus-log-generation": data["watermark"]["generation"],
                                           "cache-control": "no-store"})

    async def children(request: Request) -> Response:
        return JSONResponse(await runtime.read_session(
            p(request, "id"), lambda: [runtime.session_json(s) for s in runtime.store.children(p(request, "id"))]))

    async def tree(request: Request) -> Response:
        return JSONResponse(runtime.tree(p(request, "id")))

    async def session_model(request: Request) -> Response:
        body = await _body(request)
        fields: dict[str, Any] = {"model": body["model"]}
        if body["model"] and not runtime.session(p(request, "id")).parent_id:
            remembered = runtime.model_effort(body["model"])
            if remembered is not None:
                fields["effort"] = remembered or None
        expected = _expected_revision(request, body)
        if expected is not None:
            fields["expected_revision"] = expected
        session = runtime.update_session(p(request, "id"), **fields)
        if not session.parent_id and body["model"]:
            runtime.remember_model(session.agent, body["model"])
        return JSONResponse(runtime.session_json(session))

    async def session_switch_cost(request: Request) -> Response:
        query = request.query_params
        return JSONResponse(runtime.switch_cost(p(request, "id"), model=query.get("model"), agent=query.get("agent")))

    async def session_agent(request: Request) -> Response:
        body = await _body(request)
        fields: dict[str, Any] = {"agent": body["agent"]}
        expected = _expected_revision(request, body)
        if expected is not None:
            fields["expected_revision"] = expected
        session = runtime.update_session(p(request, "id"), **fields)
        if not session.parent_id:
            runtime.remember_agent(session.agent)
        return JSONResponse(runtime.session_json(session))

    async def session_workspace_tools(request: Request) -> Response:
        sid = p(request, "id")
        runtime.activate_workspace_tools(sid, source="api")
        return JSONResponse(runtime.session_json(runtime.session(sid)))

    async def session_archive(request: Request) -> Response:
        sid = p(request, "id")
        body = await _body(request)
        return JSONResponse(runtime.session_json(runtime.archive_session(sid, archived=True, drop_inputs=body.get("drop_inputs") is True)))

    async def session_unarchive(request: Request) -> Response:
        sid = p(request, "id")
        return JSONResponse(runtime.session_json(runtime.archive_session(sid, archived=False)))

    async def session_directory(request: Request) -> Response:
        sid = p(request, "id")
        body = await _body(request)
        result = await runtime.change_directory(sid, body.get("directory"), source="api")
        payload = runtime.session_json(runtime.session(sid)) | {"change": result}
        return JSONResponse(payload, status_code=202 if result["status"] == "pending" else 200)

    async def session_worktrees(request: Request) -> Response:
        sid = p(request, "id")
        if request.method == "GET":
            return JSONResponse(await runtime.list_worktrees(sid))
        body = await _body(request)
        action = body.get("action")
        if action == "list":
            return JSONResponse(await runtime.list_worktrees(sid))
        if action == "create":
            return JSONResponse(await runtime.create_worktree(
                sid, body.get("path"), body.get("branch"), body.get("base")))
        if action == "delete":
            return JSONResponse(await runtime.delete_worktree(sid, body.get("path")))
        raise ValueError("action must be 'list', 'create' or 'delete'")

    async def prompt(request: Request) -> Response:
        body = await _body(request)
        mutation = getattr(request.state, "mutation", None)
        if runtime.session(p(request, "id")).kind == "manager":
            if body.get("images") or body.get("pastes") or body.get("mode", "send") != "send":
                raise ValueError("Manager session prompts accept text in send mode only")
            result = await runtime.manager.typed_session(p(request, "id"), body.get("text"))
            if mutation is not None:
                result = {**result, "idempotency_key": mutation["key"]}
            return JSONResponse(result, status_code=202)
        if body.get("mode") == "interrupt":
            result = await runtime.interrupt_prompt(p(request, "id"), str(body.get("text", "")), images=body.get("images"), pastes=body.get("pastes"), mutation=mutation, typed=True)
        else:
            result = runtime.prompt(p(request, "id"), str(body.get("text", "")), images=body.get("images"), pastes=body.get("pastes"), mutation=mutation, mode=body.get("mode", "send"), typed=True)
        if mutation is not None:
            result = {**result, "idempotency_key": mutation["key"]}
        return JSONResponse(result, status_code=202)

    async def shell(request: Request) -> Response:
        body = await _body(request)
        command = body.get("command", "")
        if not isinstance(command, str):
            raise TypeError("command must be a string")
        return JSONResponse(await runtime.shell(p(request, "id"), command))

    async def session_inputs(request: Request) -> Response:
        sid = p(request, "id")
        return JSONResponse(await runtime.read_session(
            sid, lambda: {"inputs": runtime.inputs.list(sid), "held": runtime.inputs.held(sid)}))

    async def session_input(request: Request) -> Response:
        sid, iid = p(request, "id"), p(request, "iid")
        runtime.session(sid)
        if request.method == "DELETE":
            held = runtime.inputs.held(sid)
            item = runtime.inputs.remove(sid, iid)
            runtime.bus.publish("input.removed", item, session_id=sid)
            if held and not runtime.inputs.held(sid):
                runtime.bus.publish("input.held", {"session_id": sid, "held": False}, session_id=sid)
            return JSONResponse(item)
        body = await _body(request)
        item = await runtime.read_session(sid, lambda: runtime.inputs.get(sid, iid))
        parts = None
        if "text" in body:
            text = body["text"]
            if not isinstance(text, str):
                raise TypeError("text must be a string")
            parts = [part for part in item["parts"] if part.get("type") != "text" or part.get("collapsed") or str(part.get("text", "")).startswith("[Image ")]
            if text:
                parts.insert(0, {"type": "text", "text": text})
            if not parts:
                raise ValueError("input cannot be empty")
        if body.get("mode") == "interrupt":
            return JSONResponse(await runtime.interrupt_input(sid, iid, parts))
        item = runtime.inputs.update(sid, iid, mode=body.get("mode"), parts=parts)
        runtime.bus.publish("input.updated", item, session_id=sid)
        return JSONResponse(item)

    async def move_input(request: Request) -> Response:
        sid = p(request, "id")
        runtime.session(sid)
        body = await _body(request)
        if not isinstance(body.get("before"), str):
            raise TypeError("before must be an input id")
        item = runtime.inputs.move(sid, p(request, "iid"), body["before"])
        runtime.bus.publish("input.updated", item, session_id=sid)
        return JSONResponse({"input": item, "inputs": await runtime.read_session(sid, lambda: runtime.inputs.list(sid))})

    async def next_input(request: Request) -> Response:
        return JSONResponse(runtime.release_input(p(request, "id")), status_code=202)

    async def session_continue(request: Request) -> Response:
        mutation = getattr(request.state, "mutation", None)
        result = runtime.continue_session(p(request, "id"), mutation=mutation)
        if mutation is not None:
            result = {**result, "idempotency_key": mutation["key"]}
        return JSONResponse(result, status_code=202)

    async def interrupt(request: Request) -> Response:
        runtime.session(p(request, "id"))
        await runtime.interrupt(p(request, "id"))
        return Response(status_code=204)

    async def session_seen(request: Request) -> Response:
        runtime.mark_seen(p(request, "id"))
        await runtime.attention.settle()
        return Response(status_code=204)

    async def attention_list(request: Request) -> Response:
        return JSONResponse(await runtime.read(runtime.attention.listing))

    async def attention_seen(request: Request) -> Response:
        body = await _body(request)
        ids = body.get("ids")
        if ids is not None and (not isinstance(ids, list) or not all(isinstance(i, str) for i in ids)):
            raise TypeError("ids must be a list of session ids")
        marked = runtime.attention.unseen_ids(ids)
        runtime.attention.seen(*marked)
        for sid in marked:
            runtime.bus.publish("session.seen", {"session": sid, "root": sid}, session_id=sid, durable=False)
        await runtime.attention.settle()
        return JSONResponse({"seen": marked})

    async def messages(request: Request) -> Response:
        sid = p(request, "id")
        if "limit" in request.query_params or "before" in request.query_params:  # a page: K6
            try:
                limit = max(1, min(500, int(request.query_params.get("limit", "100"))))
                before = int(request.query_params["before"]) if request.query_params.get("before") else None
            except ValueError:
                raise ValueError("limit and before must be integers") from None
            if request.query_params.get("turns") in ("1", "true"):  # older history: the turns covering the page too
                if before is None:
                    raise ValueError("turns needs before")
                return await ajson(await runtime.older_history_async(sid, before=before, limit=limit))
            return await ajson(await runtime.read_session(
                sid, lambda: runtime.store.messages_page(sid, before=before, limit=limit)))
        return await ajson(await runtime.read_session(
            sid, lambda: [message_json(m) for m in runtime.store.messages(sid)]))

    async def session_totals(ledger: dict[str, Any]) -> dict[str, Any]:
        """Tokens and models.dev cost of the whole session. `cost` is None when any model's price is unknown."""
        try:
            catalog_data, _ = await catalog.load()
        except (OSError, ValueError, TypeError):  # offline and no cache: the token totals are still known
            catalog_data = {}
        return await asyncio.to_thread(catalog.ledger_totals, catalog_data, ledger["models"])

    async def context(request: Request) -> Response:
        sid = p(request, "id")
        summary = request.query_params.get("summary") in ("1", "true")
        breakdown = request.query_params.get("breakdown") in ("1", "true")
        data = await runtime.context_usage(sid, summary=summary, breakdown=breakdown)
        if summary:  # the figures only, not the request body
            keys = ("used", "window", "exact", "context_complete")
            keys += ("parts", "parts_exact", "stats") if breakdown else ()
            data = {k: data[k] for k in keys if k in data}
        if summary or breakdown:
            ledger = await runtime.read_session(sid, lambda: runtime.store.session_usage(sid))
            totals = await session_totals(ledger)
            if summary:
                data["totals"] = totals
            if breakdown:
                data["stats"]["cost"] = (totals.get("cost") or {}).get("total")
        return await ajson(data)

    async def subagent_usage(request: Request) -> Response:
        sid = p(request, "id")

        def read():
            rows = {}
            for child in runtime.store.descendants(sid):
                model = runtime.session_json(child)["model"] or ""
                measured = (runtime.measured_input(child.id, model)
                            if model.partition("/")[0] not in ("claude-code", "agy") else None)
                rows[child.id] = (model, measured, runtime.store.session_counts(child.id)["tool_calls"],
                                  runtime.store.session_usage(child.id)["models"])
            return rows

        rows = await runtime.read_session(sid, read)
        if not rows:
            return JSONResponse({})
        try:
            catalog_data, _ = await catalog.load()
        except (OSError, ValueError, TypeError):
            catalog_data = {}

        def summarize():
            windows = {}
            result = {}
            for child_id, (model, used, calls, ledger) in rows.items():
                if used is not None and model not in windows:
                    try:
                        provider, _, model_id = model.partition("/")
                        windows[model] = next((m.context for m in catalog.models_for(catalog_data, provider)
                                               if m.id == model_id), None)
                    except (ValueError, TypeError, KeyError):
                        windows[model] = None
                cost = catalog.ledger_totals(catalog_data, ledger)["cost"] if ledger else None
                result[child_id] = {"used": used, "window": windows.get(model) if used is not None else None,
                                    "tool_calls": calls, "cost": cost["total"] if cost is not None else None}
            return result

        return await ajson(await asyncio.to_thread(summarize), headers={"cache-control": "no-store"})

    async def open_session(request: Request) -> Response:
        """One bounded bundle to open a session: row, starting context, newest messages and their turns."""
        try:
            limit = max(1, min(500, int(request.query_params.get("limit", "200"))))
        except ValueError:
            raise ValueError("limit must be an integer") from None
        return await ajson(await runtime.open_session_async(p(request, "id"), limit=limit),
                           headers={"cache-control": "no-store"})

    async def draft_context(request: Request) -> Response:
        body = await _body(request)
        target = runtime.project(body["project"]) if body.get("project") else runtime.open_project(body["directory"])
        return JSONResponse(await runtime.draft_context(
            target, model=body.get("model"), effort=body.get("effort"), agent=body.get("agent"),
            disabled_tools=body.get("disabled_tools"), worktree=body.get("worktree", False)))

    async def btw(request: Request) -> Response:
        if request.method == "GET":
            return JSONResponse(runtime.btw_state(p(request, "id")))
        body = await _body(request)
        question = body.get("question", "")
        if not isinstance(question, str):
            raise TypeError("question must be a string")
        return JSONResponse(await runtime.btw(p(request, "id"), question, request_id=body.get("request_id")))

    async def handoff(request: Request) -> Response:
        return JSONResponse(await runtime.handoff(p(request, "id")), status_code=201)

    async def handoff_stop(request: Request) -> Response:
        return JSONResponse(await runtime.stop_handoff(p(request, "id"), p(request, "hid")))

    async def handoff_remove(request: Request) -> Response:
        return JSONResponse(runtime.remove_handoff(p(request, "id"), p(request, "hid")))

    async def session_snapshot_json(request: Request) -> Response:
        return await ajson(runtime.snapshot_json(p(request, "id")))

    async def session_export(request: Request) -> Response:
        sid = p(request, "id")
        runtime.session(sid)  # 404 before opening the read-only view
        format_, scope = export.check_options(
            request.query_params.get("format"), request.query_params.get("scope"))
        try:
            view = export.ExportView(runtime.store.path, sid, scope, running=set(runtime.turns))
        except KeyError as exc:
            raise NotFound(str(exc)) from exc
        chunks = export.stream(view, format_)
        name = export.filename(sid, scope, format_, view.boundary.generated)
        return ExportResponse(
            _stream_export(chunks), view=view,
            media_type=export.MEDIA_TYPES[format_],
            headers={
                "content-disposition": f'attachment; filename="{name}"',
                "cache-control": "no-store",
                "x-nexus-export-format-version": str(export.FORMAT_VERSION),
                "x-nexus-export-boundary": f"event:{view.boundary.event_id};seq:{view.boundary.seq}",
                "x-nexus-log-generation": view.boundary.generation,
                "x-nexus-log-floor": str(view.boundary.floor),
            },
        )

    async def permissions(request: Request) -> Response:
        runtime.session(p(request, "id"))
        return JSONResponse(runtime.pending_approvals(p(request, "id")))

    async def permission_reply(request: Request) -> Response:
        body = await _body(request)
        reply = body.get("reply")
        if reply not in ("allow", "deny"):
            raise ValueError("reply must be 'allow' or 'deny'")
        scope, note = body.get("scope", "once"), body.get("note", "")
        if not isinstance(scope, str) or not isinstance(note, str):
            raise TypeError("scope and note must be strings")
        runtime.reply(p(request, "id"), p(request, "pid"), reply == "allow", scope=scope, note=note)
        return Response(status_code=204)

    async def grants(request: Request) -> Response:
        runtime.session(p(request, "id"))
        if request.method == "DELETE":
            runtime.clear_grants(p(request, "id"))
            return Response(status_code=204)
        return JSONResponse({"grants": runtime.session_grants(p(request, "id"))})

    async def questions(request: Request) -> Response:
        sid = p(request, "id")
        runtime.session(sid)
        return JSONResponse(runtime.pending_questions(sid))

    async def all_questions(request: Request) -> Response:
        return JSONResponse(runtime.pending_questions())

    async def question_reply(request: Request) -> Response:
        sid = p(request, "id")
        runtime.session(sid)
        body = await _body(request)
        runtime.reply_question(sid, p(request, "qid"), body.get("answers"))
        return Response(status_code=204)

    async def kernels(request: Request) -> Response:
        summary = request.query_params.get("summary", "").lower() in ("1", "true", "yes")
        return JSONResponse([k.json(summary=summary) for k in runtime.kernels.items.values()])

    async def bash_jobs(request: Request) -> Response:
        return JSONResponse([job.json() for job in runtime.jobs.list()])

    async def bash_job(request: Request) -> Response:
        jid = p(request, "id")
        if jid not in runtime.jobs.items:
            raise NotFound(f"no bash job {jid}")
        if request.method == "DELETE":
            await runtime.jobs.kill(jid, root=None, user=True)
            return Response(status_code=204)
        return JSONResponse(runtime.jobs.get(jid).json(output=True))

    async def kernel(request: Request) -> Response:
        kid = p(request, "id")
        if kid not in runtime.kernels.items:
            raise NotFound(f"no kernel {kid}")
        if request.method == "DELETE":
            try:
                await runtime.kernels.delete(kid)
            except ToolError as exc:
                raise Busy(str(exc)) from exc
            runtime.bus.publish("kernel.deleted", {"id": kid})
            return Response(status_code=204)
        return JSONResponse(runtime.kernels.get(kid).json())

    async def client_view(request: Request) -> Response:
        body = await _body(request)
        stream_id = _view_text(body.get("stream_id"), "stream_id", required=True)
        client_id = _view_text(body.get("client_id"), "client_id", required=True)
        project_id = _view_text(body.get("project"), "project")
        session_id = _view_text(body.get("session"), "session")
        panel = _view_text(body.get("panel"), "panel")
        if project_id is not None:
            project = runtime.project(project_id)
        else:
            project = None
        if session_id is not None:
            session = runtime.session(session_id)
            if project is not None and session.project_id != project.id:
                raise ValueError("session does not belong to project")
            project_id = session.project_id
        view = client_views.report(
            stream_id, client_id, project=project_id, session=session_id, panel=panel)
        # Do not echo the capability that authorized this report.
        view.pop("stream_id", None)
        return JSONResponse(view, headers={"cache-control": "no-store"})

    async def manager_status(request: Request) -> Response:
        return JSONResponse(runtime.manager.status(), headers={"cache-control": "no-store"})

    async def manager_episodes(request: Request) -> Response:
        return JSONResponse([{"id": s.id, "created": s.created, "updated": s.updated, "continued_from": s.continued_from,
                              "model": s.model} for s in runtime.manager.episodes()])

    async def manager_context(request: Request) -> Response:
        return JSONResponse(runtime.manager.context_view(), headers={"cache-control": "no-store"})

    async def manager_audit(request: Request) -> Response:
        try:
            limit = max(1, min(500, int(request.query_params.get("limit", "100"))))
        except ValueError:
            raise ValueError("limit must be an integer") from None
        return JSONResponse(await runtime.store.r.audit(limit=limit, tool=request.query_params.get("tool") or None))

    async def manager_soul(request: Request) -> Response:
        from .manager import soul as soul_mod

        applies = "next_voice_call"
        if request.method == "PUT":
            body = await _body(request)
            text = body.get("text")
            if not isinstance(text, str):
                raise TypeError("text must be a string")
            revision = body.get("revision")
            if revision is not None and not isinstance(revision, str):
                raise TypeError("revision must be a string")
            async with manager_files_lock:
                current = soul_mod.soul_revision()
                if revision is not None and revision != current:
                    return JSONResponse({"error": "conflict", "text": soul_mod.read_soul(),
                                         "revision": current}, status_code=409,
                                        headers={"cache-control": "no-store"})
                try:
                    written = soul_mod.write_soul(text)
                except ValueError as exc:
                    raise ValueError(str(exc)) from None
                new_revision = soul_mod.soul_revision()
            return JSONResponse({"text": written, "revision": new_revision, "limit": soul_mod.MAX_SOUL_CHARS,
                                 "applies": applies}, headers={"cache-control": "no-store"})
        async with manager_files_lock:
            text = soul_mod.read_soul()
            revision = soul_mod.soul_revision()
        return JSONResponse({"text": text, "revision": revision, "limit": soul_mod.MAX_SOUL_CHARS,
                             "applies": applies}, headers={"cache-control": "no-store"})

    async def manager_memory(request: Request) -> Response:
        from .manager import memory as memory_mod

        applies = "next_episode"
        if request.method == "PUT":
            body = await _body(request)
            text = body.get("text")
            if not isinstance(text, str):
                raise TypeError("text must be a string")
            revision = body.get("revision")
            if revision is not None and not isinstance(revision, str):
                raise TypeError("revision must be a string")
            async with manager_files_lock:
                current = memory_mod.memory_revision()
                if revision is not None and revision != current:
                    return JSONResponse({"error": "conflict", "text": memory_mod.read_memory(),
                                         "revision": current}, status_code=409,
                                        headers={"cache-control": "no-store"})
                try:
                    written = memory_mod.write_memory(text)
                except ValueError as exc:
                    raise ValueError(str(exc)) from None
                new_revision = memory_mod.memory_revision()
            return JSONResponse({"text": written, "revision": new_revision, "limit": memory_mod.MAX_MEMORY_CHARS,
                                 "applies": applies}, headers={"cache-control": "no-store"})
        async with manager_files_lock:
            text = memory_mod.read_memory()
            revision = memory_mod.memory_revision()
        return JSONResponse({"text": text, "revision": revision, "limit": memory_mod.MAX_MEMORY_CHARS,
                             "applies": applies}, headers={"cache-control": "no-store"})

    async def manager_session(request: Request) -> Response:
        if request.method == "POST":
            return JSONResponse(await runtime.manager.debug_session(), headers={"cache-control": "no-store"})
        session = runtime.manager.current_episode()
        return JSONResponse(runtime.manager.session_json(session) if session else None, headers={"cache-control": "no-store"})

    async def manager_live_stop(request: Request) -> Response:
        body = await _body(request)
        ignored = await runtime.manager.live_stop(
            _view_text(body.get("stream_id"), "stream_id", required=True) or "",
            call_id=_view_text(body.get("call_id"), "call_id"))
        if ignored:
            return JSONResponse({"ok": True, "ignored": True})
        return Response(status_code=204)

    async def start_manager_call(stream_id: str, client_id: str, *, audio: bool) -> dict[str, Any]:
        return await runtime.manager.start(stream_id, client_id, audio=audio)

    async def manager_start(request: Request) -> Response:
        body = await _body(request)
        stream_id = _view_text(body.get("stream_id"), "stream_id", required=True) or ""
        client_id = _view_text(body.get("client_id"), "client_id", required=True) or ""
        audio = body.get("audio", True)
        if not isinstance(audio, bool):
            raise TypeError("audio must be a boolean")
        return JSONResponse(await start_manager_call(stream_id, client_id, audio=audio),
                            headers={"cache-control": "no-store"})

    async def manager_wake(request: Request) -> Response:
        nonlocal config_revision
        body = await _body(request)
        stream_id = _view_text(body.get("stream_id"), "stream_id", required=True) or ""
        client_id = _view_text(body.get("client_id"), "client_id", required=True) or ""
        async with config_lock:
            current = config.read()
            enabled_now = not current["values"]["manager"]["enabled"]
            if enabled_now:
                try:
                    result = config.patch(current["revision"], {"manager.enabled": True}, [])
                except ConfigConflict as exc:
                    return JSONResponse({"error": str(exc), "code": "revision_conflict"}, status_code=409)
                config_revision = result["revision"]
                runtime.bus.publish("config.changed", {"revision": config_revision})
        result = await start_manager_call(stream_id, client_id, audio=True)
        return JSONResponse({**result, "enabled_now": enabled_now}, headers={"cache-control": "no-store"})

    async def manager_stop(request: Request) -> Response:
        body = await _body(request)
        ignored = await runtime.manager.stop(
            _view_text(body.get("stream_id"), "stream_id", required=True) or "",
            call_id=_view_text(body.get("call_id"), "call_id"))
        if ignored:
            return JSONResponse({"ok": True, "ignored": True})
        return Response(status_code=204)

    async def manager_say(request: Request) -> Response:
        body = await _body(request)
        result = runtime.manager.say(_view_text(body.get("stream_id"), "stream_id", required=True) or "",
                                     body.get("text"), body.get("source"))
        return JSONResponse(result, status_code=202)

    async def manager_cancel(request: Request) -> Response:
        body = await _body(request)
        result = await runtime.manager.cancel(_view_text(body.get("stream_id"), "stream_id", required=True) or "")
        result["speech_stopped"] = speech.stop()  # barge-in: the sentence being synthesised stops too
        return JSONResponse(result)

    async def manager_consent(request: Request) -> Response:
        body = await _body(request)
        accept = body.get("accept")
        if not isinstance(accept, bool):
            raise TypeError("accept must be a boolean")
        shown = body.get("version")
        if accept and shown != NOTICE_VERSION:
            raise ValueError(f"version must be the notice version being acknowledged ({NOTICE_VERSION})")
        provider = body.get("provider")
        if provider is not None and provider != "codex":
            raise ValueError("provider must be omitted (the Manager's model) or \"codex\" (GPT-Live)")
        ref = LIVE_CONSENT_REF if provider == "codex" else runtime.manager.settings()["model"]
        return JSONResponse(runtime.manager.consent.set(ref, accept))

    async def manager_live_start(request: Request) -> Response:
        body = await _body(request)
        return JSONResponse(await runtime.manager.live_start(
            _view_text(body.get("stream_id"), "stream_id", required=True) or ""),
            headers={"cache-control": "no-store"})

    async def manager_live_audio(websocket: WebSocket) -> None:
        """Raw call audio: binary frames of PCM16 mono 24 kHz both ways. Holder only; the token and the stream id
        are query parameters because a browser cannot set headers on a WebSocket."""
        if token and not hmac.compare_digest(websocket.query_params.get("token", ""), token):
            await websocket.close(code=4401)
            return
        try:
            voice = runtime.manager.live_voice(websocket.query_params.get("stream_id", ""))
        except Forbidden:
            await websocket.close(code=4403)
            return
        await websocket.accept()
        await voice.attach_client(websocket)

    async def manager_activity(request: Request) -> Response:
        body = await _body(request)
        listening, speaking = body.get("listening"), body.get("speaking")
        if not isinstance(listening, bool) or not isinstance(speaking, bool):
            raise TypeError("listening and speaking must be booleans")
        runtime.manager.activity(_view_text(body.get("stream_id"), "stream_id", required=True) or "",
                                 listening, speaking)
        return Response(status_code=204)

    async def manager_card_dismiss(request: Request) -> Response:
        body = await _body(request)
        card_id = _view_text(body.get("card_id"), "card_id", required=True) or ""
        runtime.manager.dismiss_card(_view_text(body.get("stream_id"), "stream_id"), card_id)
        return Response(status_code=204)  # a stale card id (an older card) changes nothing

    async def manager_card_choose(request: Request) -> Response:
        body = await _body(request)
        card_id = _view_text(body.get("card_id"), "card_id", required=True) or ""
        option = _view_text(body.get("option"), "option", required=True) or ""
        result = runtime.manager.choose_card(card_id, option)
        return JSONResponse(result, status_code=202)

    async def manager_navigate_result(request: Request) -> Response:
        body = await _body(request)
        ok, reason = body.get("ok"), body.get("reason")
        if not isinstance(ok, bool) or not (reason is None or isinstance(reason, str)):
            raise TypeError("ok must be a boolean and reason a string")
        request_id = _view_text(body.get("request_id"), "request_id", required=True) or ""
        runtime.manager.navigate_result(
            _view_text(body.get("stream_id"), "stream_id", required=True) or "", request_id, ok,
            reason[:300] if reason else None)
        return Response(status_code=204)  # an unknown or late request id is ignored

    async def presence(request: Request) -> Response:
        body = await _body(request)
        client = _view_text(body.get("client"), "client", required=True)
        if body.get("active") is not True:
            raise ValueError("active must be true")
        push.record_presence(client or "")
        return Response(status_code=204)

    async def push_vapid(request: Request) -> Response:
        return JSONResponse({"publicKey": await asyncio.to_thread(push.public_key)},
                            headers={"cache-control": "no-store"})

    async def push_subscriptions(request: Request) -> Response:
        body = await _body(request)
        if request.method == "POST":
            await asyncio.to_thread(push.subscribe, body)
        else:
            await asyncio.to_thread(push.unsubscribe, body)
        return Response(status_code=204)

    async def push_test(request: Request) -> Response:
        return JSONResponse(await push.send_test())

    async def events(request: Request) -> Response:
        only = request.query_params.get("session") or None
        if only is not None:
            runtime.session(only)  # an unknown filter cannot be followed; the client must resync
        store = runtime.store
        generation = store.log_generation()
        # An explicit query cursor wins over an automatic `Last-Event-ID`, so a client can
        # always decide where to resume from a script or a stored position.
        supplied = request.query_params.get("cursor") if "cursor" in request.query_params else request.headers.get("last-event-id")
        after = parse_cursor(supplied, generation=generation, head=store.log_head(), floor=store.log_floor()) \
            if supplied is not None else None
        stream = Stream.open(store, runtime.bus, after=after, session_id=only)
        client_views.attach(stream)  # dropped by the stream's close listener on disconnect
        connected = {
            "version": VERSION, "generation": stream.generation, "head": stream.head,
            "head_cursor": format_cursor(stream.generation, stream.head),
            "resumed_from": after, "session": only, "floor": store.log_floor(),
            "stream_id": stream.stream_id,
        }

        async def body() -> AsyncIterator[str]:
            yield f"event: server.connected\ndata: {json_dumps(connected).decode()}\n\n"
            async for event in stream.events():
                yield sse(event)

        return EventStreamResponse(
            body(), stream=stream, media_type="text/event-stream",
            headers={"cache-control": "no-cache", "x-nexus-log-generation": stream.generation,
                     "x-accel-buffering": "no"},
        )

    async def inspector(request: Request) -> Response:
        # No data in the page itself, so no token needed to load it; every API call it makes needs the token.
        return HTMLResponse(INSPECTOR.read_text(), headers={"content-security-policy": INSPECTOR_CSP, "cache-control": "no-store",
                                                            "referrer-policy": "no-referrer"})

    _file_greps: dict[tuple[str, str, str], asyncio.Task[dict[str, Any]]] = {}
    routes = [
        Route("/inspector", inspector),
        Route("/api/info", route(info)),
        Route("/api/restart", route(restart), methods=["POST"]),
        Route("/api/debug/perf", route(perf_report)),
        Route("/api/config", route(config_api), methods=["GET", "PATCH"]),
        Route("/api/question", route(all_questions)),
        Route("/api/bash", route(bash_jobs)),
        Route("/api/bash/{id}", route(bash_job), methods=["GET", "DELETE"]),
        Route("/api/kernel", route(kernels)),
        Route("/api/kernel/{id}", route(kernel), methods=["GET", "DELETE"]),
        Route("/api/provider", route(providers)),
        Route("/api/provider/{id}/login", route(provider_login), methods=["GET", "POST", "DELETE"]),
        Route("/api/provider/{id}/account", route(provider_account), methods=["POST", "PATCH", "DELETE"]),
        Route("/api/usage", route(provider_limits), methods=["GET", "POST"]),
        Route("/api/session/{id}/usage", route(session_usage_totals)),
        Route("/api/model", route(models)),
        Route("/api/model/last", route(last_model), methods=["GET", "POST"]),
        Route("/api/snapshot", route(snapshot)),
        Route("/api/attention", route(attention_list)),
        Route("/api/attention/seen", route(attention_seen), methods=["POST"]),
        Route("/api/agent", route(agent_list)),
        Route("/api/agent/{name}", route(agent_one)),
        Route("/api/agent/{name}/customize", route(agent_customize), methods=["POST"]),
        Route("/api/agent/{name}/reset", route(agent_reset), methods=["POST"]),
        Route("/api/extension", route(extension_list)),
        Route("/api/voice", route(voice_status)),
        Route("/api/voice/transcribe", route(voice_transcribe), methods=["POST"]),
        Route("/api/voice/stt/prepare", route(voice_stt_prepare), methods=["POST"]),
        Route("/api/voice/stt/download", route(voice_stt_download), methods=["POST"]),
        Route("/api/voice/tts/download", route(voice_tts_download), methods=["POST"]),
        Route("/api/voice/{target}", route(voice_remove), methods=["DELETE"]),
        Route("/api/voice/speak", route(voice_speak), methods=["POST"]),
        Route("/api/voice/speak/stop", route(voice_speak_stop), methods=["POST"]),
        Route("/api/presence", route(presence), methods=["POST"]),
        Route("/api/push/vapid", route(push_vapid)),
        Route("/api/push/subscriptions", route(push_subscriptions), methods=["POST", "DELETE"]),
        Route("/api/push/test", route(push_test), methods=["POST"]),
        Route("/api/search/service", route(search_service_status)),
        Route("/api/browser", route(browser_status)),
        Route("/api/session/{id}/browser", route(session_browser)),
        Route("/api/session/{id}/image", route(session_image)),
        Route("/api/session/{id}/browser/user", route(session_browser_chrome), methods=["DELETE"]),
        Route("/api/browser/install", route(browser_install), methods=["POST"]),
        Route("/api/browser/clear", route(browser_clear), methods=["POST"]),
        Route("/api/browser/show", route(browser_show), methods=["POST"]),
        Route("/api/browser/hide", route(browser_hide), methods=["POST"]),
        Route("/api/browser/viewer", route(browser_viewer)),
        Route("/api/browser/client", route(browser_client), methods=["POST"]),
        Route("/api/browser/ext/comment", ext_route(browser_ext_comment), methods=["POST"]),
        Route("/api/browser/ext/transcribe", ext_route(browser_ext_transcribe), methods=["POST"]),
        Route("/api/browser/ext/state", ext_route(browser_ext_state)),
        WebSocketRoute("/api/browser/ext/connect", browser_ext_connect),
        Route("/api/browser/tabs", route(browser_tabs), methods=["GET", "POST"]),
        Route("/api/browser/tabs/{id}", route(browser_tab), methods=["DELETE"]),
        Route("/api/browser/tabs/{id}/front", route(browser_tab_front), methods=["POST"]),
        Route("/api/browser/tabs/{id}/input", route(browser_tab_input), methods=["POST"]),
        Route("/api/browser/tabs/{id}/comment", route(browser_tab_comment), methods=["POST"]),
        Route("/api/browser/tabs/{id}/inspect", route(browser_tab_inspect), methods=["POST"]),
        Route("/api/browser/tabs/{id}/hit-test/point", route(browser_tab_hit_point), methods=["POST"]),
        Route("/api/browser/tabs/{id}/hit-test/rect", route(browser_tab_hit_rect), methods=["POST"]),
        Route("/api/browser/tabs/{id}/selection", route(browser_tab_selection), methods=["POST"]),
        Route("/api/browser/tabs/{id}/animations", route(browser_tab_animations), methods=["POST"]),
        Route("/api/browser/tabs/{id}/screenshot", route(browser_tab_screenshot)),
        Route("/api/search/service/start", route(search_service_start), methods=["POST"]),
        Route("/api/services", route(services_status)),
        Route("/api/services/{id}/start", route(services_start), methods=["POST"]),
        Route("/api/lsp", route(lsp_status)),
        Route("/api/lsp/{language}", route(lsp_set), methods=["PATCH"]),
        Route("/api/lsp/{language}/stop", route(lsp_stop), methods=["POST"]),
        Route("/api/mcp", route(mcp_list)),
        Route("/api/mcp", route(mcp_add), methods=["POST"]),
        Route("/api/mcp/{name}/login", route(mcp_login), methods=["GET", "POST", "DELETE"]),
        Route("/api/project/{id}/mcp/{name}/login", route(mcp_login), methods=["GET", "POST", "DELETE"]),
        Route("/api/project/{id}/mcp", route(project_mcp_add), methods=["POST"]),
        *(Route(f"/api/mcp/{{name}}/{what}", route(mcp_extra_route(what)))
          for what in ("resources", "resource", "prompts", "prompt")),
        *(Route(f"/api/project/{{id}}/mcp/{{name}}/{what}", route(project_mcp_extra_route(what)))
          for what in ("resources", "resource", "prompts", "prompt")),
        Route("/api/mcp/{name}", route(mcp_one), methods=["GET"]),
        Route("/api/mcp/{name}", route(mcp_replace), methods=["PUT", "PATCH", "DELETE"]),
        Route("/api/mcp/{name}/restart", route(mcp_restart), methods=["POST"]),
        Route("/api/automation", route(automations), methods=["GET", "POST"]),
        Route("/api/automation/{id}", route(automation_one), methods=["GET", "PUT", "DELETE"]),
        *(Route(f"/api/automation/{{id}}/{action}", route(automation_action(action)), methods=["POST"])
          for action in ("pause", "resume", "run")),
        Route("/api/scheduled-sends", route(scheduled_sends), methods=["GET", "POST"]),
        Route("/api/scheduled-sends/{id}", route(scheduled_send_one), methods=["DELETE"]),
        Route("/api/scheduled-sends/{id}/send-now", route(scheduled_send_now), methods=["POST"]),
        Route("/api/skill", route(skill_list)),
        Route("/api/skill/preview", route(skill_preview), methods=["POST"]),
        Route("/api/skill/install", route(skill_install), methods=["POST"]),
        Route("/api/skill/{name}", route(skill_one)),
        Route("/api/skill/{name}/reveal", route(skill_reveal), methods=["POST"]),
        Route("/api/project", route(projects), methods=["GET", "POST"]),
        Route("/api/project/pick", route(project_pick), methods=["POST"]),
        Route("/api/project/{id}", route(project), methods=["GET", "PATCH", "DELETE"]),
        Route("/api/project/{id}/move", route(project_move), methods=["POST"]),
        Route("/api/project/{id}/remove", route(project_remove), methods=["POST"]),
        Route("/api/project/{id}/worktrees", route(project_worktrees)),
        Route("/api/project/{id}/worktree/review", route(project_worktree_review)),
        Route("/api/project/{id}/worktree/integrate", route(project_worktree_integrate), methods=["POST"]),
        Route("/api/project/{id}/git", route(project_git)),
        Route("/api/project/{id}/git/diff", route(project_git_diff)),
        Route("/api/project/{id}/git/file", route(project_git_file)),
        Route("/api/project/{id}/git/live", route(project_git_live)),
        Route("/api/project/{id}/git/log", route(project_git_log)),
        Route("/api/project/{id}/git/commit", route(project_git_commit)),
        Route("/api/project/{id}/git/commit/diff", route(project_git_commit_diff)),
        Route("/api/project/{id}/git/blame", route(project_git_blame)),
        Route("/api/project/{id}/git/stash", route(project_git_stash)),
        Route("/api/project/{id}/git/output", route(project_git_output)),
        Route("/api/project/{id}/git/action", route(project_git_action), methods=["POST"]),
        Route("/api/project/{id}/mcp", route(project_mcp_list)),
        Route("/api/project/{id}/mcp/{name}/restart", route(project_mcp_restart), methods=["POST"]),
        Route("/api/project/{id}/mcp/{name}", route(project_mcp_one), methods=["GET"]),
        Route("/api/project/{id}/mcp/{name}", route(project_mcp_replace), methods=["PUT", "PATCH", "DELETE"]),
        Route("/api/project/{id}/files", route(project_files), methods=["GET", "POST"]),
        Route("/api/project/{id}/watch", route(project_watch), methods=["POST"]),
        Route("/api/project/{id}/file", route(project_file), methods=["GET", "PUT"]),
        Route("/api/project/{id}/file/raw", route(project_file_raw)),
        Route("/api/project/{id}/file/open", route(project_file_open), methods=["POST"]),
        Route("/api/project/{id}/files/exists", route(project_files_exists), methods=["POST"]),
        Route("/api/project/{id}/files/search", route(project_file_search)),
        Route("/api/project/{id}/files/grep", route(project_file_grep)),
        Route("/api/project/{id}/prompts", route(project_prompts)),
        Route("/api/search", route(search)),
        Route("/api/artifact/{id}", route(artifact_one)),
        Route("/api/session", route(sessions), methods=["GET", "POST"]),
        Route("/api/draft/context", route(draft_context), methods=["POST"]),
        Route("/api/draft/agent", route(draft_agent)),
        Route("/api/session/{id}", route(session), methods=["GET", "PATCH", "DELETE"]),
        Route("/api/session/{id}/fork", route(session_message_fork), methods=["POST"]),
        Route("/api/session/{id}/model", route(session_model), methods=["POST"]),
        Route("/api/session/{id}/switch-cost", route(session_switch_cost)),
        Route("/api/session/{id}/agent", route(session_agent), methods=["POST"]),
        Route("/api/session/{id}/workspace-tools", route(session_workspace_tools), methods=["POST"]),
        Route("/api/session/{id}/archive", route(session_archive), methods=["POST"]),
        Route("/api/session/{id}/unarchive", route(session_unarchive), methods=["POST"]),
        Route("/api/session/{id}/directory", route(session_directory), methods=["POST"]),
        Route("/api/session/{id}/worktrees", route(session_worktrees), methods=["GET", "POST"]),
        Route("/api/session/{id}/git", route(session_git)),
        Route("/api/session/{id}/git/diff", route(session_git_diff)),
        Route("/api/session/{id}/prompt", route(prompt), methods=["POST"]),
        Route("/api/session/{id}/shell", route(shell), methods=["POST"]),
        Route("/api/session/{id}/input", route(session_inputs)),
        Route("/api/session/{id}/input/next", route(next_input), methods=["POST"]),
        Route("/api/session/{id}/input/{iid}", route(session_input), methods=["PATCH", "DELETE"]),
        Route("/api/session/{id}/input/{iid}/move", route(move_input), methods=["POST"]),
        Route("/api/session/{id}/continue", route(session_continue), methods=["POST"]),
        Route("/api/session/{id}/interrupt", route(interrupt), methods=["POST"]),
        Route("/api/session/{id}/seen", route(session_seen), methods=["POST"]),
        Route("/api/session/{id}/message", route(messages)),
        Route("/api/session/{id}/event", route(stored_events)),
        Route("/api/session/{id}/diagnostics", route(diagnostics), methods=["GET", "POST"]),
        Route("/api/session/{id}/turn", route(turns)),
        Route("/api/session/{id}/checks", route(checks)),
        Route("/api/session/{id}/open", route(open_session)),
        Route("/api/session/{id}/inspect", route(native_inspector)),
        Route("/api/session/{id}/inspect/head", route(native_inspector_head)),
        Route("/api/session/{id}/inspect/record", route(native_inspector_record)),
        Route("/api/session/{id}/children", route(children)),
        Route("/api/session/{id}/tree", route(tree)),
        Route("/api/session/{id}/context", route(context)),
        Route("/api/session/{id}/subagent-usage", route(subagent_usage)),
        Route("/api/session/{id}/btw", route(btw), methods=["GET", "POST"]),
        Route("/api/session/{id}/handoff", route(handoff), methods=["POST"]),
        Route("/api/session/{id}/handoff/{hid}/stop", route(handoff_stop), methods=["POST"]),
        Route("/api/session/{id}/handoff/{hid}/remove", route(handoff_remove), methods=["POST"]),
        Route("/api/session/{id}/snapshot", route(session_snapshot_json)),
        Route("/api/session/{id}/export", route(session_export)),
        Route("/api/session/{id}/permission", route(permissions)),
        Route("/api/session/{id}/artifact", route(artifact_list)),
        Route("/api/session/{id}/grant", route(grants), methods=["GET", "DELETE"]),
        Route("/api/session/{id}/permission/{pid}", route(permission_reply), methods=["POST"]),
        Route("/api/session/{id}/question", route(questions)),
        Route("/api/session/{id}/question/{qid}", route(question_reply), methods=["POST"]),
        Route("/api/client/view", route(client_view), methods=["POST"]),
        Route("/api/manager", route(manager_status)),
        Route("/api/manager/episode", route(manager_episodes)),
        Route("/api/manager/context", route(manager_context)),
        Route("/api/manager/audit", route(manager_audit)),
        Route("/api/manager/soul", route(manager_soul), methods=["GET", "PUT"]),
        Route("/api/manager/memory", route(manager_memory), methods=["GET", "PUT"]),
        Route("/api/manager/consent", route(manager_consent), methods=["POST"]),
        Route("/api/manager/session", route(manager_session), methods=["GET", "POST"]),
        Route("/api/manager/live/stop", route(manager_live_stop), methods=["POST"]),
        Route("/api/manager/start", route(manager_start), methods=["POST"]),
        Route("/api/manager/wake", route(manager_wake), methods=["POST"]),
        Route("/api/manager/stop", route(manager_stop), methods=["POST"]),
        Route("/api/manager/live/start", route(manager_live_start), methods=["POST"]),
        WebSocketRoute("/api/manager/live/audio", manager_live_audio),
        Route("/api/manager/say", route(manager_say), methods=["POST"]),
        Route("/api/manager/cancel", route(manager_cancel), methods=["POST"]),
        Route("/api/manager/activity", route(manager_activity), methods=["POST"]),
        Route("/api/manager/card/dismiss", route(manager_card_dismiss), methods=["POST"]),
        Route("/api/manager/card/choose", route(manager_card_choose), methods=["POST"]),
        Route("/api/manager/navigate/result", route(manager_navigate_result), methods=["POST"]),
        Route("/api/event", route(events)),
    ]
    routes.extend(fs_api.routes(runtime, route, body=_body, url=url))
    routes.extend(terminal_routes(terminal_service, runtime, route, token=token, url=url))
    routes.extend(recorder_routes(recorder, route, titler=runtime.recording_title))
    routes.extend(wake_routes(wake, route, wake_acknowledge))

    @asynccontextmanager
    async def lifespan(app: Starlette) -> AsyncIterator[None]:
        nonlocal wake_loop
        wake_loop = asyncio.get_running_loop()
        try:
            await asyncio.to_thread(agent_overrides.startup_cleanup)
        except Exception:
            logging.getLogger(__name__).exception("legacy agent cleanup failed; continuing")
        try:
            await asyncio.to_thread(accounts.purge_pending)  # sign-ins a restart interrupted
        except Exception as exc:  # noqa: BLE001 - a bad registry must not stop Core; the message may quote files
            logging.getLogger(__name__).error("could not drop unfinished accounts (%s); continuing", type(exc).__name__)
        await runtime.start_maintenance()
        await recorder.start()
        with suppress(Exception):
            zmx_warm_agy_models()
        watcher = asyncio.create_task(watch_config())
        usage_watcher = asyncio.create_task(usage_cache.run())
        perf_watcher = asyncio.create_task(perf.watch())
        catalog_warm = asyncio.create_task(catalog.warm())  # parse/download off the first turn; readiness not delayed
        disk_watcher = asyncio.create_task(diskspace.monitor(runtime.bus.publish))
        push_watcher = asyncio.create_task(watch_push())
        wake_watcher = asyncio.create_task(wake.run())
        live_warm_watcher = asyncio.create_task(runtime.manager.live_warm_pool.run())

        async def start_search() -> None:
            from . import searchservice
            try:
                await asyncio.to_thread(searchservice.startup)
            except asyncio.CancelledError:
                raise
            except Exception:
                logging.getLogger(__name__).exception("web search startup failed")

        search_starter = asyncio.create_task(start_search())
        await pwa.apply(bool(config.read()["values"]["pwa"]["enabled"]))
        try:
            yield
        finally:
            for task in login_tasks.values():
                task.cancel()
            if login_tasks:
                await asyncio.gather(*login_tasks.values(), return_exceptions=True)
            watcher.cancel()
            usage_watcher.cancel()
            perf_watcher.cancel()
            catalog_warm.cancel()
            disk_watcher.cancel()
            push_watcher.cancel()
            wake_watcher.cancel()
            live_warm_watcher.cancel()
            search_starter.cancel()
            with suppress(asyncio.CancelledError):
                await search_starter
            with suppress(asyncio.CancelledError):
                await usage_watcher
            with suppress(asyncio.CancelledError):
                await push_watcher
            with suppress(asyncio.CancelledError):
                await wake_watcher
            await push.close()
            await pwa.shutdown()
            with suppress(asyncio.CancelledError):
                await disk_watcher
            with suppress(asyncio.CancelledError):
                await watcher
            # `recorder.close()` closes the scheduler first, so no recorder inference can still be queued when
            # the voice manager closes. Then the worker drains before the store closes.
            await recorder.close()
            await voice.close()
            await file_watches.close()
            await asyncio.gather(live_warm_watcher, return_exceptions=True)
            await runtime.shutdown()
            await terminal_service.shutdown()

    app = Starlette(routes=routes, lifespan=lifespan, middleware=[Middleware(GZipMiddleware, compresslevel=1)])
    # Raw per-stream registry for the future Manager; it does not choose a call holder.
    app.state.client_views = client_views
    app.state.file_watches = file_watches
    app.state.perf = perf
    app.state.recorder = recorder
    app.state.wake = wake
    return app


def make_runtime(store: Store | None = None) -> Runtime:
    runtime = Runtime(store or Store(), Bus())
    runtime.recover()  # finish before the app can accept a request
    return runtime
