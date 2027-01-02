# HTTP API

Nexus Core runs as a daemon (see [daemon.md](daemon.md)). Every surface talks
to it over this API: the `nexus` CLI (`nexus-core/nexus/client.py`), and later
the TUI (`nexus-tui/`) and NSH (`nexus-nsh/`). The shape follows OpenCode's
`/api/*` (opencode.ai/v2/docs/api), cut down to what exists. Code:
`nexus-core/nexus/server.py`.

API 1.8 adds `POST /api/presence` for recent client input and suppresses ordinary phone pushes while a desktop is active.

API 1.7 stores a user's image by reference: a stored message's `image` part is `{type: "image", name,
artifact, mime}` with no bytes, and a client fetches `GET /api/artifact/{id}` when it shows it (once; both clients
cache it). Message pages, `/open` bundles, `message.added` events and the snapshot no longer carry image bytes. A part
with `data_url` (older history not yet moved, pending inputs, prompts) is still accepted and shown as before. See
[Image prompts](#image-prompts).

API 1.6 adds `GET /api/session/{id}/open` (one bounded bundle to open a session), `turns=1` on
message pages and `summary=1` on `/context`; see [Open a session](#open-a-session). Updated clients use them, so
an older Core answers 404.

API 1.5 adds request-local streaming checkpoints. `text_delta`, `reasoning_delta`,
`tool_call_started` and `tool_args_delta` now have `id: null` and no SSE id/cursor.
Their data (and `part_done`) carries `request_id`, request-local `seq` and
`part_index`. Register the stream before reading `/turn`; seed the running
request's `partial`, merge only newer queued events, and replace the indexed part
on `part_done`. Id-less events never advance `Last-Event-ID`. Updated clients are required for streaming. Older clients may drop id-less
deltas or repeatedly resync until the response is saved; canonical assistant
messages remain available.
Requests in `/turn` also carry nullable `partial`, `http_status` and `ttfb`
(seconds); a request the user interrupts keeps its streamed text as an assistant message (no reasoning or unfinished tool calls); other partials are diagnostic-only, never model context.

`GET /api/session/{id}/diagnostics` returns `{keep, compaction, waits}` (durable
question/permission asked/replied records). `POST` accepts `{"keep": true|false}`
to protect diagnostic events and wire bodies. A compaction record has
`session_id`, `first_id`, `last_id`, cumulative `removed` and `time`.
`GET .../event` includes `compaction`; JSON session exports include
`events_compacted`. The inspector explains lost diagnostics. Compaction advances
the global resync floor conservatively: any cursor below it receives 410,
including cursors whose rows remain in another interleaved session.

## Basics

- **Base URL.** `http://127.0.0.1:4747` for local clients (`$NEXUS_PORT`). Core
  binds `0.0.0.0` (all IPv4 interfaces) by default. `$NEXUS_HOST` overrides the
  default; `nexus serve --host` takes precedence over both.
- **Auth.** **The default network bind has no authentication: anyone who can
  reach Core can use its API. Use only trusted networks or a firewall.** For
  local-only, token-protected access, set `NEXUS_HOST=127.0.0.1` or pass
  `--host 127.0.0.1`. Loopback binds require `Authorization: Bearer <token>`, read from
  `~/.nexus/daemon.json` (mode 0600). `GET /api/event` also accepts
  `?token=` for browser `EventSource`. A missing or wrong token gets 401.
  A non-loopback bind serves without a token, so a phone can connect to
  `http://<host>:<port>` by address alone; bind only on a trusted network.
- **Bodies.** JSON objects, at most 1 MiB. Prompt requests allow 12 MiB for inline image data,
  and `PUT /api/project/{id}/file` allows 8 MiB so a 1 MiB UTF-8 file fits after JSON escaping
  (the file itself is still limited to 1 MiB). `POST /api/voice/transcribe` is a raw WAV,
  not JSON, up to 120 seconds ([voice.md](voice.md#speech-to-text)).
- **Compression.** A response of 500 bytes or more is gzipped (level 1: far cheaper than the default 9, a few percent larger) when the client sends
  `Accept-Encoding: gzip`. The event stream (`text/event-stream`) and audio responses are never compressed. Browsers and
  iOS's `NSURLSession` ask for and decode gzip on their own, so a phone on LTE
  transfers a few times fewer bytes.
- **Errors.** `{"error": "..."}` with 400 (bad input), 401, 404 (unknown id),
  409 (a turn is already running, a stale revision, or another conflict below),
  410 (history no longer retained; see [Event stream](#event-stream)),
  413 (voice audio over 120 s), 422 (a voice request that cannot run, with `code`)
  or 502 (a provider, auth or one-shot failure).

## Web Push (experimental PWA)

Core can send Web Push notifications to the NSH phone UI installed from Safari
(Add to Home Screen), including while the PWA is closed. These routes use the same
authenticated `/api/*` surface; the NSH Node host proxies them to Core with its
bearer token. Code: `nexus-core/nexus/push.py`.

| Method | Path | Body | Returns |
| --- | --- | --- | --- |
| GET | `/api/push/vapid` | | `{"publicKey": "..."}`: the base64url uncompressed P-256 public key (no padding), ready to pass as `applicationServerKey` to `PushManager.subscribe` |
| POST | `/api/push/subscriptions` | the browser's `PushSubscription.toJSON()`: `{"endpoint", "keys": {"p256dh", "auth"}}` | 204; added or replaced by `endpoint` (idempotent). Extra fields such as `expirationTime` are ignored |
| DELETE | `/api/push/subscriptions` | `{"endpoint": "..."}` | 204; an unknown endpoint is a no-op |
| POST | `/api/push/test` | | `{"sent": n, "failed": m}`: a test notification to every stored subscription |
| POST | `/api/presence` | `{"client": "rune-desktop", "active": true}` | 204; record recent user input for this client kind (API 1.8). `client` is 1–128 printable ASCII characters without spaces; `active` must be `true`. Invalid input returns 400 |

Use `rune-desktop` for native desktop Rune, `rune-web` for Rune in a desktop browser, `tui` for the TUI,
and `rune-phone` for the phone. On actual user input (keys, clicks, scroll, typing), report at most once
per 30 seconds per client. All kinds except `rune-phone` count as desktop. Presence is in memory only;
ordinary pushes are suppressed if any desktop kind reported activity less than 180 seconds ago. Test pushes
always send. This is global, not tied to a session or event-stream connection.

A subscription needs a non-empty `endpoint` and both `keys`; anything else is a
400. The `GET` response has `Cache-Control: no-store`.

The push payload is JSON, encrypted with `aes128gcm` (what Apple requires):

```json
{"title": "Fix the tests", "body": "rm -rf build", "sessionId": "ses_…",
 "tag": "permission:ses_…", "kind": "permission"}
```

`kind` is `permission`, `question`, `finished`, `automation`, `scheduled` or
`test`; `sessionId` is null when the notification has no session (a test, an
automation notice, or a scheduled send that never created one). The service
worker shows `title` and `body`, collapses notifications with the same `tag`,
and opens the session on click. General sessions (the root has `kind` `manager` or
`chat`) send no push.

Triggers mirror the native client's notifications (`nexus-nsh/src/os-notify.ts`,
`core/sync.ts`): a root session going from busy to idle (`finished`, one
notification for the root when its last turn or child finishes), a new
`permission.asked` (the session title, and the reason/command/path asked about),
and a new `question.asked` (the session title, and the first question). A
finish after a `session.error` (provider, auth or request failure) reads as a
failure instead: the same title, with body `Failed: <error message>`. A
`scheduled_send.updated` whose record is `failed` and not dismissed also sends
`Scheduled message not sent` with body `<project name>: <error>`, once per
record (the stored project id when an older record has no name).
Sending is asynchronous and best effort: it never blocks or fails a turn, a
push service's 404/410 drops that subscription, and other failures are logged.

The VAPID keypair is generated once at `$NEXUS10_HOME/push/vapid.json` (0600);
subscriptions are kept in `$NEXUS10_HOME/push/subscriptions.json` (0600). See
[daemon.md](daemon.md#web-push). Override the VAPID `sub` contact with
`NEXUS_PUSH_SUBJECT` (default `mailto:nexus@example.com`; Apple's push service
accepts a real-looking `mailto:` or `https:` URL).

## Terminal resource API

The terminal-specific HTTP and streaming contract is in [terminals.md](terminals.md).
Terminal routes require the daemon bearer token when Core has one. In the tokenless
non-loopback bind they accept only requests whose actual TCP peer is loopback, whose
`Host` (and `Origin`, when present) names a loopback host on the published port, and
that carry no `Forwarded`, `X-Forwarded-*`, `X-Real-IP` or `X-Client-IP` header.
Anything else is refused before body parsing or idempotency replay, so a remote client
can neither reach the shell nor replay a local terminal mutation by guessing its
idempotency key. The configured URL, `Host` and forwarding headers are never treated
as proof of a local peer. A local reverse proxy that strips those headers is outside
this isolation: authenticate the daemon when terminals must pass through one. The
terminal stream is separate from session events and model context. Replay after
discarded output is explicitly lossy; see the contract.
`PATCH /api/terminal/{id}` with `{"name": "…"}` renames a resource and returns
its updated metadata. Names default to `Terminal` and have the validation and
persistence rules documented in the terminal contract. Metadata may include
`turn_id`, `tool_call_id`, `control_acquisitions` and `control_releases` for
bounded diagnostic provenance. Tool links identify actual originating calls;
manual terminals do not infer them from the latest session turn. Restart clears
controller identity on every persisted resource, and outgoing queue overflow
immediately revokes the slow attachment and its writer authority.

## Endpoints

`GET /api/session/{id}/inspect` is the read-only native inspector projection
(**Inspector API v2**, `"version": 2`; full contract and example in
[inspector.md](inspector.md#inspector-api-v2)). Query: `view` (`Timing`
default, `Conversation`, `Steps`, `Requests`, `Raw`, `Questions`), `before`
(opaque cursor from `next_before`; absent = newest page), `limit` (default 50,
max 200), `session` (inspect another member of the same tree), and the filters
`q`, `kind`, `status`, `type` (comma list of event types). The old `page`
parameter is gone: `page=0` is ignored, any other value is 400. Returns
`{version, session_id, session, view, limit, before, next_before, more, generated,
head, session_head, log_head, generation, floor, filters, cache, cache_range,
tree, notes, omitted, text, records, lanes}` with `Cache-Control: no-store`.
Bad view/limit/cursor/session/filter is 400; an unknown session is 404.

- `GET /api/session/{id}/inspect/head[?session=]` returns
  `{session_id, session, head, session_head, log_head, generation, floor}` cheaply
  (indexed `max(id)` reads) so a client can skip a refetch when nothing changed.
- `GET /api/session/{id}/inspect/record?kind=&id=` returns one full record
  (`{kind, id, session_id, detail_bytes, record}`) for any `detail` the page
  clipped. `kind` is `message|event|turn|request|tool|attempt`; a tool id is
  `turn_id:call_id`. 404 when the record is not in this session's tree.

| Method | Path | Body / query | Returns |
| --- | --- | --- | --- |
| GET | `/api/bash` | | Background bash jobs (metadata: status, command, exit code, counts, optional `turn_id` and `tool_call_id` of the recorded call that started it; jobs are pipe processes, never terminal resources) |
| GET | `/api/bash/{id}` | | One job with its retained output (404 if missing) |
| DELETE | `/api/bash/{id}` | | 204; kills it (a finished job is unchanged) |
| GET | `/api/kernel` | `?summary=1` | Live kernels, metadata, retained cells and variable previews; `summary` omits the retained cell bodies. `last_used` is monotonic (`time.monotonic()`), `last_used_at` is wall-clock Unix time (`time.time()`) of the same use |
| GET | `/api/kernel/{id}` | | One kernel (404 if missing) |
| DELETE | `/api/kernel/{id}` | | 204; 409 while busy |
| GET | `/api/config` | | `{revision, values, defaults, schema, errors, workers_unavailable}` for the initial settings; `workers_unavailable` is why external workers cannot run on this machine (non-POSIX), else null. `zmx_unavailable` is the older key with the same value |
| PATCH | `/api/config` | `{expected_revision, set, unset}` | updated config in the GET shape, including `workers_unavailable`/`zmx_unavailable` because clients replace their config object from this response; stale revision is 409 |
| GET | `/api/info` | `?disk_folders=1` | `{name, version, api_version: {major, minor}, code, code_disk, stale, pid, home, url, disk, log: {generation, head, head_cursor, floor, floor_cursor}, retention, retention_status, retry, idempotency}`: `code` is the hash of the Python modules this daemon loaded, `code_disk` is the checkout's hash now, and `stale` says they differ. `disk` is `{state: "ok" or "warning" or "critical", previous_state, free_bytes, path, warning_bytes, critical_bytes, volumes: [{name: "home" or "temp", path, free_bytes, total_bytes}], message, checked_at}` (free space of the home's and temporary folder's volumes, checked about once a minute). `disk_folders=1` adds `build_folders: [{path, bytes}]` (the largest Nexus-made folders under the Cargo home's `build`; the scan walks every file, so it is on request only) |
| POST | `/api/restart` | `{force?}` | 202 `{restarting: true, interrupted}` and the daemon replaces itself with the code on disk; 409 `turns_running` with `turns` while a turn runs and `force` is not true |
| GET | `/api/debug/perf` | | request timings per route, slow requests, event-loop stalls and what was in flight; see [Performance](#performance) |
| GET | `/api/snapshot` | `?session=`, `?message_limit=` | projects, sessions, running turns, pending waits, optional bounded session view and an event watermark |
| GET | `/api/search` | `?q=`, `?project=`, `?archived=exclude\|only\|include`, `?limit=` (1..100, default 30) | `{query, hits: [{session_id, kind: "title", "user" or "final_answer", message_id, snippet, rank, session}]}`: one hit per session, best first ([Search](#search-k5)) |
| GET, POST | `/api/usage` | | GET reads the saved snapshot; POST refreshes it. `{fetched, providers: [{id, base, label, source, plan, windows, notes, error}]}` ([Usage](#usage-k11)) |
| GET | `/api/artifact/{id}` | | the stored bytes, served as an attachment with the stored media type ([Artifacts](#artifacts-k8)) |
| GET | `/api/provider` | | `[{id, label, base, account, state, dialect, base_url, catalog, connected, verified, methods}]`; `base` is the underlying provider id, `account` is 1 for the first account or its number, and `state` is `active` or `pending`; `methods` are the sign-ins a client can start (`browser`, `device`, `cli`, `local`, `api_key`); an API-key provider adds `key_hint`, `key_env` and `key_source` (`stored`, `env` or null); `claude` adds `note` ("Needs Claude Code 2.1.248 or newer", or that Claude Code is not installed), shown in the provider detail of both clients. With external workers on, `claude-code`/`agy` rows follow with `zmx: true` (the compatibility flag), `dialect: "external-cli"` and no `methods` ([external-workers.md](external-workers.md)) |
| GET | `/api/provider/{id}/login` | | the in-progress sign-in, or `{status: "idle"}` ([Configuration](#configuration-provider-login-and-context-budget)) |
| POST | `/api/provider/{id}/login` | `{method?, api_key?}` | 202 while a browser, device, CLI or local flow runs; 200 `{status: "connected"}` for an accepted key. 409 if that provider is already signing in. 400 for a method the provider does not list. A `browser` flow listens on the daemon's `127.0.0.1:1455` and publishes its URL; the client opens it |
| DELETE | `/api/provider/{id}/login` | | 204; cancels a pending flow and signs out. An `active` extra account keeps its row; a `pending` one is dropped, which also publishes `provider.account` `removed` |
| POST | `/api/provider/{base}/account` | `{label?}` | 201 with the new pending provider row; 400 for an invalid label or a provider that cannot have extra accounts; 404 for an unknown provider |
| PATCH | `/api/provider/{id}/account` | `{label}` | 200 with the renamed row; 400 for an invalid label or a non-extra account; 404 for an unknown account |
| DELETE | `/api/provider/{id}/account` | | 204; removes the extra account and its credentials; 400 for a non-extra account, 404 if unknown; account changes publish `provider.account` with `{provider, base, label, action}` (`added`, `renamed`, `removed`) |
| GET | `/api/model` | `?provider=` | `{source, models: [ModelInfo + ref]}` for connected providers; each model also has `provider_label` and `provider_base`; external-worker models add `zmx: true` (the compatibility flag) and are offered only in subagent pools. Providers load concurrently; OpenDesign's live model list is cached for 5 minutes by credential, account and catalog file, refreshed in the background after a minute |
| GET | `/api/model/last` | `?agent=` | `{model, source}`: remembered choice, not the agent-file model. `agent` (last selected for it, in any project), `last` (last selected anywhere) or `none` with `""` ([daemon.md](daemon.md#model-selection)) |
| POST | `/api/model/last` | `{agent, model, effort?}` | Remember an explicit root-model choice (and optional effort) before a session exists. |
| GET | `/api/draft/agent` | `?project=` | `{agent}`: the agent last selected for a root session (a session created with `agent`, an agent switch on a root session, or `POST /api/model/last`), in any project; `""` when none was or it cannot run a root session in the project. What a new-session draft starts with. |
| GET | `/api/agent` | `?project=` or `?directory=` | `{agents: [Agent], problems: [{path, error}]}`; each agent has `builtin`, `customized`, `outdated` and `custom_path` ([agents.md](agents.md#where-agents-come-from)) |
| (session JSON) | | | also `skills: [{name, description, scope, state, locked}]` and `mcp: [{server, tools, state, locked, error, scope?: "global" or "project"}]`: what the starting-context header switches. `state` is `on`, `off` or `unavailable`; a disabled project entry is not part of the session ([tools.md](tools.md#skills-and-the-skill-tool), [mcp.md](mcp.md#project-servers)) |
| (session JSON) | | | `ticket: {id, title}` or `null`: the ticket whose current session this is ([tickets.md](tickets.md#sessions)); Manager sessions also carry `general_agent` (the owning General agent) and `last_user_message`: the plain words of the user's own newest message that is not only yes, no or thanks, on one line and at most 80 characters, or `null` when none (only `kind: "manager"` sessions; when all are so, the newest is shown). A General-agent routine run session also carries `automation: {id, name, firing_id, limits, notify}` with `last_user_message: null` ([automations.md](automations.md#general-agent-routines)) |
| (session JSON) | | | also optional `rate_hold: {until, model, reason}` present only while a provider rate-limit hold is active (`until` is the due epoch or `null`) ([Rate-limit holds](#provider-rate-limit-holds)) |
| GET | `/api/skill` | `?project=` or `?directory=` | `{skills: [{name, description, scope, path, sha256, allowed_tools, warnings}], problems: [{path, error, kind}]}` ([tools.md](tools.md#skills-and-the-skill-tool)) |
| POST | `/api/skill/install` | `{fetch_id, skills?, scope, project?, overwrite?, session?}` or `{source, scope, …, session?}` | `{installed, skipped, problems, available, scope}`: `/learn`, copies skills from a Git repo or folder. `session` (optional) is the session `/learn` ran in; after a successful install Core sends that session one user-context notice naming the installed skills, through the ordinary notice path (queued while a turn runs, otherwise it starts a turn). Other sessions, children and installs without `session` get none ([tools.md](tools.md#learn-installing-skills), [daemon.md](daemon.md#turns)) |
| POST | `/api/skill/preview` | `{source, scope, project?}` | `{fetch_id, source, scope, requested, problems, found: [{name, description, installed, warnings}]}`; the fetch is kept 10 minutes ([tools.md](tools.md#learn-installing-skills)) |
| GET | `/api/skill/{name}` | same | one skill plus `body`, `content` (complete UTF-8 `SKILL.md`, including frontmatter), `extra`, `files` (tool-readable resource paths), and `children` (sorted immediate supporting file/folder names, excluding `SKILL.md`; directories end in `/`, symlinks are not followed) |
| POST | `/api/skill/{name}/reveal` | same `project`/`directory` as GET | local desktop only (loopback, not proxied; 403 otherwise): show the skill's `SKILL.md` in the system file manager on the machine Core runs on, returning `{"path": "<absolute SKILL.md path>"}`; 404 for an unknown skill |
| GET | `/api/mcp` | | `{servers: [...]}`: MCP server states, no secrets, never connects ([mcp.md](mcp.md#api-and-events)) |
| POST | `/api/mcp` | `{entry, name?}` | add a global server (201 with its row; the name is made from the address when omitted). Also `PUT`/`PATCH`/`DELETE /api/mcp/{name}` and `POST`/`GET`/`DELETE …/login` (OAuth); the same under `/api/project/{id}/mcp` ([mcp.md](mcp.md#managing-servers)) |
| GET | `/api/mcp/{name}` | | one server plus `tool_names`, `log` |
| POST | `/api/mcp/{name}/restart` | | close and reconnect; returns the row |
| GET | `/api/mcp/{name}/resources`, `/resource`, `/prompts`, `/prompt` | `?uri=` / `?name=&arguments=` | read-only MCP resources and prompts, fenced untrusted text; connects the server; also under `/api/project/{id}/mcp/{name}/` ([mcp.md](mcp.md#api-and-events)) |
| GET | `/api/extension` | `?project=` or `?directory=` | `{tools: [{name, description, scope, path, sha256, timeout}], problems: [{path, error}]}`: user tools ([tools.md](tools.md#user-tools)) |
| GET | `/api/voice` | | `{stt, tts}` status; never loads or downloads a model ([voice.md](voice.md#status)) |
| POST | `/api/voice/transcribe` | raw mono 16 kHz PCM16 WAV, or an Ogg/Opus voice note (mono or stereo, up to 15 minutes); `?partial=1` (WAV only) | `{text}`; 409 `voice_busy` for an overlapping preview; 413 `voice_too_long` over the limits; 400 `voice_bad_audio` for invalid audio; Ogg notes longer than 120 seconds are split at quiet points and joined; transcript is not sent to a model ([voice.md](voice.md#speech-to-text)) |
| POST | `/api/browser/ext/transcribe` | raw mono 16 kHz PCM16 WAV; `?partial=1` | Extension token only, loopback only; `{text}`, 409 `{code: "busy"}` for overlapping inference, 503 `{code: "no_model", error: "Voice needs the speech model: Settings > Voice"}` if absent, 400 for invalid audio, 500 `{code: "failed"}` on failure. Never downloads or sends a comment. |
| POST | `/api/voice/stt/prepare` | empty | Load the cached STT engine before recording; returns `{state: "loaded"}` or a voice error |
| POST | `/api/voice/stt/download` | empty | 202 `{state: "downloading", bytes_done, bytes_total, error}`; explicit consent to download pinned weights ([voice.md](voice.md#speech-to-text)) |
| POST | `/api/voice/tts/download` | empty | 202 `{state: "downloading"}`; consented download of `[speech] tts_model`; progress is `voice.progress` with `target: "tts"` and the state shows in `GET /api/voice` |
| DELETE | `/api/voice/{stt or tts}` | | removes the configured model repo from the HF cache; 409 while downloading or playing; `{repo, freed, ...status}` |
| GET | `/api/browser` | | `{ok, mode, always_allow_chrome, uvx, browser, chrome, package, problems, note, install, window, profile, extension}`: what `browser_exec` and `browser_screenshot` need on Core's machine. `ok` is false when a browser call would fail to start (no `uvx`, or no Nexus Browser and no Chrome, Chromium or Edge nor a Playwright Chromium already in its cache; the fix points to `nexus browser init` / Settings > Browser and to installing a system browser); `always_allow_chrome` is `[browser] always_allow_chrome`; `mode` is deprecated and kept for older clients (`chrome` when `always_allow_chrome` is on, else `own`); `chrome` is Google Chrome when installed (optional: only a `chrome` call needs it), and is no longer a problem when missing; `browser` / `chrome` are `{name, path}` or null (`browser` is Nexus Browser when installed); each `problems` entry names a gap and its fix. `install` is `{state, version, path, bytes?, total?, error?}` with `state` `missing`, `downloading`, `ready` or `broken`; `window` is `stopped`, `minimized`, `normal` or `headless`; `profile` is the persistent profile path; `extension` says whether the Nexus extension is loaded and `extension_connected` whether its service worker is connected to Core. Reads files only, starts nothing |
| POST | `/api/browser/install` | empty | 202 `{state, version, path, bytes, total}`: explicit consent to download the pinned Nexus Browser ([tools.md](tools.md#browser-tools)). Progress is `browser.install` `{state, bytes, total, error?}`; `GET /api/browser` shows the same install state. 409 while a download is already running. Never triggered by a tool call |
| POST | `/api/browser/clear` | empty | Stops the browser Core launched and deletes the persistent Nexus profile (`$NEXUS10_HOME/browser/profile/`) → 204; 409 `{error}` while a browser call is running |
| GET | `/api/session/{id}/browser` | | `{browsers, chrome_granted}`: `browsers` lists, in order `nexus`, `chrome`, those the session's browser calls went to (this daemon, or its history); `chrome_granted` is whether it holds the in-memory `browser:chrome` grant ([tools.md](tools.md#browser-tools)). 404 for an unknown session |
| DELETE | `/api/session/{id}/browser/chrome` | | Revoke the session's Chrome grant → 204 (idempotent; closes nothing; the next `chrome` call asks again). Publishes `browser.session`. 404 for an unknown session |
| POST | `/api/browser/show` | `{tab?}` | Restores and focuses the Nexus window and brings that session-owned tab (CDP target id) forward; without `tab`, the last used session's most recent tab → 204. First reconciles the owned tabs with `Target.getTargets` and publishes `browser.tabs` for a session whose stale target went away. When the requested or last-used tab is gone it falls back to another live owned tab of that session, else it restores the window on a live page. 404 `tab` not owned; 409 `{error}` when headless; 503 when the Nexus browser is not running (never starts it) or does not answer (a window-state change can take ~5 s). Publishes `browser.window` |
| POST | `/api/browser/hide` | empty | Minimises the Nexus window → 204; 409 headless; 503 not running. Publishes `browser.window` |
| GET | `/api/browser/viewer` | | `{socket, token, engine_version}` for the local live viewer when the CEF engine (`NEXUS_BROWSER_ENGINE`) is running (`socket` is the 0600 control Unix socket path under `$NEXUS10_HOME/run/`, `token` is the per-launch viewer token). **Loopback only** (direct loopback peer with no proxy headers); remote or proxied requests, Chrome-mode launches, and a stopped engine return `404`. Never starts the engine; the token dies with the engine |
| POST | `/api/browser/client` | `{stream_id}` | A local Rune desktop app registers its open event stream as able to show browser tabs. **Loopback only** (direct loopback peer with no proxy headers); 204, `404` remotely, `409` when that stream is not connected. Core then sends `browser.open` instead of starting `nexus-rune --browser-window`; the registration is dropped when the stream closes |
| WS | `/api/browser/ext/connect` | | The Nexus extension's live channel. **Extension token only** (not the main token), loopback only. First client frame `{"type": "hello", "token": "<extension token>"}` (within 5 s, else close 4401; non-loopback 4403); then Core sends `{"type": "state", "targets": {"<targetId>": {"session", "title", "working"}}}` (on connect and on each change) and answers `{"type": "ping"}` with `{"type": "pong"}`. After hello the extension may send `{type: "input", target}` when the user acts in an owned page (soft yield), and `{type: "inspect", target}` when comment/inspect mode starts; `inspect` is accepted only for a target some session owns, and clears that page's device metrics, touch emulation and emulated media, leaving the owner `[Nexus notice: page size reset]` for its next browser call. Clients of the main API do not use it |
| POST | `/api/browser/ext/comment` | `{target, url, title, pins: [{selector, role, name, x, y, w, h, comment, region?, html?}], image?: {mime, data}}` | The extension's point-and-comment post. `Authorization: Bearer <extension token>` only (401 otherwise, including the main token; 403 off loopback). One user message with `origin: "browser"` on the root of the tree that owns `target` (walking `parent_id` to the topmost existing session; the tab stays owned by the original session), queued while its turn runs: → 202 `{session_id, status: "busy", turn_id, origin: "prompt"}` (idle) or `{session_id, input_id, mode: "queue", state: "pending"}` (a turn is running); `session_id` is the receiver. When it differs from the tab owner the first line is `Browser comment on <url> ("<title>") in <owner title>'s tab:`. `pins[].html` is the element's clipped outerHTML (scripts/styles removed, form values and password-like fields dropped, whitespace collapsed by the extension); Core treats it as untrusted page text, collapses it to one line and clips it to 400 characters. 404 no session owns the target; 400 malformed (1–20 pins, one comment at least, image png/jpeg/webp ≤ 8 MiB base64). Text format in [tools.md](tools.md#browser-tools) |
| GET | `/api/browser/ext/state` | | The state pushed over the socket: `{type: "state", targets: {<targetId>: {session, title, working}}}`, extension token only. The socket also accepts `{type: "input", target}` (the user did something in an owned page) |
| GET | `/api/browser/tabs` | | `{tabs: [{id, session, browser, title, url, mode}]}`: every tab (CDP target) some session owns (opened, or taken over with `switch_tab`), `browser` `nexus` or `chrome` (the process it is in), `mode` `own` (Nexus's browser) or `chrome` (your Chrome; a `chrome` call never runs in a fallback Chromium, it fails instead). Only owned tabs are listed, so `session` is never null. Global: clients filter to the session tree. Never starts the browser (`{tabs: []}` when it is not running). Title and url are one `Target.getTargets` look, or the last one when the browser is busy; a target that closed outside Nexus (or was lost when browser-use restarted) is dropped from ownership and announced with `browser.tabs` |
| POST | `/api/browser/tabs` | `{session_id, url}` | Open an HTTP(S) URL in a new Nexus browser tab owned by the session, starting the browser if needed; returns `{tab_id}` and publishes `browser.open`. 400 for invalid input, 404 for an unknown session, 503 if the browser cannot open the link. |
| DELETE | `/api/browser/tabs/{id}` | | Close a session-owned tab → 204; 404 when no session owns it (the user's own tabs are never closable here) |
| POST | `/api/browser/tabs/{id}/front` | | Reconciles the owned targets with `Target.getTargets` first, then restores the window Core launched (or activates it in your Chrome) and brings the tab forward → 204; 410 `{error: "tab … is closed; it is no longer open in the browser"}` when it was owned but its page went away (ownership is dropped and `browser.tabs` published); 409 `{"error": "the browser is hidden; turn on Show browser window"}` when headless; 404 unowned; 503 if the browser does not answer. Publishes `browser.open` (a registered Rune app opens and focuses its pane) and `browser.front` (`{tab, browser, activate: true}`), which selects and raises a local `nexus-rune --browser-window`. Never returns an internal error for a stale CDP target |
| POST | `/api/browser/tabs/{id}/input` | empty | Local direct loopback only, main API authentication: the user's real input in an owned Nexus-browser tab, which starts the soft-yield clock → `{target, input}` (`input` is wall-clock seconds). 404 remote, unowned or proxied. Clients never need this; Rune's live pane and the extension report input |
| GET | `/api/browser/tabs/{id}/screenshot` | | The tab as `image/jpeg` (or `image/png`), at most 1280 px wide, `Cache-Control: no-store`, captured on that target without activating or focusing it. 404 unowned; 503 `{error}` after about 5 s or on failure |
| POST | `/api/browser/tabs/{id}/inspect` | empty | Local direct loopback only. Prepare an owned page for native comment mode by clearing page-size emulation; 204, or 404 when unowned or remote. |
| POST | `/api/browser/tabs/{id}/hit-test/point` | `{x, y}` | Local direct loopback only, main API authentication. The element under a viewport point in an owned engine tab, queried in an isolated world without creating DOM or forwarding input: `{element: {selector, role, name, tag, id, classes, html, x, y, w, h} \| null, text: "<word under the cursor>", latency_ms, roundtrip_ms}`. Coordinates and bounds are viewport CSS pixels; `html` is the clipped outerHTML (scripts/styles removed, form values and password-like fields dropped). Empty point or no element → `element: null`. 404 remote, unowned or unavailable; 503 the page did not answer; 400 malformed coordinates |
| POST | `/api/browser/tabs/{id}/hit-test/rect` | `{x, y, w, h}` | Local direct loopback only, main API authentication. The meaningful elements fully or mostly (at least half their box) inside a viewport rectangle: `{elements: [{selector, role, name, tag, id, classes, html, x, y, w, h}], count, truncated, x, y, w, h, latency_ms, roundtrip_ms}`. Ancestors/descendants are deduplicated toward the most specific control or landmark, the rectangle is clamped to the viewport, and at most 20 elements are returned (`truncated` says more were found). `elements: []` means the client treats it as an area/region pin. Same errors as the point route |
| POST | `/api/browser/tabs/{id}/selection` | `{start?: {x, y}, end?: {x, y}}` | Local direct loopback only, main API authentication. With `start` and `end` (viewport CSS points) it sets the page's text selection from that drag range without dispatching a mouse event, so it works while Rune forwards no input; with neither it reads the current selection. → `{text, element: {selector, role, name, tag, id, classes, html, x, y, w, h} \| null, rects: [{x, y, w, h}], x, y, w, h, latency_ms, roundtrip_ms}` where `rects` are the selection's line boxes and `x, y, w, h` their union; `text` is clipped to 2000 characters. Same errors as the point route |
| POST | `/api/browser/tabs/{id}/animations` | `{action: "pause"\|"resume"\|"state"}` | Local direct loopback only, main API authentication. Pauses, resumes or reports page animation in an owned engine tab: CSS animations and transitions (also ones started while paused) and Web Animations through CDP `Animation.setPlaybackRate`, plus, in the page's main world, `requestAnimationFrame` and `setTimeout`/`setInterval` callbacks, SVG SMIL, `<video>`/`<audio>` and GIFs (shown as a still frame), including same-origin iframes → `{paused, animations, media, svg, images, timers, frames}` (counts held; `timers` is the callbacks flushed on resume). The pause is Core's state: a main-frame navigation or reload ends it, and `state` then reports `paused: false` (Rune clears its button on the viewer's `loading` edge and, if its button still shows paused, re-reads `state` when loading ends). Input, hover and hit testing keep working while paused. Limits: `setInterval`s registered before the pause keep ticking, and `requestAnimationFrame` references the page cached before the pause are not caught (timeout and rAF chains stop at their next tick); cross-origin iframes and non-GIF animated images are not frozen. Tabs of the user's own browser are not engine tabs and answer 404. Same errors as the point route |
| POST | `/api/browser/tabs/{id}/comment` | `{pins: [{kind?: "element"\|"region"\|"group"\|"text", n?, comment, x, y, w, h, selector?, role?, name?, html?, region?, text?, elements?: [{selector, role, name, x, y, w, h}]}]}` | Local direct loopback only, main API authentication. Sends the browser comment to the owner's root session, with a screenshot crop when available; 202. `kind` defaults to `region` when `region` is true, else `element` (an element pin without a selector is a region). A `group` pin lists 1–20 elements and an overall `x, y, w, h`; a `text` pin carries the selected `text` and its bounds. 404 unowned; 400 malformed (1–20 pins, one comment at least, group/text shape) |
| GET | `/api/search/service` | | `{state, url, runtime, detail}` for the local SearXNG behind `web_search`; `state` is `running`, `starting`, `stopped` (set up but not answering), `absent` (never set up) or `unavailable`, and `detail` explains an unavailable service or a failed start |
| POST | `/api/search/service/start` | empty | starts it (Apple `container`, else Docker; pinned image; copies the packaged settings to `<home>/search/`) and waits until it answers, so a first start can take minutes; concurrent starts are serialized, and an existing Apple container is rechecked after starting its system; the status, or 422 `search_start_failed` |
| GET | `/api/services` | | `{runtime: {kind, state, detail}, services: [...]}` for Core's managed local services; reads only, starts nothing. Each row is `{id, label, state, url, detail}` for `search`, and `{id: "pwa", label: "Phone app (PWA)", state, url, error, note}` for the phone PWA (`state`: `off`, `building`, `starting`, `running` or `failed`; `url` is the HTTPS tailnet address when running, else loopback or null), and `{id: "ripgrep", label, found, path, version, install_command}` for the `rg` Core uses |
| POST | `/api/services/{id}/start` | empty | 202 with the service row (`starting`, or its current state when already running or starting); starts `search` in the background, so poll `GET /api/services`; 404 for an unknown id, 422 `search_start_failed` when it cannot start here |
| GET | `/api/lsp` | | `{enabled, servers}`: the global `[lsp] enabled` and one row per language server `{language, enabled, state, pid, memory_mb, root, reason, install_command, server}` (plus `roots` while running); `state` is `disabled`, `running`, `indexing`, `failed`, `not_installed` or `ready`, and a live process is shown until it has stopped. Starts no server ([config.md](config.md#language-servers-lsp)) |
| PATCH | `/api/lsp/{language}` | `{enabled}` | writes only `[lsp.servers.<language>] enabled` in config.toml, publishes `config.changed`, stops a disabled language's servers and returns the `GET` shape; 400 unless `enabled` is a boolean, 404 for an unknown language |
| POST | `/api/lsp/{language}/stop` | empty | stops the language in every root and returns `{stopped, enabled, servers}`; it stays enabled, so the next lookup may start it again; 404 for an unknown language |
| POST | `/api/voice/speak` | `{session_id}` or `{preview: true}` | streams the latest completed answer, or a made-up test sentence, in the `[speech] voice` voice as `audio/wav` ([voice.md](voice.md#speech)) |
| POST | `/api/voice/speak/stop` | empty | `{stopped}` |
| GET, POST | `/api/wake/listener` | GET none; POST `{client_id, stream_id}` | GET `{holder_client_id, since}` (current public state, for new connections). POST acquires the one wake listener lease (latest acquire wins and takes it over) and returns `{token, lease_seconds, heartbeat_seconds}` (`no-store`). Bound to a connected event stream; 409 `stream_closed`/`stream_unbound`/`client_mismatch`. Publishes live-only `wake.listener` ([voice.md](voice.md#wake-word)) |
| POST | `/api/wake/listener/heartbeat` | `{token}` | 200 public state; renews the 20 s lease (nominal 5 s heartbeat). 409 `not_holder`/`stream_detached` |
| POST | `/api/wake/listener/release` | `{token}` | 204; idempotent. Publishes live-only `wake.listener` when it releases the current holder |
| POST | `/api/wake` | `{token, phrase: "nexus"\|"hey_nexus", score: 0..1, at: client timestamp}` | 202 `{accepted: true}` from the current holder only; publishes live-only `wake.detected`. 409 `not_holder`; 400 bad body. Logs carry phrase/score/timing only ([voice.md](voice.md#wake-word)) |
| POST | `/api/wake/acknowledge` | `{}` or `{token}` | 200 streamed `audio/wav` (mono PCM16, unknown-length header) with the chosen phrase in `X-Nexus-Ack-Text`; empty `[wake] acknowledgements` or unavailable TTS returns 204. A supplied token must be the current holder (409 `not_holder`; malformed token 400). Local UI sound only: never added to the Manager/model context or timeline ([voice.md](voice.md#wake-word)) |
| GET, POST | `/api/voice/playback` | GET none; POST `{client_id, stream_id, playing: bool}` | GET `{playing, client_ids}` for new connections. POST sets that stream's playing state, returns the same global state and publishes live-only `voice.playback` on change. Bound to a connected event stream; 409 on stream/client mismatch |
| GET | `/api/general/agents` | | `{agents: [{id, name, description, model, effort, color, toolboxes, builtin, customized, path, running, session_id}], problems: [{id, path, error}], toolboxes: [{id, description}]}`; `running` is whether a turn is running for that agent, `session_id` its current conversation or null; broken/removed agents appear in `problems`; built-ins `nex`, `annie`, `knuth` ([general-agents.md](general-agents.md)) |
| GET | `/api/general/agents/{id}` | | the agent object plus `body`; 404 when no usable agent has that id |
| POST | `/api/general/agents` | `{id, name, description, character}` | 201 with the new agent object plus `body`, toolboxes empty; 400 invalid value or unknown field; 409 `agent_exists` for a taken id, built-ins included; never overwrites ([general-agents.md](general-agents.md)) |
| POST | `/api/general/agents/{id}/session` | `{new?: bool}` | `{new: false}` (default) returns or creates the agent's current conversation; `{new: true}` starts a fresh one, 409 `agent_busy` while a turn runs; 404 unknown agent; 409 `agent_unavailable` with the reason for a broken or removed agent ([general-agents.md](general-agents.md)) |
| GET/PUT | `/api/general/agents/{id}/memory` | GET none; PUT `{text, revision?}` | like `/api/manager/memory` for `general/<id>/memory.md`: `{text, revision, limit, applies}`; PUT with a stale revision is 409 `{error: "conflict", text, revision}`; 404 unknown, 409 `agent_unavailable` |
| GET/PUT | `/api/general/agents/{id}/character` | GET none; PUT `{text, revision?}` | like `/api/manager/soul` for `general/<id>/agent.md`: `{text, revision, limit, applies}`; `applies` is `next_conversation` for non-Nex and `next_voice_call` for Nex; PUT replaces only the body, keeps the frontmatter and creates a user copy from the built-in first; 409 conflict/`agent_unavailable`, 404 unknown |
| GET | `/api/agent/{name}` | `?project=` or `?directory=` | `Agent` with `prompt` |
| POST | `/api/agent/{name}/customize` | `?project=` or `?directory=` | 200 `Agent` (like `GET /api/agent/{name}`): copy the built-in to `<home>/agents` and record its hash; 404 no built-in, 409 already customized |
| POST | `/api/agent/{name}/reset` | | 200 `{backup}`: move `<home>/agents/<name>.md` to `backups/agents-<time>/` and forget it; 404 no built-in or no copy |
| GET | `/api/project` | | `[Project]` in saved rail order; the Manager's internal storage project is excluded |
| POST | `/api/project` | `{path, name?}` | the project at `path`, created if new; an existing inactive project is restored to `current` in place |
| POST | `/api/project/pick` | `{directory?}` | Open a native folder picker on the Core host; `{path}` is the resolved absolute path, or null on cancel. The optional initial directory expands `~` and is ignored if it does not exist. 409 if a picker is already open; 501 if unavailable or it fails. No server-side timeout. |
| GET | `/api/project/{id}` | | `Project` |
| PATCH | `/api/project/{id}` | `{name?, status?, expected_revision?}` or `If-Match`; at least one of `name`, `status` | `Project`; a stale revision is 409; `status` is `current`, `passive` or `inactive` (see [Project rail](#project-rail-order-status-and-removal)) |
| POST | `/api/project/{id}/move` | exactly one of `{before: id\|null}` or `{after: id\|null}` | `{projects}`: every visible project in the new order. `before: null` is the end, `after: null` the start |
| POST | `/api/project/{id}/remove` | | `{id, removed: true, sessions_kept}`; unregisters the project and keeps its sessions stored, never touching files; 409 while a session is running or has pending work |
| DELETE | `/api/project/{id}` | | 204; **permanently deletes** the project and its sessions (the rail uses `remove` instead) |
| GET | `/api/project/{id}/worktrees` | | the project checkout's worktrees (`repository`, `main`, `worktrees[]`, `project_directory`); 400 outside Git. Paths, branches and `main` come from Git's worktree list at once; `dirty`/`changes` are computed concurrently (limit 4) and cached per worktree. The last known value is returned at once when it is under 60 s old and refreshed in the background if over 2 s old. A worktree never read, invalidated (file/git watch events, Nexus's own Git actions) or older than 60 s is waited for at most 300 ms, then returned as last known (`dirty: null` if never read). If the refresh then finds a different value, one global `git.changed` with `source: "worktree_status"` asks clients to read again. Concurrent listings share one computation; deletion, integration, worktree offers and the model's `worktree` tool always read fresh) |
| GET | `/api/project/{id}/git` | `?worktree=` | registered checkout status, changed paths and line counts, head/upstream/ahead/behind, operation, conflicts, stash count ([Git control-plane API](git.md)) |
| GET | `/api/project/{id}/git/diff` | `?path=`, `?worktree=` | staged and unstaged diffs for one path, capped at 1 MiB each, plus complete-diff `staged_id`/`unstaged_id`; an untracked file's synthesized new-file patch is in `unstaged` |
| GET | `/api/project/{id}/git/file` | `?path=`, `?ref=`, `?worktree=` | one file's text at `HEAD`, `:index`, a branch, tag or commit: `{path, ref, commit, exists, text, size, reason}`; `text` is null with a reason for binary or over 1 MiB text |
| GET | `/api/project/{id}/git/live` | `?worktree=` | working and idle sessions associated with the registered checkout |
| GET | `/api/project/{id}/git/log` | `?path=`, `?ref=`, `?skip=`, `?limit=`, `?worktree=` | commit history page (limit 1–500, default 100), following renames for `path` |
| GET | `/api/project/{id}/git/commit` | `?sha=`, `?worktree=` | commit metadata, body and per-file status/counts (first parent for merges) |
| GET | `/api/project/{id}/git/commit/diff` | `?sha=`, `?path=`, `?worktree=` | one file's commit patch, capped at 1 MiB |
| GET | `/api/project/{id}/git/blame` | `?path=`, `?worktree=` | working-tree blame ranges and commit metadata, tied to the file digest |
| GET | `/api/project/{id}/git/stash` | `?worktree=` | stash entries `{index, sha, message, time, branch}` |
| GET | `/api/project/{id}/git/output` | `?worktree=` | last 100 Git commands run by user action for the worktree, with redacted credentials |
| POST | `/api/project/{id}/git/action` | keyed; `{action, worktree?, paths?, value?, confirmed_live?, …}` | stage, unstage, stage_all, unstage_all, commit (amend/signoff), fetch, pull, push, sync, switch, branch actions, create, checkout_remote, stash actions, resolve, partial patch or discard ([Git control-plane API](git.md)) |
| POST | `/api/project/{id}/files` | `?session=` `{action, path, to?}` | create, rename, duplicate, trash or delete a workspace entry ([Mutations](files.md#mutations)) |
| GET | `/api/project/{id}/files` | `?path=`, `?session=` | one directory level ([Project files and Git](#project-files-and-git)) |
| GET | `/api/project/{id}/file` | `?path=`, `?session=` | UTF-8 text, a SHA-256 `revision` and a language hint; binary, not UTF-8 or over 1 MiB is rejected with 415 `not_text`; the body also has `mime` (guessed type or null), `size` (bytes) and `reason` (`binary` or `too_large`) |
| GET | `/api/project/{id}/file/raw` | `?path=`, `?session=` | the file's raw bytes, streamed with its guessed `content-type` (fallback `application/octet-stream`), `content-disposition: inline`, `nosniff`, `sandbox`, `no-cache`, `etag`, `last-modified` and single HTTP `Range` support (206, `accept-ranges: bytes`) |
| GET | `/api/session/{id}/image` | `?src=` (the markdown src as written, URL-encoded) | a local image a session message references, streamed with an image `content-type`, `nosniff`, `sandbox` and `cache-control: private, max-age=60` ([Session images](#session-images)) |
| PUT | `/api/project/{id}/file` | `?path=`, `?session=`; `{content, expected_revision}` | writes only if the revision still matches; `"new"` creates; 409 `stale_file` ([File writes](#file-writes-k10)) |
| POST | `/api/project/{id}/file/open` | `?path=`, `?session=` | hands a regular workspace file to the OS default application (`open`, `xdg-open`, `startfile`) on Core's machine; refused unless the request comes straight from loopback; with `?reveal=1` it instead shows a file, a folder, or (empty `path`) the workspace root in the file manager (`open -R`, `xdg-open` on the folder or the file's parent, `explorer /select,`; the root itself opens as a folder) and returns `{revealed}` |
| GET | `/api/project/{id}/files/search` | `?q=`, `?limit=`, `?directories=`, `?session=` | `{query, paths}`: visible paths ranked by exact basename, basename prefix, basename substring, path substring, then fuzzy subsequence ([files.md](files.md#search)) |
| GET | `/api/fs/stat` | `?path=` absolute, `~` expanded | stat facts `{path, requested, kind, size, mtime, mime, editable, too_large, project}`; `project` is `{project_id, directory, path}` inside a known root/worktree ([files.md](files.md)) |
| GET | `/api/fs/list` | `?path=` absolute | one directory level `{path, requested, entries}` |
| GET/PUT | `/api/fs/file` | GET `?path=`; PUT `{path, content, revision}` | text `{path, requested, content, revision, language}` or 415 `not_text`; write is revisioned (409 `stale_file`, `"new"` creates), atomic on the resolved target |
| GET | `/api/fs/raw` | `?path=` absolute | raw bytes streamed with the same headers and single-range 206/416 behavior as the project raw route |
| POST | `/api/fs/open` | `{path, action: "open" \| "reveal"}` | open a regular file with the system app or reveal a file/folder on Core's machine; trusted local client only |
| POST | `/api/fs/mutate` | `{action, path, to?}` | absolute/`~` host mutation (`create_file`, `create_dir`, `rename`, `duplicate`, `trash`, no permanent delete); `{action, path, to}` resolved paths, 403 `local_only` for untrusted clients, 403 `protected_path` for protected roots/ancestors ([files.md](files.md#mutations)) |
| GET/POST | `/api/recent-files` | POST `{project_id, directory?, path}` or `{path}` absolute | last 50 opened paths, most recent first in `{files}`; untrusted GET omits absolute entries, untrusted absolute POST is 403 |
| GET | `/api/project/{id}/files/grep` | `?q=`, `?limit=`, `?regex=`, `?case=`, `?word=`, `?include=`, `?exclude=`, `?session=`, `?worktree=` | `{query, files: [{path, matches: [{line, column, length, text, text_offset?}]}], file_count, match_count, truncated, engine}`: content matches grouped by file ([Content search](#content-search)) |
| GET | `/api/project/{id}/prompts` | `?q=`, `?limit=`, `?before=` | prompt history for Up-arrow recall, newest first |
| GET | `/api/project/{id}/mcp` | | this project's `.mcp.json` and `.agents/mcp.json`: `{project_id, file, exists, revision, error, warnings, servers, files, duplicates}`; never starts a server ([mcp.md](mcp.md#project-servers)) |
| GET | `/api/project/{id}/mcp/{name}` | | one project MCP row plus `tool_names` and `log`; never starts a server |
| POST | `/api/project/{id}/mcp/{name}/restart` | | close and reconnect a project server; returns the row |
| GET | `/api/session` | `?project=`, `?directory=` or `?parent=`, plus `?archived=exclude\|only\|include`; `?kind=user\|manager\|chat` | `[Session]`; defaults to user sessions; `kind=chat` lists channel chats and cannot be combined with `project` or `directory` |
| POST | `/api/session` | `{project` or `directory` or `parent, agent?, title?, model?, permission?, effort?, disabled_tools?, worktree?}` | `Session`; with `parent`, a child in the parent's directory (`launched_by: "user"`); `worktree: true` asks the agent to start in a new worktree ([below](#starting-in-a-worktree)) |
| GET | `/api/session/{id}` | | `Session` |
| PATCH | `/api/session/{id}` | `{agent?, title?, model?, permission?, effort?, disabled_tools?, expected_revision?}` (`""` clears model or effort; `If-Match` also accepted) | `Session`; a stale revision is 409 |
| DELETE | `/api/session/{id}` | | 204; interrupts a running turn first |
| POST | `/api/session/{id}/archive` | | `Session` for the whole root tree; idempotent |
| POST | `/api/session/{id}/unarchive` | | `Session` for the whole root tree; idempotent |
| POST | `/api/session/{id}/model` | `{model}`; `""` returns to the agent's own model (400 when it names none); a non-empty ref is remembered | `Session` |
| POST | `/api/session/{id}/agent` | `{agent}` | `Session` |
| GET | `/api/session/{id}/switch-cost` | `?model=`, `?agent=` | `{cache_lost, reasons, cached_tokens, input_tokens}`: ask before switching ([Cache warning](#cache-warning-k9)) |
| GET | `/api/session/{id}/usage` | | the session's spend ledger `{since, models}` (also in `/turn`) |
| GET | `/api/session/{id}/artifact` | | `[{id, mime, name, bytes, source, created}]` |
| GET | `/api/session/{id}/grant` | | `{grants: [...]}`: what "allow for this session" now covers |
| GET | `/api/session/{id}/shared` | | Resolves any session to its root and returns `{root, bytes, max_bytes, entries: [{name, type, size, bytes, writer, written, preview}]}`, newest first; `preview` is at most 500 characters of `repr`. Read-only; no new event. In-memory only, empty after a Core or sidecar restart or after archive/delete |
| DELETE | `/api/session/{id}/grant` | | 204; forget the grants |
| POST | `/api/session/{id}/workspace-tools` | | `Session`; activates the two on-demand workspace tools (idempotent) |
| POST | `/api/session/{id}/directory` | `{directory}` | `Session` + `change`; 200 applied/unchanged, 202 pending while a turn runs |
| GET | `/api/session/{id}/worktrees` | | `{repository, main, session_directory, worktrees: [...]}` |
| POST | `/api/session/{id}/worktrees` | `{action: "list" or "create" or "delete", path?, branch?, base?}` | the list, the created/reused worktree, or the deleted worktree |
| GET | `/api/session/{id}/git` | | branch, ahead/behind and changed paths ([Project files and Git](#project-files-and-git)) |
| GET | `/api/session/{id}/git/diff` | `?path=` | separate staged and unstaged diffs; untracked contents are not included |
| POST | `/api/session/{id}/shell` | `{command}` | 200 `{status, exit_code}`; runs `bash -c` in the session directory (composer `!` mode), adds command and output to context as a user message, never starts a turn |
| POST | `/api/session/{id}/prompt` | `{text?, images?, pastes?, mode?: "send"\|"steer"\|"queue"\|"interrupt"}` | 202. While the disk is below its critical threshold a new turn is refused with 409 and a plain message naming the free space. `send` (default) returns `{status: "busy", turn_id, origin, idempotency_key?}` and is 409 while a turn runs. `steer` and `queue` return `{input_id, mode, state: "pending"}`; while a turn runs they wait, and while idle the daemon starts that input immediately `interrupt` cancels the running turn exactly as `POST …/interrupt` does (denying a waiting approval, cancelling a question, stopping subagents except that an `orchestrate` session's subagents keep running), then starts a turn with this message and returns the `send` body plus `mode: "interrupt", interrupted: true`. Pending steers and queued messages stay and run after it (nothing is returned to the composer). Idle, it is `send`. It is checked first (empty text is 400, archived 409, external worker 409), so a refused message never costs the running turn; it is idempotent under `Idempotency-Key` like `send` ([Pending inputs](#pending-inputs-steer-and-queue), [Image prompts](#image-prompts), [Collapsed text pastes](#collapsed-text-pastes)) |
| POST | `/api/session/{id}/fork` | `{"message_id": "msg_…"}` and required `Idempotency-Key` | 201 `{session, draft}`. Creates an idle session from the settled transcript strictly before that user message; the selected message is returned unchanged as an unsent editable draft. Rejects non-user/unsafe boundaries and busy or unreconciled sources. Pending inputs are neither copied nor run. `draft.compose` is `{text, pastes, images}` in the shapes `POST …/prompt` accepts: `text` carries one marker per collapsed paste (`pastes` holds the full content), `images` carry `data_url` bytes; the `[Image A]` labels are dropped. |
| GET | `/api/session/{id}/input` | | `{inputs, held}` |
| POST | `/api/session/{id}/input/next` | | release a held queue and send its next item |
| PATCH | `/api/session/{id}/input/{iid}` | `{text?, mode?}` | edit text, promote `queue` to `steer`, or `mode: "interrupt"` to run it now ([Pending inputs](#pending-inputs-steer-and-queue)). The id, mode, images and collapsed pastes are kept (only the plain text parts are replaced). 404 once the input is dispatched (no longer pending), 409 while it is being claimed for a turn |
| DELETE | `/api/session/{id}/input/{iid}` | | remove it and return its parts |
| POST | `/api/session/{id}/input/{iid}/move` | `{before}` | reorder pending input |
| POST | `/api/session/{id}/continue` | `{}` | 202 with turn provenance; starts a turn from the stored context and adds no user message. 409 busy/archived/unreconciled or disk below critical (plain message naming the free space), 400 empty, 404 unknown |
| POST | `/api/session/{id}/interrupt` | | 204; cancels the session's turn and its descendants' turns, except that a user interrupt of an `orchestrate` session cancels only its own turn and leaves its subagents running to report |
| POST | `/api/session/{id}/seen` | | 204; a client is showing the session. Stores it for the root and publishes a live-only `session.seen` so every client clears its unread mark |
| GET | `/api/attention` | | `[{session_id, project_id, title, agent, attention}]`, all projects ([Attention](#attention)) |
| POST | `/api/attention/seen` | `{ids?}` | `{seen: [ids]}`: marks these, or all, `failed`/`finished` roots seen. Never answers approvals or questions |
| GET | `/api/session/{id}/open` | `?limit=` (messages, 1..500, default 200) | One bounded bundle to open a session: `{session, starting, messages, messages_more, oldest_seq, turns, turns_more_before, floor, usage, approvals, questions}`; see [Open a session](#open-a-session) |
| GET | `/api/session/{id}/message` | | `[Message]` in order; with `limit`/`before` a page ([Message paging](#message-paging-k6)); with `before` and `turns=1` the page plus the turns covering it |
| GET | `/api/session/{id}/event` | `?after=<event id>&limit=` (≤ 5000) `&type=a,b` | `{events, counts, more, floor, head, generation, history_truncated}`: the retained stored event log |
| GET | `/api/session/{id}/turn` | `?after=<turn id>` or `?before=<turn id>`, `&limit=` (default 50, ≤ 200) | `{turns, more_before, more_after, floor, usage}`: turn summaries, oldest first, and the spend ledger; see [Turn summaries](#turn-summaries) |
| GET | `/api/session/{id}/children` | | `[Session]`, direct children |
| GET | `/api/session/{id}/tree` | | the whole tree containing it, from its root: `Session` + nested `children` |
| POST | `/api/session/{id}/btw` | `{question, request_id?}` | 200 `{session, request_id, inherited, inherited_context}` immediately starts a hidden read-only fork, even while the parent is busy. `inherited_context` is the frozen inherited request prefix as JSON text. Follow the child's ordinary SSE events; nothing enters the parent. 400 empty/invalid question, 409 archived |
| GET | `/api/session/{id}/btw` | child session id | `{session, head, inherited, calls, running, error, messages, partial, events}`: reconnect checkpoint for a side run. Messages exclude the inherited prefix; events are compact tool/nested-call progress. 400 for a non-btw session |
| POST | `/api/session/{id}/handoff` | `{}` | 201 `{from, to, reason, session, summary}`. Writes a summary with one tool-free request, then starts a new root session of the same agent, model, directory and switches whose first message (`delivery: "handoff"`) is that summary; `continued_from` links back. Like any new root session it reloads the global and project MCP configuration and connects enabled project servers; explicit MCP switches carry over, but servers that were only automatically switched off after a failed connect are retried. The new session then starts a turn at once, as `/continue` does, so the agent works from the summary without waiting for a message (`session.handoff_failed` on the new session if that start was refused). The old session is not changed, but takes no new messages while the summary is written (`handing_off`; both clients show a braille-wave "Compacting · a new session opens soon" row and lock the composer). Each attempt has a `handoff_id`; session JSON carries `handoff` (`{id, reason, status: "running"|"stopping", started_at}` or null) and `stopped_handoffs` (`[{id, started_at, stopped_at}]`, oldest first, removed ones omitted), stored in a table so they survive reopening, a Core restart and event pruning. A client disconnect of this POST does not itself stop or orphan the run: it continues in the request task as before stop controls existed. 409 busy/archived/already handing off/handoff_stopped, 400 child or empty session |
| POST | `/api/session/{id}/handoff/{hid}/stop` | `{}` | 200 `{id, status}` with the final truth: cancels a user-started handoff's provider request and replies once settled — `stopped`, or `completed` with `session`, or `failed`, if that won the race. Repeated calls are idempotent and join the same stop. After the commit point (just before the new session is created) a stop waits and reports `completed`. Unknown or another session's id is 404; an automatic handoff is 409 `handoff_auto`. A stopped handoff's original `POST …/handoff` answers 409 `handoff_stopped`. |
| POST | `/api/session/{id}/handoff/{hid}/remove` | `{}` | 200 `{id, status: "removed"}`; idempotent. A stopped handoff is forgotten from session JSON (`stopped_handoffs`) and its events remain; anything else is 409 `handoff_not_stopped` (automatic: `handoff_auto`), unknown is 404 |
| POST | `/api/draft/context` | session-creation fields | the first request a new session would send, with nothing stored ([Configuration](#configuration-provider-login-and-context-budget)) |
| GET | `/api/session/{id}/context` | `?summary=1&breakdown=1` | the provider request body plus `used`, `window`, `exact` context budget; with `summary` only `{used, window, exact, totals}` (and `context_complete` for an external worker child); `totals` is the session's whole-lifetime `{input, cached, output, reasoning, requests, cost}` from the spend ledger, `cost` being `{input, cached, output, total}` in USD at the models.dev base rates, or `null` when a model used has no price. A few bytes instead of the whole request (about 500 KB on a long session). When the newest request's measured input applies (`exact`), `used` is that number and the request body is not built at all; only the character estimate (no measurement yet) builds it. With `breakdown` it also returns `parts`, `parts_exact` and `stats` for the context popover (below); without the flag nothing changes |
| GET | `/api/session/{id}/subagent-usage` | — | descendant session IDs mapped to `{used, window, tool_calls, cost}`; no parent totals or request bodies (below) |
| GET | `/api/session/{id}/snapshot` | | the full frozen session snapshot (agent, prompt, tools, instruction file, child catalog) |
| GET | `/api/session/{id}/export` | `?format=markdown\|json&scope=session\|tree` | a read-only Markdown transcript or JSON document; see [Session export](#session-export) |
| GET | `/api/session/{id}/permission` | | pending approvals |
| POST | `/api/session/{id}/permission/{pid}` | `{reply: "allow" or "deny", scope?, note?}` | 204 ([Approvals](#approvals-k7)) |
| GET | `/api/question` | | every pending `ask` question request |
| GET | `/api/session/{id}/question` | | pending questions for that session (empty list when none) |
| POST | `/api/session/{id}/question/{qid}` | `{answers: [{question_id, selected?, text?}, …]}` | 204; 400 invalid answer, 404 unknown question or session, 409 already resolved |
| POST | `/api/client/view` | `{stream_id, client_id, project?, session?, panel?}` | the stored ephemeral view; 400 invalid id, 404 unknown project or session, 409 `stream_closed` or `client_mismatch` ([Client views](#client-views-ephemeral)) |
| GET/PUT | `/api/manager/soul` | GET `{text}`; PUT `{text}` | Nex's character body from `general/nex/agent.md` plus Core's safety sentence, injected into voice calls and into the Manager's user-side `<soul>` block (tone only, never the frozen prompt or its rules); PUT replaces only the body, keeping the frontmatter, and creates a user copy from the built-in first when absent |
| GET/PUT | `/api/manager/memory` | GET `{text}`; PUT `{text}` | Nex's shared user memory `general/nex/memory.md`; PUT replaces the full file |
| GET | `/api/manager` | | `{enabled, mode, model, fallback: {model, usable, reason, consent}, working, consent, live_consent, call: {call_id, holder, phase, error, card, last_card, live} or null}`: restores the Manager call after a reconnect; `fallback` reports the configured fallback and whether it can run now (`reason` empty when usable; `consent` null when no fallback is configured); `call.live` is voice diagnostics or `null`; `call.last_card` is the most recently dismissed card for the modal to reopen (or `null`); `working` is true while any Manager turn or delegated voice work is in flight, independent of voice speaking ([The Manager](#the-manager)) |
| GET/POST | `/api/manager/session` | none | GET current Manager session metadata or null; POST ensures/reuses it without audio or model work. Session JSON has `kind: "manager"`, title `Nex`, `general_agent: "nex"`, `model`, and `effort` (possibly null for older sessions); chat sessions carry `general_agent: "knuth"` and other sessions `null`. Episodes appear in lists and snapshots; `POST /api/session/{id}/prompt` sends a text-only `send` turn to that specific unarchived Manager session, even without a voice call, through the agent that owns the session's snapshot (409 `agent_unavailable` when that agent is broken or removed). Every `/api/manager/*` route means Nex unchanged |
| POST | `/api/manager/live/stop` | `{stream_id, call_id?}` | 204; holder only, closes audio while preserving the control call and backend session. With a stale `call_id`: 200 `{ok: true, ignored: true}` and nothing changes |
| POST | `/api/manager/start` | `{stream_id, client_id, audio?: boolean}` | start the call on this client, or move it here: `{call_id, holder, mode, model}`; 409 `manager_disabled` or `stream_closed` |
| POST | `/api/manager/wake` | `{stream_id, client_id}` | Enable the Manager persistently if needed and start an audio call; returns the start response plus `enabled_now` |
| POST | `/api/manager/stop` | `{stream_id, call_id?}` | 204; ends the call, never stops a session. With a stale `call_id`: 200 `{ok: true, ignored: true}` and nothing changes |
| POST | `/api/manager/live/start` | `{stream_id}` (holder) | Opens the selected voice, `duplex` (connects to `manager.duplex_url`) `live` (GPT-Live with Codex consent) or `cascade` (Core-side STT/TTS with `manager.cascade_url`): `{call_id, audio}`. A startup failure never changes backend |
| WS | `/api/manager/live/audio?stream_id=&token=` | binary PCM16 mono 24 kHz both ways; text `mute`/`unmute` from client, `clear` from Core to discard queued speech | holder only; close codes 4401, 4403, 4404, 4409 |
| POST | `/api/manager/say` | `{stream_id, text, source: "typed" or "speech"}` | 202 `{turn_id}`; the answer arrives as `manager.*` events |
| POST | `/api/manager/message` | `{origin: "whatsapp", message_id, text, quoted?: {text, from_user}, forwarded?, images?: [{name, data_url}], images_quoted?, voice_note?}` | 202 `{message_id, turn_id, status: "queued"}`; accepts one local-process message for the user's direct WhatsApp chat without a voice call or client stream. It runs in Knuth's service (his current unarchived conversation, created if needed), not Nex's; an id Nex already holds in memory stays with Nex's records. `origin` only `"whatsapp"`; `message_id` 1–200 characters; `text` non-blank and at most 4,000 characters (16,000 when `voice_note: true`), and may be empty when `images` is non-empty (the visible text is then `[photo]`); `quoted.text` over 4,000 characters is clipped and says so. `images` is validated like `POST /api/session/{id}/prompt` before the message is accepted (at most 8, 8 MiB total, PNG/JPEG/GIF/WebP with matching bytes; a bad image is 400 and leaves no record); `images_quoted: true` says they belong to the quoted message and requires `images`; `voice_note: true` marks `text` as a transcript. A direct message with images taints the episode; a photo with no caption is source `photo` (no authority, cannot act or confirm) and its turn note says so; a caption keeps the user's typed authority unless `forwarded: true`; a voice note stays `typed` (a spoken yes confirms) with a transcript-mistake note. Images stay in memory until the turn starts, when the runtime stores them as artifacts; they are never logged or put in records or errors. The same `(origin, message_id)` returns the existing in-memory record with its current status and never starts a second turn, also concurrently. `forwarded: true` is source `forwarded` (cannot act, confirm or clear a confirmation and does not count as a user utterance); quoted text is a neutralised data block and never part of the heard words. Body limit 12 MiB. Invalid input and Manager disabled / missing consent use the same statuses and error shapes as `typed_session` (400 invalid; 409 `manager_disabled` or `consent_required`) |
| GET | `/api/manager/message` | `?origin=whatsapp&message_id=&wait=0..30` | 200 `{message_id, turn_id, status, text, error}`: `status` is `queued`, `running`, `completed`, `failed` or `interrupted`; reads Knuth's in-memory record, or Nex's for an id Nex still holds. `text` is the last assistant message of that turn that has text (its text parts joined, as stored; no reasoning, tool output or earlier step; includes the `To confirm:` block when confirmations were created or delivered in the turn; a completed direct WhatsApp turn with no assistant text gets the fallback `I don't have an answer yet; I'll follow up as soon as I do.`), `error` is `{code, message, fix}` or null, and both are null when absent. `wait` defaults to 0 and returns as soon as the status is final or at the timeout. 404 for an unknown id: records live in memory only and keep the last 256 finished ones, bounded, never dropping an unfinished one. Invalid query is 400. Every accepted message reaches a final status; dropped, cancelled, stopped or failed turns are `failed`/`interrupted` |
| POST | `/api/channel/message` | `{origin: "whatsapp", chat: {id, name, kind}, message_id, sender: {id, name, role}, text, at, answer, quoted?: {text, sender_name, from_nexus}, images?: [{name, data_url}], images_quoted?, voice_note?}` | 202 `{message_id, session_id, status}` with `status` `stored` or `queued`; stores a WhatsApp group or approved direct message in the chat's `chat` session, or starts one answer turn when `answer: true` (Manager enabled and provider consent required; `other` asking for an answer is 422). `text` stays required and at most 4,000 characters (16,000 when `voice_note: true`); `images` has the same validation as prompts (400 on a bad image, before anything is stored), `images_quoted: true` requires `images`, and `images` or `voice_note: true` with `answer: false` is 400. Images reach the model as image parts and are stored in the chat session (not over the daily answer limit), while `voice_note` is marked in the message fence; images are never logged or put in the durable index or records. Body limit 12 MiB. Duplicates of `(origin, chat.id, message_id)` are deduped concurrently and, for stored messages, after a restart. Invalid input is 400 ([channels.md](channels.md)) |
| GET | `/api/channel/message` | `?origin=whatsapp&chat_id=&message_id=&wait=0..30` | 200 `{message_id, session_id, status, text, error}`: `status` is `stored`, `queued`, `running`, `completed`, `failed` or `interrupted`; `text` and `error` are null when absent; `wait` defaults to 0; 404 unknown; 400 bad query |
| GET | `/api/channel/chats` | `?origin=whatsapp` | 200 `{chats: [{chat_id, name, kind, session_id, messages, answers_today, last_at}]}` |
| GET | `/api/channel/outbox` | `?origin=whatsapp&wait=0..30` | 200 `{messages: [{id, to, text, created}]}` waiting outgoing messages, oldest first (at most 20), optionally waiting up to 30 s; 400 bad query ([channels.md](channels.md#outgoing-messages-outbox)) |
| POST | `/api/channel/outbox/{id}` | `{status: "sent" \| "failed", message_id?: 1..200 chars, error?: string}` | 200 `{id, to, status, state, message_id, error}`; idempotent for the same report, 409 conflicting, 404 unknown, 400 invalid body |
| POST | `/api/manager/cancel` | `{stream_id}` | `{cancelled, muted, dropped, reason?}`: barge-in |
| POST | `/api/manager/activity` | `{stream_id, listening, speaking}` | 204 |
| POST | `/api/manager/card/dismiss` | `{card_id, stream_id?}` | 204; closes the card and keeps it as `last_card` for reopen; a stale card id changes nothing; `stream_id` when given must be the holder |
| POST | `/api/manager/card/choose` | `{card_id, option}` | 202 `{turn_id}`; validates the current `choices` card and option (stale card: 409 `card_stale`; invalid option: 400), clears the card and queues the user's typed utterance `The user picked "<label>" for "<prompt>".` |
| POST | `/api/manager/navigate/result` | `{stream_id, request_id, ok, reason?}` | 204; an unknown or late request id is ignored |
| GET | `/api/manager/episode` | | the Manager's own past conversations, newest first, `[{id, created, updated, continued_from, model}]`; open one with the session routes or the inspector |
| GET | `/api/manager/context` | | `{title, document, episode, episodes, clipped}`: the Manager's context as bounded, read-only text (the voice assistant's exact instructions for the current or last call, the Manager's own `<soul>` and `<manager_memory>` blocks, episodes, recap, state snapshots and deltas, recent log) for the header's debug modal ([manager.md](manager.md#the-context-modal-debugging)) |
| GET | `/api/manager/audit` | `?limit=&tool=` | what the Manager did on the user's words, newest first: `[{id, time, episode_id, turn_id, agent, chain, tool, target, heard, ok, result}]`; `agent` is the General agent that acted (old rows default to `nex`), `chain` is the `>`-joined request path for asks and asked turns (`nex>annie`) or null |
| GET | `/api/event` | `?session=` (that session and its descendants), `?cursor=<generation>:<id>` (or `Last-Event-ID`) | server-sent events (below) |
| GET | `/api/info` (handshake) | | `api_version` is `{major, minor}`. A client sends nothing past `/api/info` when the major differs; a newer minor only adds fields, so older clients keep working and say what they lack |
| GET | `/inspector` | | the session inspector page ([inspector.md](inspector.md)); static, no token needed to load it |

Configuration patch paths and polling behavior are described in [config.md](config.md).

`POST /api/restart` answers before the daemon stops. It spawns a detached
`nexus daemon restart` for the same home and port, so the replacement answers
again shortly; clients reconnect through their normal loop and resync on the new
pid. Without `force`, a running turn is a 409 rather than a silent interruption.
`GET /api/info` computes `code_disk` per request through
`doctor.source_fingerprint`, which is cached by each file's mtime and size.

### Objects

```jsonc
// Project
{"id": "prj_…", "path": "/abs/path", "name": "repo", "created": 1793…, "updated": 1793…,
 "revision": 1}

// Session
{"id": "ses_…", "project_id": "prj_…", "directory": "/abs/path", "title": "…", "agent": "build",
 "parent_id": null, "parent_call_id": null, "launched_by": "user", "children": ["ses_…"],  // who launched whom; a child row also has "tokens" (input + output spent)
 "fork": null,  // a fork child: {"parent_id": "ses_…", "inherited": 12}; its first `inherited` messages are copied from the parent, in order
 "worker": null,  // an external worker child (external-workers.md): {provider, label, model, status, permission_mode, context_complete: false, disclosure, not_applied, …}; its `tools`, `skills` and `mcp` are []
 "model": "codex/gpt-6.1-terra", "model_source": "session",   // session | agent | parent | none (default: only before models were remembered)
 "effort": "high", "effort_source": "agent",                    // session | agent | provider
 "tools": ["read", "edit", "write", "ask", "code", "change_session_directory", "worktree"], "disabled_tools": ["bash"],
 "workspace": {"entry": true, "active": false},   // on-demand control state
 "starting_directory": "/abs/path",               // frozen into the system prompt
 "directory_changed": false, "directory_change": null,  // or {from, to, status: "pending", source}
 "permission": "ask", "status": "idle", "revision": 1,  // revision increments on mutation
 "running_shells": 0,                               // background bash jobs running in this session and its descendants; a job follows a handoff to its continuation (0 when none)
 "created": 1793…, "updated": 1793…,
 "last_user_message_at": 1793…,                    // latest persisted user message timestamp (null when none; excludes structured notices)
 // Manager sessions only: "general_agent": "nex" (or the owning agent id), "last_user_message": "…" or null (one line, at most 80 chars; only yes/no/thanks utterances are skipped);
 // "automation": null, or for a General-agent routine run {id, name, firing_id, limits, notify} (with last_user_message null)
 "run_started_at": 1793…,                          // latest prompt-started turn's start (null when none; excludes notice-only turns; a steer leaves it unchanged)
 "archived": false,                                // archive is separate from busy/idle status
 "snapshot": {"version": 2, "origin": "created", "created": 1793…, "directory": "/abs/path",
              "agent": {"name": "build", "source": "project", "path": "…/build.md", "fingerprint": "sha256:…"},
              "instructions": {"path": "…/AGENTS.md", "status": "loaded", "bytes": 123, "sha256": "sha256:…"},
              "current_instructions": {"path": "…/AGENTS.md", "status": "loaded", "bytes": 123, "sha256": "sha256:…"},
              "workspace": {"entry": true, "active": false}, "directory_changes": 0,
              "granted_tools": ["read", "bash", "edit", "write", "ask", "code"],
              "child_agents": [{"name": "scout", "description": "…", "mode": "subagent", "source": "builtin",
                                "path": "…/scout.md", "fingerprint": "sha256:…"}]}}

// Worktree entry (in the worktree list)
{"path": "/abs/wt", "head": "…", "branch": "feature", "bare": false, "detached": false,
 "locked": null, "prunable": null, "main": false, "exists": true, "dirty": false, "changes": 0}

// Agent (see agents.md)
{"name": "quick", "description": "…", "source": "builtin", "path": "…/quick.md",
 "mode": "subagent", "color": null, "model": null, "effort": "low", "tools": null, "steps": 40,
 "permission": {}, "builtin": true, "customized": false, "outdated": false, "custom_path": null}
                    // a subagent-capable agent also has "subagent": {pool, fallbacks, …}; an agent with the
                     // `session` tool has "delegates": ["scout", "quick", "build"] (clients warn while one has no model)

// Message (parts encoded as in stream-events.md, including raw wire items)
{"id": "msg_…", "session_id": "ses_…", "seq": 2, "created": 1793…, "role": "assistant",
 "parts": [{"type": "tool_call", "id": "call_…", "name": "bash", "arguments": "{…}", "origin": "codex", "raw": {…}}]}
// A message also has `"origin": "manager"` (the message level, not a part's provider) when the Manager sent it into
// the session on the user's words; clients label it `via Manager`. `"origin": "browser"` is a point-and-comment sent
// from the Nexus browser extension (62.5); clients label it `via Browser`. `"origin": "scheduled"` is a scheduled
// send's first message; clients label it `via Scheduled`. Any other origin is shown as `via <origin>`. A message typed by a person has no `origin`.
// Optional `"delivery"` is `steer`, `queued` or `handoff`.
// Optional `"notices"` carries structured facts about Core notices in this message; the message text is always
// exactly what the model received. A finished `wait: false` child adds
// {"kind": "subagent", "state": "finished"|"failed"|"interrupted", "session_id": "ses_…", "agent": "build",
//  "title": "…", "model": "provider/model", "effort": "high"|null, "duration": 310.2}. Older notices have no
// metadata; clients fall back to parsing `Sub agent ses_… (agent …) finished.`.

// Pending approval (also the data of permission.asked)
{"id": "per_…", "session_id": "ses_…", "tool": "bash", "call_id": "call_…", "args": {"command": "ls"},
 "rule": "bash(git *)"}   // `rule` only when a permission rule made it ask (docs/tools.md#permission-rules)

// Pending question (also the data of question.asked)
{"id": "qst_…", "session_id": "ses_…", "call_id": "call_…", "created": 1793…,
 "questions": [{"id": "db", "question": "Which database?",
                "options": [{"id": "pg", "label": "PostgreSQL", "preview": "…"}],
                "multiple": false, "allow_free_text": true}]}

// Answer item (POST …/question/{qid})
{"question_id": "db", "selected": ["pg"], "text": null}
```

Questions are separate from approvals: an answer is data for the model, never a
permission grant. Every question in a request must be answered exactly once, and
every question accepts free text (alone or with selections). Unknown question or
option IDs, duplicate or missing answers and invalid selection counts get 400 and
leave the request pending. A second reply to a resolved request (including after
cancellation) gets 409, with no second event or tool result; a bounded set of
recent resolutions is remembered, so a much older id gets 404 instead. Questions
live in memory and have no daemon-side timeout; they end with an answer or with
cancellation. Shapes and limits: [tools.md](tools.md#ask).

`permission` is `ask` (bash waits for a reply; read, `bash_output`, `bash_kill`,
`ask`, `edit`, `write`, the outer `code` call and workspace controls never ask)
or `allow` (the default for new sessions; nothing asks). Session-directory edits are approval-free by fixed
policy; see [tools.md](tools.md#file-mutations). `status` is
`busy` while a turn runs.

### Turn summaries

`GET /api/session/{id}/turn` (since `api_version` 1.2) returns what a client
shows about each turn without reading the event log: status, steps, stop,
error, recovery, every provider request with its `provider/model` ref, effort,
token usage, reasoning time, response speed (`output_tps`, with nullable
`first_output_at`), and attempts (retries), and each tool call's timing
and error flag. Tool arguments and output stay out; they are in the messages.

- No cursor: the newest `limit` turns. `after=<turn id>`: the oldest `limit`
  turns started after that turn (reconnect). `before=<turn id>`: the newest
  `limit` turns before it (load earlier). Turns are always oldest first.
- `more_before` / `more_after`: whether older / newer turns exist beyond the page.
- `floor.seq`: messages with a lower `seq` have no summary (their turns were
  pruned, or they predate turn records). `null` when every message is covered.
- `usage`: the session's spend ledger per model, every request and attempt
  counted. It outlives pruned turns. `since` is when its first row counted
  (`null` when nothing was counted); for an older session totals start there.
- `usage` on a request or attempt is `null` when unknown (no report, or a crash
  before the provider reported it), never zeros. A request's usage is the sum of
  its attempts'.
- `output_tps` is the completed attempt's output tokens per second: usage
  `output_tokens` divided by seconds from the first generated delta to `Done`.
  It is `null` when usage is missing or the window is under 0.05 s; a retry
  resets the window. `first_output_at` is that first delta's timestamp.
- `stop` is the loop's `TurnEnd.stop` (`ended`), else the last request's stop.
  `ended` is `{stop, steps}` once the loop ended the turn, else `null`.
- `message_id` ties a request to its assistant message; `start_seq` is the last
  message seq before the turn.
- Requests that predate this version were backfilled once from the events that
  were still retained: `model` is then the bare provider model id (no
  `provider/` prefix), and usage is filled only where exactly one `usage` event
  fell in the request's range.
- 404 for an unknown session; 400 for an `after`/`before` turn that is not in
  this session, both cursors at once, or a `limit` below 1.

```json
{
  "turns": [{
    "id": "trn_…", "status": "completed", "started": 1793241740.77, "finished": 1793241775.34,
    "start_seq": 150, "steps": 2, "stop": "end_turn", "ended": {"stop": "end_turn", "steps": 2},
    "error": null, "recovery": "none",
    "requests": [{
      "id": "req_…", "step": 1, "status": "completed", "model": "openai/gpt-6.1-terra", "effort": "low",
      "started": 1793241740.78, "finished": 1793241747.71, "stop": "tool_calls", "error": null,
      "message_id": "msg_…", "usage": {"input": 48880, "cached": 48384, "output": 89, "reasoning": 0},
      "reasoning_seconds": 2.1, "first_output_at": 1793241742.89, "output_tps": 12.97,
      "attempts": [{"n": 1, "status": "completed", "delay": null, "started": 1793241740.78,
                    "finished": 1793241747.71, "error": null,
                    "usage": {"input": 48880, "cached": 48384, "output": 89, "reasoning": 0}}]
    }],
    "tools": [{"call_id": "call_…", "name": "bash", "state": "inserted",
               "started": 1793241747.72, "finished": 1793241748.01, "is_error": false}]
  }],
  "more_before": false, "more_after": false, "floor": null,
  "usage": {"since": 1793241740.79,
            "models": {"openai/gpt-6.1-terra": {"requests": 1, "input": 48880, "cached": 48384,
                                                "output": 89, "reasoning": 0}}}
}
```

<a id="tool-result-diff"></a>
**Tool result `diff`.** A successful `edit` with `version` + `lines` ([tools.md](tools.md#edit)) records the exact
unified diff of its changed lines as `diff` (a string; `null`/absent for every other result). It is UI-only: Core
never puts it in a provider request. It is persisted with the call and appears (1) live, in the `tool_end` event's
`result.diff` and the tool message's `tool_result` part in `message.added`; (2) when a session is reopened, in the
`parts` of the stored tool message (`messages`, session export) and in the inspector's per-turn `tools` rows
(`tools[].diff`). It is not in the compact `turn.summary` tool entries.
```json
{"type": "tool_result", "call_id": "call_…", "output": "edited a.py (lines 2–2 → 1 line; version now 7be014)",
 "is_error": false, "media": [], "raw": null,
 "diff": "--- a/a.py\n+++ b/a.py\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c"}
```

After every turn closes (completed, failed or interrupted) the daemon publishes
a durable `turn.summary` event whose `data` is that turn's entry, before the
`session.status` idle event. Startup recovery publishes one for each turn it
closes. A client replaces its copy of that turn with it.

### Checks

Which tests, linters, type checks and builds really ran, how they ended, and on which code. A root session's turn
entries (`GET …/turn`, `…/open` and the `turn.summary` event) carry `checks`; sub agent sessions' turns do not. It is
metadata for the turn footer, like duration and cost: it is not in the timeline and never reaches the model.

```json
"checks": {
  "status": "ran",
  "checks": [{
    "name": "cargo test", "kind": "test", "also": ["cargo clippy"],
    "command": "cargo test && cargo clippy", "directory": "/path/to/repo",
    "scope": "all", "result": "failed", "reason": "one of cargo test, cargo clippy failed", "exit_code": 101,
    "finished": 1793241748.01, "commit": "9f2c…", "dirty": true, "stale": false, "session_id": "ses_…"
  }]
}
```

- The list holds the checks started in the root's session tree since the last message the user typed that started a
  turn (so turns woken by a notice or started from the queue keep them), until the turn after this one starts. A
  command with several checks is one entry, named after the first, with the others in `also`.
- A later run in the same directory replaces a passed check of the same name. It replaces a `failed` or `unclear`
  one only when it has the same targets or none; otherwise both stay.
- `scope`: `all`, `part` (targets or filters narrow it) or `null` (unknown: custom, make and package scripts).
- A check that has not finished has `result: "running"` and `finished: null`.
- Order: failed, running, unclear, passed; stale after fresh within each; then oldest first.
- `kind`: `test`, `lint`, `types`, `build` or `custom` ([project `[checks]`](config.md#project-checks)).
- `result`: `passed` (exit 0 that can only mean success), `failed` (nonzero, and only a check could have caused it) or
  `unclear`, with `reason`. When the check is in the last pipeline its own recorded exit code decides
  (`pytest | grep x` passes if pytest did); an earlier pipeline or a later `;`, `||` or `&` can hide the status, another command may have
  failed, the run timed out or was killed, and so on. Output is never read to decide.
- `commit`, `dirty`: the repository when the check ran; `null` when unknown.
- `stale`: `true` when the working tree differs now from what the check saw, `null` when that cannot be told (no
  repository, or describing it took over a second).
- `status`: `running` while any listed check is; `ran`; `none` (no check seen although files changed); `not_needed` (no file changed); `unknown` (external
  worker, not a repository, a sub agent in another directory, or a turn without records).

`GET /api/session/{id}/checks` returns `{"session_id": <root>, "turn_id": <its newest turn or null>, "checks": …}` for
the session's tree. While someone is subscribed, later changes (staleness, a background check finishing) to recently
read sessions arrive within a few seconds as a live-only `session.checks` event with the same three fields.

### Open a session

`GET /api/session/{id}/open` (since `api_version` 1.6) is the one request a client makes to show a session. It
replaces the four parallel reads (`GET /api/session/{id}`, `…/snapshot`, `…/message?limit=`, `…/turn`) and the
sequential older `…/turn?before=` pages that followed. Query: `limit`, the number of messages (1..500, default 200;
a non-integer is 400). 404 for an unknown session. `Cache-Control: no-store`.

```jsonc
{
  "session": {…},          // the full session row, as GET /api/session/{id} (skills and mcp included)
  "starting": {…},         // the frozen starting-context snapshot, as GET …/snapshot
  "messages": [Message],   // the newest `limit` messages, oldest first
  "messages_more": true,   // older messages exist
  "oldest_seq": 812,       // null when there are no messages; the next `before`
  "turns": [Turn summary], // exactly the turns covering `messages` (see below), oldest first
  "turns_more_before": true, // turns older than the first one returned exist
  "floor": {"seq": 40},    // as in Turn summaries: messages below have no summary; null when all are covered
  "usage": {…},            // the session's spend ledger (all turns, however many are returned)
  "approvals": [Pending approval], "questions": [Pending question]  // this session's pending waits
}
```

**Which turns.** A turn owns the messages after its `start_seq`. The bundle holds the turn that owns the oldest
returned message and every turn after it, including a running one with its live `partial`. With no messages it holds
the newest turns. At most 500 turns are returned (the newest); beyond that `turns_more_before` is true and the
timeline says the older turns' details were not loaded, as before. Older turns come with older messages (below), so
the history a client holds is always messages and their turns together. Turn summaries for turns whose messages are
not loaded are never read on open, so open cost is bounded by `limit`, not by how long the session is.

**Older history.** `GET /api/session/{id}/message?before=<oldest_seq>&limit=<n>&turns=1` returns the usual page
`{messages, more, oldest_seq}` plus `turns` (the turns covering that page, ending before `before`; a turn that
straddles the boundary appears in both responses and a client replaces by id), `turns_more_before` and `floor`.
`turns=1` without `before` is 400. The ledger is not repeated: it already counts every turn.

**Budgets.** The bundle is bounded by its limits, not by history length. The test suite builds a large session
(thousands of turns) and fails when `/open` (200 messages), an older page (100 messages with `turns=1`) or the
`summary` form of `/context` grows past 1 MB, 512 KB and 1 KB respectively (R4 in
plan 50 (archived in git history)); `GET /api/snapshot` and the session lists have their own bounded sizes.

### Archive and session lists

Archive state is per root tree: `POST …/archive` and `POST …/unarchive` apply
to the named root and every descendant in one transaction and are idempotent.
A child-only request gets 400 naming its root; the operation must start from
the root. The response is the root `Session` with `archived` set. Repeating an
operation that changes nothing returns 200 with no transition event. Archive returns 409 if a background job in the tree is still running.

Clients expose this as `/archive`. They close the tabs named in the single
`session.archived` event's `sessions` list, using normal tab-close neighbour
selection, regardless of which client or Core initiated it. An open archived
session on mobile returns to Sessions. Unarchive does not reopen closed tabs.

`GET /api/session` filters by `archived`:

| Value | Returns |
| --- | --- |
| `exclude` (default, or omitted) | unarchived sessions only; archived trees are hidden |
| `only` | archived sessions only |
| `include` | every archived and unarchived session |

The filter applies to `?project=`, `?directory=` and `?parent=` lists; for
`?parent=` it filters the direct children. Any other value is 400. Explicit
`GET …/session/{id}`, `…/tree`, `…/children`, `…/message`, `…/event` and
`…/snapshot` ignore archive state, so an archived session stays readable and
inspectable.

Archiving is refused with 409 while the root or any descendant is running a
turn or waiting for an approval or question; nothing is interrupted. Archived
sessions refuse a prompt (409, naming the unarchive command) and refuse a new
child in the tree (409) until unarchived. Unarchive restores availability but
does not start a turn. Archive state never deletes messages, events, snapshots,
directories, worktrees or branches, and it does not stop a
background bash job. A background job's finish notice is stored as context but
does not wake an archived session; it is present when the user later unarchives
and resumes.

The daemon also archives idle trees itself (no API call): a root session whose
whole tree has had no activity for `[sessions] auto_archive_idle_seconds`
(default one hour; `0` disables) receives the same transition and one
`session.archived` event. Trees that are running, waiting for an approval or
question, holding pending input or running a background job are left alone
([config.md](config.md#sessions-settings), [daemon.md](daemon.md#session-archiving)).
Trees whose [attention](#attention) is `failed` or `finished` are left alone too.

### Attention

Which sessions need the user, and why: the same answer for every client, also after a restart. Every session row in
`GET /api/snapshot` and every session object (`GET /api/session/{id}`, `session.updated`) has `attention`, which is
`null` (always for sub agents and non-user sessions) or:

```json
{"state": "waiting", "since": 1766650000.0, "reason": "approval: bash", "session_id": "ses_..."}
```

`since` is epoch seconds, `reason` at most 200 characters, and `session_id` the session that causes it (a sub agent
for some waits, otherwise the root). `state`, highest first:

- `waiting`: an approval, question or blocked sub agent anywhere in the tree.
- `failed`: the root's latest turn failed, or stopped other than by the user's interrupt, and has not been seen. A
  turn cut short by a Core restart is not a failure (it can be continued); if the continuation fails, that shows.
- `finished`: the latest turn completed after the root was last seen and nothing in the tree runs.
- `review`: seen and idle, and the root session's directory is in a linked worktree that is dirty or ahead of the
  main checkout's branch and not integrated. Only the root's folder is checked, not worktrees its sub agents work
  in. Checked after each turn, on that worktree's `git.changed` (which needs a file watch), after integration and at
  daemon start. Never for archived sessions. `reason` is for example `2 uncommitted changes, 1 commit ahead`.

After a handoff only the newest continuation has a value. Archived sessions keep `failed`/`finished` until seen.
On the first start after the upgrade everything that had already ended counts as seen. Values are cached: reading
one is a memory lookup, and a change reaches rows shortly after the event that caused it, announced by
`session.attention` `{id, attention}` (only when the value changes).

`GET /api/attention` takes no parameters and lists all projects: `waiting` oldest first, then `failed`, `finished`
and `review`, each newest first. `title`, `agent` and `project_id` are those of the root `session_id`:

```json
[{"session_id": "ses_root", "project_id": "prj_1", "title": "Fix login", "agent": "build",
  "attention": {"state": "failed", "since": 1766650000.0, "reason": "boom", "session_id": "ses_root"}}]
```

`POST /api/attention/seen` takes `{"ids": ["ses_root"]}`, or `{}` for "mark all seen" (`"ids": null` is the same;
`[]` marks nothing). It answers `{"seen": ["ses_root"]}`: the roots that were `failed` or `finished`, sorted by id.
Other ids are ignored; `waiting` and `review` are not changed by it. A marked root may then show `review`.

### Workspace controls

`POST /api/session/{id}/workspace-tools` activates `change_session_directory` and
`worktree` (idempotent; also for sessions whose stored snapshot predates them)
and returns the session. The activation is stored with the snapshot. New
sessions already contain both controls; older sessions keep their frozen tools.

`POST /api/session/{id}/directory {directory}` validates an existing directory
(absolute, or relative to the current session directory) and moves the session.
Idle: **200** with `change.status: "applied"` (or
`"unchanged"`), the same forward announcement a tool call produces, and a
`session.directory_changed` event. Busy: **202** with
`change.status: "pending"`; the move is applied at the next tool/model dispatch
or when the turn ends. Session JSON shows the target in `directory_change` until
then. A second pending request gets 409. Errors: 400 for a missing/empty path or
a path that is not an existing directory, 404 for an unknown session.

`GET /api/session/{id}/worktrees` and
`POST /api/session/{id}/worktrees {action}` list, create/reuse or delete Git
worktrees for the session directory's repository. `path` is absolute or relative
to the main checkout. Create returns `path`, `branch`, `created`/`reused` and
does not change `directory`. Delete refuses the main checkout, dirty, locked or
missing worktrees, and paths used by a session, a project or a pending move; it
never deletes a branch. 400 carries Git's or the validation message; 404 is an
unknown session.
Limits and intent: [tools.md](tools.md#workspace-control-tools).

### Manual continuation

`POST /api/session/{id}/continue` starts one normal turn from the session's
stored context. It is an explicit client action: reconnecting, reading a
session, restarting the daemon and startup recovery never continue a session by
themselves.

`/continue` is available for any idle session, including after a successful turn;
Core still rejects an empty, archived, busy or unreconciled session.

Client behaviour (plan 37): the clients show a pending working row the moment the user
runs `/continue` or sends, without waiting for the 202 or the `busy` event. While Core is
not connected the call is queued and sent once connected with its one `Idempotency-Key`
(the key makes a resend after a reconnect safe); a 409/400 removes the row and shows the
reason; after 10 s without an answer the client offers Retry with the same key. The
daemon checks only that the session stores a message (`Store.has_messages`, an indexed
probe), not the whole conversation.

The request contains no user text. The daemon sends the frozen system prompt and
the saved messages exactly as they are, in order; it appends no synthetic user
message such as "continue" or an empty message, and it rewrites no history. It
uses the session's current effective model, effort, tools, permission and
directory, records the new provider request, response and any subsequent tool
calls like an ordinary prompt, and supports interruption, approvals and
questions.

When a session was interrupted while sub agents (including deeper descendants)
were running, `/continue` resumes them instead of running the parent immediately.
Each deepest interrupted descendant starts its own continuation turn (still with
no user message) and its report route to its parent is restored, so its result
is delivered as a normal sub agent report. An interrupted parent runs its
continuation once all of its resumed children have reported; in this case the
202 response has no parent `turn_id` yet. The parent's synthetic result for the
interrupted `session` call says the sub agent was interrupted and that on
continue it will resume and report its result as a sub agent report. Interruption
markers are stored on the descendant session rows (`resume_marker`). A new user
message or any other non-continuation turn on a parent clears its descendants'
markers, so they are no longer resumed automatically. Continuing a marked child
directly continues that child and restores its report route to its parent.

```jsonc
// 202 from POST /api/session/ses_…/continue
{
  "status": "busy",
  "turn_id": "trn_…",
  "origin": "continuation",
  "continuation": {
    "predecessor": {
      "turn_id": "trn_…", "request_id": "req_…", "status": "interrupted",
      "request_status": "interrupted", "step": 2, "stop": null,
      "link": "request", "legacy": false, "note": null
    },
    "reconciliation": null          // or {calls, tool_message, notice}
  },
  "reconciled": null
}
```

| Situation | Status |
| --- | --- |
| A turn is already running (`session.status` `busy`) | 409; nothing is interrupted |
| The root tree is archived | 409 with the unarchive command |
| The session has no stored messages | 400, saying to send a prompt first and naming the prompt endpoint/CLI |
| The session has an unfinished durable turn | 409; restart the daemon so startup recovery reconciles it |
| Unknown session | 404 |
| Missing or wrong token | 401 |

`predecessor` names the preceding turn and its last provider request when they
exist. `link` is `request`, `turn` (a turn with no request), or `none`; a legacy
conversation without execution records says so in `note` rather than inventing a
link. A crash during a continuation keeps this object in `turn.data`, and
startup recovery reports it in `turn.recovered`.

Before a provider request is made, every saved tool call must have a result. If
a crash left calls dangling, the continuation closes them from durable evidence
and appends one labelled `[Nexus recovery: continuation reconciled interrupted
tool calls]` user notice. A completed result is preserved; a started call says
its outcome is unknown and is never re-run; a saved call that never started says
so; a legacy call with no execution record is labelled unknown. The tool message
and notice are committed in one transaction, so repeating the continuation
sends the reconciled context unchanged and appends nothing again. Partial
provider output remains diagnostic history in the event log and is never
reconstructed into arguments or reasoning.

Continuation announces itself in the durable `session.status` `busy` event:
`{status: "busy", turn_id, origin: "prompt" | "continuation", continuation?,
reconciled?}`. The matching idle event carries the same `turn_id` and `origin`,
and startup recovery's `turn.recovered` carries `origin` and `continuation` too.
This is execution/API metadata; it is not an extra model-visible user message.
After an ambiguous network failure, retry only with the same retained
`Idempotency-Key` (see below). Without a key, inspect the session or event log
before taking another action: the turn may already have started.

### Mutations, retries, continuation and reconnect

These four actions are separate and never substitute for one another:

| Action | Owner | What is retried/replayed | Durable evidence | It never… |
| --- | --- | --- | --- | --- |
| Client retry of the same mutation | client + `mutation` journal | One keyed HTTP request, replayed with the original status/body | `mutation` row: key, fingerprint, operation, target, accepted, turn/resource, status/body, expiry | Creates a second turn or repeats an event |
| Provider request retry inside a turn | agent loop + `turn_attempt` | Only a pre-stream transport/429/502/503/504 failure, bounded by policy | `turn_request`, `turn_attempt`, `retry_scheduled/started/exhausted` events | Runs a tool again, appends the user message, or continues after the first stream event |
| Event-stream reconnect | client cursor + `Stream` | Replay of durable events after the last applied cursor | Event row id, log generation, floor/head, per-subscriber overflow | Resubmits a prompt or answers a wait |
| Manual continuation | `POST …/continue` | Nothing automatically; one explicit new turn | `turn.data.origin/continuation`, `session.status` busy/idle provenance | Retries a failed request, answers a question/approval, or resumes a recovered turn |

Timeouts and budgets belong to these owners: the client owns its own transport
timeout (and keyed transport retries), the retry policy owns pre-stream provider
attempts, the event stream owns queue/backpressure, and manual continuation has
no automatic retry. A question or approval is resolved only by its explicit
reply (or an explicit cancellation); a reconnect or continuation never answers
one.

#### Idempotency-Key

Every mutating request may carry `Idempotency-Key`. The key is 1–128 characters
from `A-Z a-z 0-9 . _ : -`. It is scoped to this daemon's database and log
generation. The fingerprint is `sha256:` plus the hex digest of one string:
a JSON array `[method, path, sorted query pairs, normalized If-Match revision]`,
a newline, then the canonical JSON body (`sort_keys`, no extra space). An
`expected_revision` field is covered because it is part of that body. The header
is what the array records; a body-only revision is not also normalized into the
array. Credentials are not included.

| Situation | Result |
| --- | --- |
| New key | Prompt/continue atomically journal acceptance with the turn; other mutations journal intent before running and the returned result afterwards |
| Same key, same fingerprint, after acceptance | The original status and body are replayed with `Idempotent-Replayed: true`; no work runs again |
| Same key, different payload/target | **409** `{"code": "idempotency_key_reused", …}`; nothing changes |
| Concurrent identical requests | They share one acceptance and one result; only one turn/resource is created |
| Key for a target deleted after acceptance | The stored result is replayed before the target is looked up; the target is not recreated |
| Rejected prompt/continue (4xx) | Not journaled; the key may be retried after the conflict clears (for example, prompt while busy) |
| Other keyed mutation returns 4xx | The returned failure is journaled; use a new action/key after correcting the request |
| Crash before an ordinary mutation's response was journaled | **409** `mutation_outcome_unknown`; inspect the target, never blindly repeat the effect |
| Unknown/absent key | Current single-attempt behavior; a lost response is ambiguous |

The deduplication lifetime is **seven days after terminal resolution**
(`NEXUS10_MUTATION_RETENTION_DAYS`). Prompt and continue journal their
acceptance **in the same SQLite transaction as the turn**, so a crash cannot
leave a turn without a replay record or a record without a turn. Unresolved
entries never expire. When a keyed turn finishes (normally or through startup
recovery), its entry becomes resolved and starts the lifetime. After expiry the
key must not be retried automatically. Retained response bodies are bounded at
64 KiB; a larger accepted response replays as a bounded accepted record that
names the operation, target, resource and turn, and says to inspect the
resource. Other mutation helpers commit their changes independently of the response
journal. Their durable intent prevents automatic repetition in that crash window;
startup resolves it to a stable, expiring 409 `mutation_outcome_unknown`. This is
not an exactly-once guarantee for external side effects.

Prompt/continue acceptance responses include `idempotency_key`. A replayed
prompt/continue returns the original `turn_id` even if that turn has since
finished or been interrupted; it never schedules work.

#### Revisions

`Project` and `Session` carry a monotonic `revision`. Reads report it.
`PATCH /api/project/{id}` and `PATCH /api/session/{id}` (and
`POST …/model`, `POST …/agent`) accept `If-Match: <revision>` or
`expected_revision` in the JSON body. A stale value is **409**
`{"code": "revision_conflict", "revision": <current>, "current_revision": <current>, "resource": …}`
before any change. A keyed update is replayed from its journal before the
revision is rechecked, so a retry returns the original accepted result; fetch the resource separately
for its current state. It does not apply the old update again.
Archive/unarchive, directory moves, title/history, agent/tool switches and
model/effort changes increment the session revision. The workspace snapshot and
message history remain the authoritative context.

#### Mutation route matrix

`Keyed` means the route accepts `Idempotency-Key` and replays an accepted
response. `Revision` means it accepts an expected revision. `Crash` is the
durable reconciliation for a lost HTTP response.

| Route | Keyed | Revision | Crash / replay behavior |
| --- | --- | --- | --- |
| `POST /api/project` | yes | — | A replayed request returns the original project; an inactive path is restored in place on the first request; deletion later does not recreate it |
| `PATCH /api/project/{id}` | yes | `If-Match` / `expected_revision` | Replay returns the original project; stale revision 409 |
| `DELETE /api/project/{id}` | yes | — | Replay is 204 even though the project and sessions are gone |
| `POST /api/project/{id}/move` | yes | — | Applied against Core's current order (not a client's list); replay returns the original list; an unknown id is 400 |
| `POST /api/project/{id}/remove` | yes | — | Replay returns the original answer; a project already removed is 404 |
| `POST /api/project/{id}/git/action` | required | — | External effect: a pending outcome after a crash is `mutation_outcome_unknown`, never blindly replayed |
| `POST /api/project/{id}/worktree/integrate` | required | — | External effect on the base checkout; a pending outcome after a crash is `mutation_outcome_unknown`, never blindly replayed |
| `POST /api/session` | yes | — | Replay returns the same session; a child is not created twice |
| `PATCH /api/session/{id}` | yes | `If-Match` / `expected_revision` | Replay before recheck; stale revision 409 |
| `DELETE /api/session/{id}` | yes | — | Replay is 204; tombstones already recorded |
| `POST …/archive`, `…/unarchive` | yes | — | Replay is the original transition; repeating an unchanged state publishes nothing |
| `POST …/model`, `…/agent` | yes | yes | Replay is the original session; the new snapshot/notice is not rebuilt |
| `POST …/workspace-tools` | yes | — | Activation is idempotent; replay returns the activated session |
| `POST …/directory` | yes | — | Replay returns the original applied/pending result and does not move twice |
| `POST /api/project/{id}/files` | yes (journal only) | — | Filesystem mutations are external effects: an interrupted intent returns `mutation_outcome_unknown`; inspect the workspace before retrying |
| `POST …/worktrees` | yes (journal only) | — | SQLite intent/evidence only. Git create/delete is an external effect: a crash leaves a pending intent that becomes **409** `mutation_outcome_unknown` (and expires after the retention lifetime). Inspect the repository; never blindly repeat a failed create/delete |
| `POST …/prompt` | yes | — | Acceptance + turn journal are atomic. A crash before the task starts is recovered as an interrupted turn, and replay returns the original `turn_id` |
| `POST …/continue` | yes | — | Same as prompt; replay returns the original continuation provenance |
| `POST …/interrupt` | yes | — | Replay is 204; it never resumes or answers a wait |
| `POST …/permission/{pid}` | yes | — | A resolved approval replays its 204; distinct contradictory replies still conflict |
| `POST …/question/{qid}` | yes | — | A resolved question replays its 204; a different answer without the same key is 409/404 |
| `DELETE /api/kernel/{id}`, `/api/bash/{id}` | yes | — | A replayed delete is 204; runtime resources are not required to still exist |

Except for atomic prompt/continue acceptance, all keyed routes persist intent
before execution and their response afterwards. The ordinary replay outcomes in
the table require a recorded response; a crash in between produces
`mutation_outcome_unknown`, including for creates, deletes and wait replies.
Git operations are also external effects and cannot be made transactional with
SQLite. An unknown outcome is never rerun blindly. Mutations without a key keep the old single-attempt semantics; clients
must not assume an unkeyed POST is safe to retry.

**Ordering.** Durable acceptance order is the order of the `mutation` rows and
events; a keyed replay never reorders work. Synchronous resource updates
(project/session settings, model/agent switches, tool switches, archive) apply
immediately and serialize in the daemon's event loop; a stale expected revision
is rejected before anything changes. A directory move requested while a call is
running is queued and applied at the next model/tool dispatch boundary (or turn
end), never inside the running call. An interrupt cancels the active turn and
its descendants; it never answers a pending question or approval. A `send`
prompt while busy is **409**. `steer` is inserted after outstanding tool results
and before the next model call; `queue` starts a later turn. See
[Pending inputs](#pending-inputs-steer-and-queue).

#### Bounded provider retries

A provider request is retried within its agent step only when the failure
happens **before any response stream event** and is a transport error, `429`,
`502`, `503`, `504`, `520` or `524`. Authentication, validation, cancellation,
persistence and unknown errors are terminal. An HTTP `Retry-After` is honored
when it fits the remaining budget; otherwise the retry stops and reports it.

Defaults (`NEXUS_RETRY_MAX_ATTEMPTS`, `NEXUS_RETRY_BASE_DELAY`,
`NEXUS_RETRY_MAX_WAIT`, `NEXUS_RETRY_MAX_ELAPSED`): 3 attempts total,
exponential backoff with jitter from 1 s, at most 30 s per wait and 60 s of
retry time per step. Each attempt is recorded in `turn_attempt` and visible as
`retry_scheduled` / `retry_started` / `retry_exhausted` events with the attempt
number, delay, status, provider message and `Retry-After`. For a sub agent (a
session with a parent that is not a fork) a stream that breaks **after output**
may discard that partial response and send the same step again on the same
model, at most twice per step: a transport failure, an incomplete stream, a
provider stream error event without a status, or a status of 500 or more (never
a 4xx, refusal, decoding error or cancellation). The failed attempt is a failed
`turn_attempt` and the event carries `phase: "retry_response"` and
`discarded: true`; the live partial and its checkpoint are cleared before the
wait (2 s, then 10 s, jittered). After such a discard the step never switches
models, and a third broken response fails with the last error. For roots,
forks and other streams, once a stream event arrives failure is terminal; its
partial output stays diagnostic. No retry
ever re-runs a tool, an outer `code` cell, a background command, approval or
question, and a daemon restart never resumes a pending retry. A settings change
waits for the next logical request; `self.request()` is unchanged across a
retry, so a retried attempt cannot silently change contents.

#### Provider rate-limit holds

A root session (`parent_id` null, kind `user`, launched by `user`) whose turn
fails with provider HTTP 429 is held until the limit resets: its timer starts
one resume turn at the due time with the visible notice `[Nexus notice: rate
limit] The provider limit that stopped the last turn should be over. Continue
the task; reports that arrived meanwhile are above.` Sub agent reports that
finish meanwhile are appended as messages in arrival order, before the notice,
and no report starts a turn while held. If that resume turn fails with 429 again
the hold is taken again with the next backoff. Due comes from `Retry-After` when
at least 60 s (plus 30 s), else the latest `resets_at` of a used-up usage window
(`used_percent >= 99`, plus 30 s; the snapshot is refreshed once when older than
5 minutes), else the unknown backoff 2, 5, 10, 20, then 30 minutes by attempts.
A due over 12 h away, or 24 h after the first failure, is `null`: held, but no
automatic resume. A user message clears the hold and appends the held reports
before running the message as one turn; Stop, archive, delete and `/compact`
clear it the same way without starting a turn. Changing the model alone does
nothing. `session.rate_hold` `{held, until, model, reason}` is published on every
change, and session JSON has optional `rate_hold` `{until, model, reason}` only
while held. Children, forks, the Manager, automation runs and scheduled sends
keep their existing behavior.

#### Consistent snapshot

`GET /api/snapshot?session=<id>&message_limit=<1..1000>` returns state at one
watermark:

```jsonc
{
  "watermark": {"generation": "log_…", "head": 4200, "floor": 0, "head_cursor": "log_…:4200"},
  "projects": [Project], "sessions": [raw session rows],  // each also carries `status`, `worker`, `last_user_message_at` and `run_started_at`; Manager rows also carry `general_agent`, `last_user_message` and `ticket: null`
  "running": [turn], "approvals": [pending approval], "questions": [pending question],
  "selected": {"session_id": "ses_…", "messages": [Message], "messages_limit": 200,
               "messages_more": false, "oldest_seq": 1}
}
```

Each session's `status` is `busy` while its own turn or a child turn runs, and
`idle` otherwise, matching the live session status events. `running` lists only
the actual turns, not their idle parents.

The watermark is read in the same SQLite read transaction as the lists and the
bounded selected-session view. Apply events strictly after `head`; do not infer
loss from gaps in a filtered stream. If a cursor returns `history_unavailable`,
`cursor_generation`, `cursor_ahead` or overflow, fetch this snapshot, discard
stale pending waits, and resubscribe after `watermark.head_cursor`. Pending
questions/approvals are current in-memory waits only; the durable cancellation
events from a restart dismiss old waits. If the selected session was deleted
while a client was away, `GET /api/snapshot?session=` is 404; the Python client
retries the snapshot globally and emits `client.resync` with
`data.snapshot.deleted_session`, so the session view can close. A snapshot read
never mutates state, starts a turn or answers a wait.

### Session export

`GET /api/session/{id}/export` returns a read-only export of one session or its
descendants. It is an ordinary authenticated API call: the CLI uses it, and no
client reads SQLite.

| Query | Values | Meaning |
| --- | --- | --- |
| `format` | `markdown`, `json` | Required. |
| `scope` | `session` (default), `tree` | `session` exports the selected session only. `tree` exports the selected session and all of its descendants (never its ancestors or siblings), so exporting a child includes that child's own subtree. |

Responses:

| Format | `content-type` | Filename |
| --- | --- | --- |
| `markdown` | `text/markdown; charset=utf-8` | `nexus-<session id>-<scope>-<UTC timestamp>.md` |
| `json` | `application/json; charset=utf-8` | `nexus-<session id>-<scope>-<UTC timestamp>.json` |

The filename is sent as `content-disposition: attachment; filename="…"`.
`x-nexus-export-format-version` is `1`; `x-nexus-export-boundary` reports
`event:<event id>;seq:<bus seq>` for the read boundary,
`x-nexus-log-generation` names the log those ids belong to, and
`x-nexus-log-floor` is the retention floor at the boundary. A missing or unknown
`format` and an unknown `scope` are 400, an unknown session is 404, and a
missing or wrong token is 401.

Archived sessions export normally and are not unarchived; an archive state is
the same before and after the export. There is no export without a session.

#### Read-only contract and boundary

One export opens its own SQLite connection in read-only mode and reads
everything inside one transaction. Session rows, snapshots, messages and events
therefore come from one coherent database view even while turns keep writing;
the watermark (`boundary.log_generation`, `boundary.event_id`, `boundary.seq`,
per-session counts and the newest `session.updated`) names that view. `event_id`
is the durable boundary (a resume cursor is `<log_generation>:<event_id>`);
`seq` is the publishing daemon's counter and is informational only. The read
transaction is held while
the response streams. Writes after the boundary are not in the export, which is
why a running session's export is labelled durable partial state.

An export never calls a provider, starts or interrupts a turn, activates a tool,
writes a notice or event, reconstructs a missing snapshot, or reads a workspace
file or a credential. A running session exports what is durably stored at the
boundary; it is not interrupted or waited for. The JSON event log excludes live-only deltas. The inspector exposes checkpointed
request partials separately as diagnostic-only output.

The JSON event log is bounded so a huge session cannot hold the read snapshot
open without limit: once an export has emitted 256 MiB of event data, or has held
its snapshot for 300 s, the rest of the event log is omitted. Each session object
carries `events_clipped`, null when nothing was omitted, else `{reason,
events_emitted, events_stored, first_omitted_event_id}`. Messages and snapshots
are never clipped, and the Markdown export contains no event log.

Events are read in pages of 1,000 by event row id until a short page; this is
not the `/event` endpoint's 5,000-event page cap, and there is no `limit` query
parameter. Both formats stream. The export includes every event **retained at
the boundary**; when retention has moved the floor, `boundary.history_truncated`
is true and `boundary.floor` names the expired boundary. `boundary.expired_payloads`
counts wire envelopes whose body expired by payload retention (their ids/types
remain with an explicit expired marker); `boundary.wire_payload_bytes` is the
retained full wire payload size. The Markdown header names both cases. Messages
and snapshots are not affected by either lifetime, and the export never claims
an expired wire payload was present.

Only top-level transport `headers` on `wire_request` and `wire_response` events
are passed through provider header redaction (`authorization`,
`proxy-authorization`, `cookie`, `set-cookie`, `chatgpt-account-id`,
`x-openai-internal-codex-residency`, `x-api-key` become `***`). This applies to
transport metadata only; message text and tool arguments/results are preserved
as stored, with no text-pattern redaction.

#### Markdown

A readable transcript. It starts with the export metadata and a tree outline,
then one section per session, in order: the session's fields (agent, model,
effort, directory, parent/child relationships, archive state, snapshot origin
and instruction-file status), a snapshot note, the stored snapshot's full
system prompt and tool definitions, and the stored messages in order. Snapshot
instructions are labelled as the current stored snapshot, not a reconstruction
of every historical request. Each message shows its role, id and stored sequence; parts are labelled
`Text`, `Reasoning`, `Tool call` and `Tool result`. Reasoning shows the readable
summary; encrypted reasoning is labelled as present but unreadable and says it
is replayed unchanged. Tool arguments and results are fenced; arguments are
pretty-printed only when they are valid JSON (the JSON export keeps the stored
text exactly). A user message that starts with `[Nexus notice:`,
`[Nexus recovery:` or `[Notification:` is labelled a context notice. Child
conversations stay in their own session sections, never inside the parent's
messages.

No additional clipping is applied: existing clip notices are reproduced as
stored. Fences are one backtick longer than any backtick run in the content, so
content containing code fences stays valid. The Markdown export does not include
the wire event log; use JSON for that. An empty session says no messages were
stored. A session without a stored snapshot says so and does not reconstruct
one.

#### JSON (format version 1)

```jsonc
{
  "format": "nexus.session-export",
  "format_version": 1,
  "generated": 1793…, "generated_at": "2026-10-27T12:34:56+00:00",
  "scope": "tree", "root": "ses_…", "session_count": 2,
  "state": {"running": false, "running_sessions": [], "durable_partial": false,
            "note": "…"},                       // running/partial explanation
  "boundary": {"log_generation": "log_…", "event_id": 4200, "seq": 9000, "floor": 0,
               "history_truncated": false, "session_updated": 1793…,
               "counts": {"ses_…": {"messages": 4, "events": 88}}, "note": "…"},
  "sessions": [{
    "session": {"id": "ses_…", "project_id": "prj_…", "directory": "/abs/path",
                "title": "…", "model": null, "permission": "ask", "effort": null,
                "agent": "build", "parent_id": null, "parent_call_id": null,
                "launched_by": "user", "fork": null, "disabled_tools": [], "archived": false,
                "created": 1793…, "updated": 1793…},   // model/effort null = not chosen; fork as in Session
    "tree": {"depth": 0, "in_export": true, "parent_in_export": false,
             "children": ["ses_…"], "children_in_export": ["ses_…"]},
    "snapshot": { …full stored session_snapshot, or null… },
    "snapshot_origin": "created", "snapshot_created": 1793…,
    "snapshot_notice": "Recorded when the session was created…",
    "state": {"running": false, "durable_partial": false},
    "counts": {"messages": 4, "events": 88},
    "messages": [{"id": "msg_…", "session_id": "ses_…", "seq": 1, "created": 1793…,
                  "role": "user", "parts": [{"type": "text", "text": "…",
                                             "origin": null, "raw": null}]}],
    "events": [{"id": 42, "seq": 42, "time": 1793…, "type": "text_delta",
                "session_id": "ses_…", "data": {…}}]
  }]
}
```

Records keep the API shapes: `messages` is the `/message` list (ids, per-session
`seq`, parts with `origin` and `raw`), and `events` is the stored log (durable
event row `id`, publishing daemon's `seq`, time, type, session id, data) in order
and retained at the boundary. `tree.children` lists every direct child;
`children_in_export` lists the ones included by the scope. `snapshot` is the full
stored snapshot or `null`.

The snapshot provenance is labelled, never inferred. `origin: "created"` was
recorded when the session was created: its frozen agent prompt is the starting
one, later explicit changes are recorded forward in the messages, and an agent
switch replaces the snapshot. `origin: "agent-switch"` is the configuration
rebuilt when the agent was switched, and its notice says it is not the session's
original historical prompt. `origin: "reconstructed"` carries the reconstruction
note. A session with no stored snapshot gets `snapshot: null` and a notice that
the original prompt is unknown and was not reconstructed for the export.

CLI:

```sh
nexus session export ID --format markdown --output transcript.md
nexus session export ID --format json --scope tree --output session.json
nexus session export ID --format markdown                 # stdout
nexus session export ID --format json --scope tree -o -  # stdout ('-' too)
```

Omitting `--output` (or `-`) writes to stdout. An existing file is refused
unless `--force` is passed. The CLI downloads through the API to a temporary
`.part` file in the destination directory and publishes it only after the whole
response succeeded (exclusive hard link, or atomic replacement with `--force`); a failed download removes the temporary file and leaves an
earlier destination untouched. See [daemon.md](daemon.md#session-export).

`GET /api/session/{id}/event` reads one session's stored log by durable row id
(`?after=<event id>`); global events are not part of a session's log.

`GET /api/session/{id}/export` adds `x-nexus-log-generation` next to the boundary
headers, and the JSON `boundary` carries `log_generation` beside `event_id` and
`seq` (see [Session export](#session-export)).

## Event stream

`GET /api/event` is `text/event-stream`. The first frame is `server.connected`;
it has no `id:` line:

```
event: server.connected
data: {"version": "0.10.0.dev0", "generation": "log_1a2b3c4d5e6f7a8b", "head": 4200,
       "head_cursor": "log_1a2b3c4d5e6f7a8b:4200", "resumed_from": null,
       "session": null, "floor": 0, "stream_id": "stream_…"}
```

Every later frame is normally one durable log row, and the SSE `id:` line is its
cursor. Two kinds of frame break that shape: `bus.overflow` is stream control,
and live-only events (today: `recorder.segment`, `wake.listener`, `wake.detected`,
`voice.playback`) have `id: null` and no `id:`
line, so they are never replayed. Both are described below.

A durable event looks like this:

```
id: log_1a2b3c4d5e6f7a8b:4201
event: text_delta
data: {"id": 4201, "cursor": "log_1a2b3c4d5e6f7a8b:4201", "seq": 77, "time": 1793…,
       "type": "text_delta", "session_id": "ses_…", "data": {"type": "text_delta", "text": "Hel"}}
```

| Field | Meaning |
| --- | --- |
| `id` | The durable row id in this database's event log. Stable across daemon restarts. `null` for a live-only event, which has no `id:` line and is not replayed. |
| `cursor` | `<log generation>:<event id>`. Ordering is ascending event id. |
| `generation` | Identifies this database's log. In `/api/info` as `log.generation`. A new or replaced database has a new generation; a copied database keeps the same one. |
| `seq` | The publishing daemon's own counter. It restarts at 1 on every daemon start. **Not** a cursor; after a replayed range it can jump backwards. |
| `head`, `head_cursor`, `floor` | The durable head and retention floor at the moment of the request (`/api/info` reports the same). |
| `stream_id` | This one event-stream subscriber's identity for ephemeral state. It is not durable and changes on every connection; see [Client views](#client-views-ephemeral). |

`generation`, `head`, `head_cursor`, `floor` and `stream_id` are stream/info
metadata, not fields of every event; each durable event carries `id`, `cursor`, `seq`,
`time`, `type`, `session_id`, `data` and `payload_state`. For a stored/replayed
`wire_request`, `wire_response` or `wire_event`, `payload_state` is `full` or
`expired`. An expired payload keeps its id/type/cursor and has an explicit
marker in `data`: `{"$nexus_payload": "expired", "state": "expired",
"event_type": …, "original_bytes": …, "expired_at": …, "reason": …, "note": …,
"resync": "/api/snapshot"}`. It is never an empty event and does not move the
floor. Live SSE delivery always carries the full payload when it is first
published; payload expiry affects subsequent replay/storage reads.

Events are committed before subscribers receive them; a storage failure raises
instead of publishing an event that could not be replayed. A session event whose
session row is already gone is not published (the deletion tombstone covers it).

STT download progress is a global `voice.progress` event. Its `data` contains
`model: "stt"`, `state` (`downloading`, `ready` or `error`), `bytes_done`,
`bytes_total` and `error`; progress measures growth in the pinned HF cache blobs.

### Resume, replay and cursors

Pass the cursor of the last event applied as `?cursor=<generation>:<id>`, or as
the `Last-Event-ID` header (a browser `EventSource` sends it automatically after
the `id:` lines above). If both are present the **query parameter wins**. The
stream resumes strictly after that id.

The cursor is validated before the stream opens:

| Situation | Status | `code` |
| --- | --- | --- |
| Malformed cursor text | 400 | `invalid_cursor` |
| Cursor from another log generation | 409 | `cursor_generation` |
| Cursor ahead of the log head | 409 | `cursor_ahead` |
| Cursor older than the retained floor | 410 | `history_unavailable` |
| `?session=` names an unknown session | 404 | — |

Those responses are ordinary JSON (not a stream) and carry an actionable resync:

```json
{"error": "…", "code": "cursor_generation", "resync": true,
 "generation": "log_…", "head": 4200, "head_cursor": "log_…:4200",
 "floor": 0, "floor_cursor": "log_…:0"}
```

Reload state from `GET /api/snapshot` (or `GET /api/project` and
`GET /api/session`), then resume from `head_cursor`; omitting the cursor means
"start live at the boundary". A cursor error is never silently turned into
"start now".

Prefix retention removes only a contiguous prefix of the log and moves `floor`
to the last removed event id. A cursor **at** the floor can resume (the next
event is `floor + 1`); a cursor below it gets 410 `history_unavailable` with the
current head and floor. The durable head high-water mark survives even when
every retained row was removed, so ids are never reused. Independently, heavy
wire payload bodies may expire without moving the floor; the event stays at its
id with `payload_state: "expired"` and the explicit marker above. A session's
messages, snapshots, turn/request/tool records and `session_usage` stay
independent of both diagnostic lifetimes.

The replay-to-live boundary is atomic. The server registers the live
subscription, reads the durable head as the same step, and then pages the stored
log up to that head (500 rows per page). Events published during catch-up are
already queued for the live phase; events at or below the head are skipped on the
live side. So a publication during replay is delivered exactly once, at the
handoff, in order. No `limit` is applied to catch-up: the whole history from the
cursor is streamed.

`bus.overflow` is stream control, not a log event: it has no `id:` line and is
not stored.

```
event: bus.overflow
data: {"type": "bus.overflow", "time": …, "session_id": null, "id": null,
       "data": {"dropped_after": 4210, "generation": "log_…", "head": 4300}}
```

A subscriber more than 10 000 events behind is cut off after this frame.
`dropped_after` is the last live event enqueued for that subscriber (not
necessarily the last one the client applied); reconnect from your own last
applied cursor, or resync.

### Filtering and gaps

With `?session=`, only events of that session, its descendants, and global events
(`session_id: null`) are sent. Ids are global, so a filtered stream naturally
skips unrelated numbers: **a gap alone is not evidence of loss**. Only
`bus.overflow`, a cursor/resync response, or a subscriber ending without either
means continuity was broken.

Membership is maintained from the log itself. A `session.created` replayed or
received during the stream adds a descendant whose `parent_id` is already in the
tree; a `session.deleted` tombstone removes that session and its cached
descendants. Filtering therefore never depends on a relationship that a deletion
removed. Deleting the selected session leaves the stream open for global events;
a client should reload that tree when it sees the tombstone.

Global events are stored with `session_id: null`: `project.created`,
`project.updated`, `project.deleted`, and the minimal `session.deleted`
tombstone (`{"id": "ses_…"}`) so a reconnect cannot miss them for lack of a
session row. Deleting a session still deletes its messages, events and
snapshots; the tombstone contains only the id needed for synchronization.
Deleting a project publishes one tombstone per deleted session, then
`project.deleted`. Removing one (`remove`) publishes the same tombstones, since the sessions leave every list,
then `project.deleted` with `removed: true`.

### Project rail: order, status and removal

`Project` carries two rail fields, both stored in Core so every client and the overview agree:

- `position` (integer): the user's saved display order among visible projects, `0` first. New projects append;
  databases from before this field start in creation order. `POST /api/project/{id}/move` renumbers all visible
  projects atomically and publishes `project.reordered`; `/api/snapshot` and `GET /api/project` list projects
  in this order. Clients show one uppercase letter per project (the first alphanumeric character of its name, `?`
  when there is none); projects whose letters collide are told apart by colour assigned in this display order.
- `status`: `current` (normal, in the rail), `passive` (in the rail, dimmed) or `inactive` (not in the rail, listed
  by the API and restored by setting `current`, or by posting its path to `POST /api/project`). The names were
  confirmed by the user (2026-11-06); they live in one constant per codebase. Changing status is `PATCH` and bumps
  `revision`. An explicit `POST /api/project` on an inactive project's path restores it to `current` in place: its
  id, position and sessions stay, `revision` is bumped and `project.updated` is published. A `current` or `passive`
  project is returned unchanged, so repeating the POST after the restore changes nothing. Incidental directory
  lookups (`GET /api/session?directory=`, `GET /api/agent?directory=`) never restore one.

Older Cores omit both fields; clients then fall back to creation order and `current`.

| Type | Data |
| --- | --- |
| `config.changed` | `{revision}`: global, stored; clients reload `/api/config` |
| `pwa.changed` | the `pwa` service row `{id, label, state, url, error, note}`: global, live only; clients update the Settings status line and the phone-app toggle |
| `agents.changed` | `{}`: an agent file was added, removed or edited; global, live only; clients reload `/api/agent` |
| `extensions.changed` | `{}`: a user tool file changed; global, live only; reload `/api/extension` |
| `skills.changed` | `{}`: a skill file changed; global, live only; reload `/api/skill` |
| `mcp.changed` | `{}`: the MCP servers or the two `[mcp]` settings in `config.toml` changed; running sessions keep theirs; global, live only |
| `mcp.connected` / `mcp.disconnected` / `mcp.failed` / `mcp.tools_changed` | `{server, …}`: an MCP server's connection changed; global, live only ([mcp.md](mcp.md)) |
| `mcp.login` | `{server, status: pending\|signed_in\|failed\|signed_out, message?, verification_uri?}` (project scope adds `project_id`, `scope`): an MCP OAuth sign-in's link and end; global, live only, no token ([mcp.md](mcp.md#remote-servers-and-oauth)) |
| `extension.failed` | `{path, error}`: a user tool file is invalid; global, live only |
| `wake.listener` | `{holder_client_id, since}`: the current wake listener holder (`null`, `since: null` when none; `since` is the holder's acquisition time) on acquire, takeover, release or expiry; global, live only |
| `wake.detected` | `{client_id, phrase, score, at}`: a wake detection accepted from the current listener holder (`client_id` is the holder's label); global, live only |
| `voice.playback` | `{playing, client_ids}`: whether any client is playing Nexus speech and the sorted playing client labels; global, live only, on change or stream detach |
| `project.created` / `project.updated` | `Project`; global, stored |
| `project.reordered` | `{order: [id, …]}`: all visible projects in their new saved order; global, stored |
| `project.deleted` | `{id}`, plus `removed: true` when the project was unregistered with `remove` (its sessions are kept); global, stored |
| `session.created` / `session.updated` | `Session`, stored in that session's log; `session.updated` is also published for a session and each ancestor when its tree's `running_shells` changes |
| `session.snapshot` | a snapshot summary, emitted once when an old session is lazily reconstructed |
| `session.deleted` | `{id}`: a global tombstone stored without the session's history |
| `session.archived` / `session.unarchived` | `{root, sessions: [ids], archived, revisions: {id: revision}}`: one transition for a whole tree, stored in the root's event log; it bumps each session's revision, and `revisions` carries the new values |
| `session.rate_hold` | `{held, until, model, reason}`: a root session's provider rate-limit hold was taken (`held: true`, `until` the due epoch or `null`), changed or released (`held: false`, `until: null`), stored in that session's log |
| `session.seen` | `{session, root}`, live only (never stored): a client showed the session, so every client drops its unread mark for it and its root |
| `session.attention` | `{id, attention}`: a root's [attention](#attention) changed (`null` when nothing is needed) |
| `ticket.updated` | `{ids}`: a ticket file changed (Core or a hand edit), was deleted, or its linked current session's state changed; global, live only |
| `session.status` | `{status: "busy" or "idle", turn_id?, origin?: "prompt" or "continuation", continuation?, reconciled?, turn_finished?}` before and after each turn and when child activity changes the parent's status. A parent remains busy while a child runs; `turn_finished: true` marks its own turn ending while its status remains busy. A recovered turn's idle also carries `reason` and `turn_id` |
| `message.added` | `Message`, once it is saved |
| `permission.asked` | pending approval |
| `permission.replied` | `{id, session_id?, allow, outcome: "allowed" or "denied" or "cancelled", reason?, scope?: "session", grant?, note?}`; a cancellation has `allow: false` ([Approvals](#approvals-k7)) |
| `permission.grants_cleared` | `{session_id}` |
| `artifact.added` | `{id, mime, name, bytes, source}` ([Artifacts](#artifacts-k8)) |
| `files.changed` | Global workspace invalidation: `{project_id, workspace, path?, paths?, revision?, source: "editor"/"user"/"disk", omitted?, polling?}`. Never carries a `session_id` |
| `files.watch` | Global `{project_id, workspace, source: "disk", status: "polling", poll_seconds: 3}` when native watching falls back |
| `git.changed` | Global `{project_id, workspace, source}` Git view invalidation; never session context |
| `question.asked` | pending question request (`id`, `session_id`, `call_id`, `questions`, `created`) |
| `question.replied` | `{id, session_id, call_id, outcome: "answered" or "cancelled", answers, reason?}` |
| `turn.recovered` | a turn a daemon restart interrupted: its outcome, restored messages, tool classifications, cancelled waits and lost runtime state (see [Crash recovery](#crash-recovery)) |
| `retry_scheduled` / `retry_started` / `retry_exhausted` | one provider retry transition: `{attempt, next_attempt?, attempt_id, delay?, reason, status?, retry_after?, max_attempts, phase, discarded?}`; `phase` is `retry`, `waiting_network` (the connection is down: unbounded waits, same model, no fallback; clients show "Waiting for network · retrying in Ns") or `retry_response` (a sub agent discarded a broken partial response: `discarded: true`, same model, 2 s then 10 s) |
| `model_fallback` | a child or the Manager switched after a pre-response failure: `{previous, model, reason}`; a context message also announces the switch |
| `log.retention` | a global retention pass: `{at, elapsed_ms, events: {removed, floor, head, protected, pinned, batches, retained_bytes, over_budget}, wire: {expired, expired_bytes, wire_bytes, over_budget, blocked}, migration, turn_links, scheduled, turns, mutations, storage, blockers, worked, settings}` |
| `session.notified` | `{from, text, notice}`: a `wait: false` child finished, and its answer goes to this (parent) session. `notice` is the structured subagent metadata clients also receive on the stored message |
| `session.workspace_tools` | `{active, entry, tools}`: the on-demand workspace controls were activated |
| `browser.failed` / `browser.tools_changed` | `{server, error}` / `{server, added, removed}`: a session's browser-use process failed or changed its tool list ([tools.md](tools.md#browser-tools)) |
| `browser.open` | `{tab, browser, session}`: a page was shown (`show_browser()`) or fronted; a registered Rune app opens and focuses a Browser tab for it. An app that is not registered ignores it |
| `session.worker` | an external worker child's `worker` object, each time its CLI starts or ends a turn ([external-workers.md](external-workers.md)); `session.updated` follows with the same object on the session |
| `session.escalated` | `{needed, why, parent_id}`: a child reported it is blocked (its parent's report carries it) |
| `session.message_tool` | Historical `{active, tools}` event: older Core versions exposed `message_session` on first delegation. New sessions declare it in their starting tool roster. |
| `session.directory_changed` | `{from, to, branch, repository, worktree, source, project_id, frozen_directory, instructions}` |
| `worktree.listed` | `{repository, main, session_directory, worktrees: [...]}` |
| `worktree.created` / `worktree.deleted` | `{path, branch, head, repository, main, session_directory}` |
| `disk.space` | Global event (no `session_id`): `{state: "warning" or "critical" or "ok", previous_state: "ok" or "warning" or "critical" or null, free_bytes, path, warning_bytes, critical_bytes, volumes: [{name, path, free_bytes, total_bytes}], message, checked_at, build_folders?: [{path, bytes}]}`. Published once when free space falls below 10 GB (warning) or 2 GB (critical) and once when it recovers (hysteresis above the warning threshold, no repeats); `build_folders` is present in the warning/critical event |
| `session.error` | `{kind: "provider" or "auth" or "request" or "interrupted" or "disk_full", message, status?, body?}`. `disk_full` means a storage write failed for lack of space; `message` is plain text saying the turn can be continued once space is free |
| `bus.overflow` | `{dropped_after, generation, head}`: stream control, never stored; resume from your cursor or resync |
| `oneshot` | `{kind: "handoff" or "title", request, text, usage, model?}`: a tool-free request and reply, stored, never model context. Historical `btw` events remain readable |
| `btw.started` | On the parent: `{session, request_id, question, inherited}` correlates a modal with its hidden child, without adding a message |
| `btw.budget` | On the child: `{calls}` includes outer and nested code calls, up to 10, emitted after each counted attempt. The 11th is not executed |
| `session.handoff_started` | `{session_id, handoff_id, reason, started_at}` on the session whose summary is being written. Until `session.handoff`, `session.handoff_stopped` or `session.handoff_failed`, session JSON has `handing_off: true`; while running it also has `handoff: {id, reason, status, started_at}` and every turn start, prompt, queue or second handoff is refused with 409 |
| `session.handoff` / `session.handoff_failed` | `{from, to, reason, usage, handoff_id}` on the old session, or `{session_id, reason, error, handoff_id}` in the old session or (when the new session's first turn was refused) the new session |
| `session.handoff_stopping` | `{handoff_id}` on the old session when a user-started handoff's stop begins; session JSON `handoff.status` is `stopping` and the provider request is cancelled |
| `session.handoff_stopped` | `{handoff_id, started_at, stopped_at}` on the old session once a stopped handoff settles: no continuation session exists and the old session is unchanged. Also published by startup recovery for a user-started run a restart interrupted |
| `session.handoff_removed` | `{handoff_id}` on the old session when a stopped handoff is removed from `stopped_handoffs` |
| loop and stream events | from [stream-events.md](stream-events.md): `wire_request`, `wire_response`, `wire_event`, `text_delta`, `reasoning_delta`, `tool_call_started`, `tool_args_delta`, `part_done`, `usage`, `done`, `step_start`, `tool_start`, `tool_end`, `turn_end`, `hook_fired` |

`wire_request` carries the exact request body and headers, with credentials
redacted. `wire_event` carries every provider SSE event as received. Nothing the
model sees is hidden from clients.

### Client views (ephemeral)

Each `GET /api/event` connection is one subscriber with its own `stream_id`
from `server.connected`. A client reports what it is showing with
`POST /api/client/view`:

```json
{"stream_id": "stream_…", "client_id": "nsh-ios-…", "project": "prj_…",
 "session": "ses_…", "panel": "files"}
```

`client_id` is a stable label only. The identity is `stream_id`: two windows or
two reconnects can share a client id and still keep separate views, and a report
for a closed stream never attaches to another one. The daemon keys the view by
the stream and drops it when that stream closes, whether the client disconnects,
the response is cancelled, or the daemon stops. A reconnect gets a new
`stream_id`; report again after its `server.connected` frame. The daemon sends
the stream id only on that stream's `server.connected` frame. Treat it as a
capability: do not log it, put it in a URL, or share it with another client.

Ids only: `project`, `session` and `panel` are short opaque identifiers (1–128
printable ASCII characters, no spaces), with `null` or `""` meaning none. A
`session` implies its project, so `project` may be omitted. An unknown project
or session is 404; a session that does not belong to the named project is 400.
A stream id that is not currently connected is 409 `stream_closed`; changing
`client_id` on an existing stream is 409 `client_mismatch`, so a client opens a
new stream instead. 200 returns the stored view (`client_id`, `project`,
`session`, `panel`, `updated`), including the project filled from a session;
the response does not echo the stream id.

There is deliberately no read route. Listing views would disclose every live
`stream_id` and `client_id` to any caller, including on a daemon bound without
a token, and a disclosed stream id is enough to overwrite that view. The
registry stays inside the daemon, where the Manager reads the call holder's
view in-process ([The Manager](#the-manager)); there is no global "current"
view, so the holder is whichever client started the call. Nothing is stored in SQLite, published as an event, or kept
across a restart.

A view is a UI hint, not authority: it is never an approval, a claim on a
session, or a navigation request. Screen contents, scroll position and drafts
are not accepted. The daemon still validates the referenced ids, and a Manager
must treat the rest as untrusted labels.

### Recorder

The standalone recorder captures microphone audio as checksummed PCM16 (mono,
16 kHz) outside the workspace and the session log. There is one active capture
per Core. These routes are under the daemon's usual authentication: the bearer
token when one is configured, and the trusted-network policy when the daemon is
bound without one.

> **Security: no-token LAN bind.** With the default all-interfaces bind and no
> token, anyone on that network can list, download and delete recordings and
> read their transcripts — as they can already read sessions and files.
> Recordings are raw voice and transcripts are its text, so bind
> loopback or configure a token if the network is not trusted. The recorder has
> no second login and no per-recording authorization beyond the lease and
> recovery capabilities below.

`{id}` is 32 lowercase hex characters. Tokens travel only in headers, never in a
path or query string. `client_id` is a self-reported consistency label (the same
one reported at `POST /api/client/view`), not authentication; a different client
cannot take over a capture without both the lease token and its bound
`stream_id`. The `stream_id` is a per-connection capability from that stream's
own `server.connected` frame.

| Method and path | Request | Success |
| --- | --- | --- |
| `POST /api/recordings` | JSON `{mode?: "create" \| "resume", stream_id, client_id, title?}`, a required `Idempotency-Key` (`[A-Za-z0-9._:-]{1,128}`) and `X-Recorder-Recovery` (43–512 printable ASCII characters) | `201` new; `200` create replay or resume. The public state plus `lease_token`/`lease` while the lease is active, `recovery_token: null`, `recovery: "client"`, `free_seconds`, `idempotent`, `replay_state`, `recoverable` and `tokens_reissued`. `no-store` |
| `GET /api/recordings` | `?limit=1..50` (default 50) | `{recordings: [public state…]}`, newest first |
| `GET /api/recordings/{id}` | – | the authoritative public state: `durable_offset`, `durable_bytes`, `chunks`, `holes`, `complete`, `missing_samples`, `event_revision`, `active`, `stream_detached`, `lease_expires_in`, `transcription_state`, `transcription`, `transcription_progress`, `transcript_revision` |
| `PATCH /api/recordings/{id}` | JSON `{title: string}`; trimmed, 1–200 characters | `200` public state, in any capture state; `400` invalid title; `404` unknown. Publishes a state event and prevents later automatic titling from replacing the title |
| `GET /api/recordings/{id}/peaks` | `?buckets=N` (default 400, clamped to 16–4000) | `200 {recording_id, sample_rate, samples, buckets}` for the verified durable contiguous prefix, including during capture; `404` unknown. Each bucket is the maximum absolute PCM16 amplitude divided by 32768, rounded to three decimals. Returns `min(N, samples)` buckets (empty for no samples); audio beyond a hole is not covered |
| `DELETE /api/recordings/{id}` | – | `204` for a stopped/interrupted recording; `404` unknown; `409 recording_active` while capturing; `409 recording_export_active` while a WAV or transcript export is reading it |
| `PUT /api/recordings/{id}/chunks/{seq}` | body `application/octet-stream`, 1–64 000 bytes of even-length PCM16; headers `X-Recorder-Lease`, `X-Recorder-Stream`, `X-Sample-Start`, `X-Content-SHA256` | `200 {recording, chunk}`. An identical retry is also `200` |
| `POST /api/recordings/{id}/heartbeat` | JSON `{stream_id}` and `X-Recorder-Lease` | `200` public state. Nominal interval 5 s; expiry 20 s |
| `POST /api/recordings/{id}/rebind` | JSON `{stream_id, client_id}` and `X-Recorder-Lease` | `200` public state for the same lease on a new event stream |
| `POST /api/recordings/{id}/stop` | JSON `{stream_id?, final_sample_count?}` and `X-Recorder-Lease` | `200` public state; idempotent |
| `POST /api/recordings/{id}/recover` | JSON `{client_id, final_sample_count?, stream_id?}` and `X-Recorder-Recovery` | `200` public state; seals an interrupted capture's final offset |
| `PUT /api/recordings/{id}/recover/chunks/{seq}` | as a chunk `PUT`, with `X-Recorder-Recovery` and `X-Recorder-Client` | `200 {recording, chunk}`; bounded by the sealed final offset |
| `GET /api/recordings/{id}/audio.wav` | – | stopped recordings only: the hash-verified contiguous prefix as a WAV attachment |
| `GET /api/recordings/{id}/transcript` | `?after=-1&limit=1..200` (default 50) | one bounded page: `{segments, next_after, live, transcript_revision, state, complete}` |
| `GET /api/recordings/{id}/transcript.txt`, `/transcript.json` | – | streamed durable transcript export; allowed during capture with a `complete:false` marker |
| `POST /api/recordings/{id}/transcript/retry` | JSON `{scope?: "failed" \| "all" \| [segment ids]}` | `202 {accepted, scope}`; only after capture has ended |

The recovery capability is generated by the client and persisted by it before
the create call; Core only stores its SHA-256 hash in the recording metadata and
lease sidecar. Core never generates, returns or logs it, so `recovery_token` is
always `null` and `recovery` is `"client"` in responses. Missing or malformed
`X-Recorder-Recovery` is `400 recovery_required`.

`mode` defaults to `"create"`. `"resume"` is a lookup only and can never create:
an unknown key is `404 create_not_found`, and the key is withdrawn so a create
already in flight for it fails with `409 create_withdrawn` rather than producing
a second recording. Withdrawals last for the Core process lifetime. If the bounded
guard fills, new creates and unknown-key lookups fail closed with `503 create_guard_full`
until Core restarts; clients must retain their pending intent on 503 and never reuse a
key after 404. In trusted-network mode, any network peer can fill this guard and deny
new recorder starts. A create or resume must prove the same recovery
capability, client label and title as the original; a mismatch is
`409 idempotency_conflict`.

The lease token appears in a response only while its lease is still active, and
only to a caller that proved the same recovery capability. A replay after the
lease ended returns `lease_token: null` with `tokens_reissued: false`;
recovery then uses the capability the client already holds with
`POST /api/recordings/{id}/recover`. The daemon does **not** write create to the
generic mutation journal, so no lease or recovery material is stored in the
SQLite mutation table.

A create whose microphone never opened, or that never received audio, is kept
as an empty recording and remains in the recent list until explicitly deleted.
Stopping it with `final_sample_count: 0` seals a complete, valid empty WAV.

Chunk errors are `409 chunk_conflict` (same sequence, different hash),
`409 noncontiguous` (carries `durable_offset`), `409 recording_sealed`,
`409 stream_detached` and `409 lease_expired`; `403 invalid_lease`/`not_owner`;
`400` for an odd length, bad header or bad sequence; `413` for an oversized body.
A chunk `PUT` is rejected by Content-Length before its body is read and again by
a 64 000-byte streaming cap, so a lying Content-Length cannot buffer more.
At most four chunk uploads (body read through commit) are in flight at once; a
fifth gets `503 recorder_backpressure` with `Retry-After: 1`. Heartbeat, stop and
read requests do not take that budget.

`stream_detached` or `lease_expired` from a heartbeat or chunk is the same
signal as the event below: the owner must stop its microphone. A lost stream can
`rebind` with the still-valid lease; after expiry only recovery remains.

**WAV downloads are stopped-only.** A WAV request while a lease is active is
`409 recording_active`, and an interrupted capture that recovery has not sealed
is `409 recording_not_stopped`; there is no partial/live snapshot in this
version. Call `recover` (with the recovery token) to seal an interrupted
capture's final offset, then download it. The prefix is verified before the
first audio byte, so a damaged chunk is `409 recording_corrupt` before a `200`
body starts. Response headers include
`content-disposition: attachment; filename="recording-<id8>.wav"`,
`x-content-type-options: nosniff`, `x-recording-complete`, `x-recording-holes`,
`x-recording-samples`, `cache-control: no-store` and
`content-encoding: identity` (PCM is never gzipped). Holes beyond the contiguous
prefix are reported in the state, not filled with silence.

A WAV response pins the recording until the stream completes, errors or the
client disconnects; `DELETE` during that window is `409 recording_export_active`.
WAV downloads and transcript exports share the same pin and a budget of four
concurrent exports per recording. A WAV that exceeds the budget gets
`503 recording_export_busy` with `Retry-After: 1`; a transcript export gets
`503 transcript_export_busy`.

The public state's transcription fields are read-only in this API.
`transcription_state` is one of `preparing`, `live`, `catching_up`, `failed`,
`complete` or `unavailable`; `transcription` is
`{state, progress}`; and `transcription_progress` holds bounded non-negative
counters — `processed_through`, `lag_samples`, `preview_through`,
`pending_finals`, `failed`, `transcript_revision` — plus an optional short
`reason`. `transcript_revision` mirrors `transcription_progress.transcript_revision`
and is `null` when none has been reported. No recorder route sets transcription
state or progress; transcript text is available only through the transcript
read and export routes below.

Recorder events are global (`session_id: null`) and therefore reach every
event stream, including a session-filtered one:

- `recorder.state` (durable, coalesced to at most 2/s). `data` carries `id`,
  `generation`, `revision`, `capture_state`, `transcription_state`,
  `transcription` (`{state, progress}`), `transcription_progress`,
  `transcript_revision`, `active`, `durable_offset`, `durable_bytes`, `chunks`,
  `final_sample_count`, `complete`, `holes` (count), `lag_seconds` and, for a
  transition, `reason` (`created`, `stopped`, `lease_expired`, `rebound`,
  `recovered`, …). `lag_seconds` is currently always `null`; clients derive
  lag from `transcription_progress.lag_samples`.
- `recorder.deleted` (durable): `{id, generation}`.
- `recorder.segment` (**live-only**, `id: null`): `data` carries the recording
  `id`, `generation`, an integer `segment_id` (0–2 147 483 647), `revision`,
  `start`, `end`, `status` (`provisional`, `final`, `error` or `skipped`) and
  `text`. Every revision is live-only and never replayed. This is deliberate: the event contains
  transcript text, so persisting it would leave the text in the durable event
  log after the recording — and the user's audio — was deleted. A client applies
  increasing `(segment_id, revision)` per recording and ignores revisions it has
  already seen.

Delivery of durable events is **at least once**, not exactly once. Deduplicate
`recorder.state` by `(id, generation, revision)` (keep the greatest revision per
id) and `recorder.deleted` by `(id, generation)`. A crash can republish the same
event. Recovered state after a lost stream or cursor: subscribe, then read
`GET /api/recordings` (and `GET /api/recordings/{id}`) and apply only events with
`revision > snapshot.event_revision`; the snapshot is authoritative at read
time. Live-only segments have no replay path: a disconnected or restarted
client misses those events, and nothing is stored to catch it up.

**Durability limitation.** The store state is authoritative, but an individual
`recorder.state` announcement is not fully transactional: if both the service's
sidecar outbox write and the bus publish fail, that event can be lost across a
restart (startup reconciliation still announces the recovered state). The
deletion tombstone is stricter — `delete` refuses with `503 delete_not_durable`
if it cannot be written. The recorder does not add a store-backed transactional outbox for state announcements.

#### Transcript

Transcription runs independently of capture. Chunks are acknowledged before any
inference, and the durable transcript lives at
`recordings/<id>/transcript/log.jsonl` inside the recording directory. It is
removed with the recording; transcript text is never written to the shared
event log. `recorder.segment` events are the live notification, not the durable
store.

The daemon may resume an incomplete transcript in the background at startup,
one recording at a time. It never downloads a model: if the model is not cached
(or the runtime is missing), the transcript state becomes `unavailable` and
audio capture, WAV export and deletion continue normally.

`GET /api/recordings/{id}/transcript` returns one bounded page:

```json
{"segments": [{"segment_id": 0, "revision": 3, "start": 0, "end": 9600,
               "status": "final", "text": "…", "join": "none", "uncertain_join": false}],
 "next_after": 0,
 "live": {"provisional": null},
 "transcript_revision": 4,
 "state": "complete",
 "complete": true}
```

- `after` is the last segment id already applied (`-1` to start) and `limit` is
  `1..200`. `segments` carries the latest **durable** revision per segment. A
  segment that has a durable range but no revision has
  `{segment_id, status: "pending", start, end}`. `next_after` is the cursor for
  the next page (a follow-up page may be empty).
- `live` carries at most one `provisional` tail from the live scheduler view;
  it is not durable and is replaced by the paged snapshot after a reconnect.
  `live.provisional` is `null` when there is none.
- `state` is `preparing`, `live`, `catching_up`, `failed`, `complete` or
  `unavailable`. `complete` is true only when the transcription state is
  `complete` and capture has ended; it is false while capturing, while work is
  pending or unavailable, and after a terminal transcription error.
- `transcript_revision` counts accepted durable transcript records and does not
  include the live provisional tail. `segments` and the revision are read from
  the durable log, so they survive a daemon restart.
- All transcript responses are `cache-control: no-store`.

`GET …/transcript.txt` streams the same durable text in segment order with a
single space between non-empty, non-skipped segments.
`GET …/transcript.json` streams `{"segments": [<durable documents>],
"complete": <bool>}`. Both set `X-Recorder-Transcript-Complete: true|false`, are
downloads, and are allowed while capture is active with `complete: false`; they
do not include the live provisional tail. Exports read bounded pages rather
than materialising the whole transcript.

A transcript export pins the recording like a WAV download until the response
completes, errors or the client disconnects; `DELETE` during that window is
`409 recording_export_active`. Retry deletion after the export ends. WAV and
transcript exports share the four-export pin budget; a transcript export that
exceeds it gets `503 transcript_export_busy` with `Retry-After: 1`. The pin is
loop-local and does not hold the recorder service lock; it prevents deletion
only, so live transcription may still append later pages.

A later page can meet transient recorder admission backpressure after the
response has started. The export waits for up to about ten seconds per page with
bounded backoff (never a busy spin) and retries the page; the pin stays held, and
a client disconnect during the wait cancels the wait and releases it. If
backpressure lasts longer, or transcript/disk I/O fails after the `200` has
started, the HTTP stream is aborted rather than turning into a clean error
response: a started stream cannot send a JSON error or rewrite its completion
header. Reconnect and request the transcript again; the durable log is still
authoritative.

`POST …/transcript/retry` retries after capture has ended. `scope` defaults to
`"failed"`, can be `"all"`, or a list of at most 100 segment ids. `202` returns
`{accepted, scope}`; a new revision is created and earlier text is never
rewritten. Refusals are `409 retry_while_active`, `retry_in_progress`,
`not_ready`, `transcript_corrupt` or `not_found`. Retry never downloads a
model; a missing or uncached model leaves the transcript `unavailable` rather
than fetching it.

The transcription state in `recorder.state` and the public recording state is
the client's signal to fetch this endpoint. A reconnect treats the paged
transcript as authoritative and discards `live.provisional`; the live segment
events have no replay path.

Recorder audio and transcripts are personal data. Core stores them only under
its configured Nexus home (`recordings/<id>/`); it never inserts them into a
session, model prompt or Manager context, and transcript text never enters the
shared durable event log. Nothing is uploaded anywhere beyond the configured
Core — when that Core is remote, the audio is saved there, not on the client.
Deleting a recording removes its stored audio and transcript together; a WAV or
transcript copy already downloaded is outside Nexus's control.

### Wake word and speech playback

Core coordinates the TUI/Rune desktop offline wake word without audio leaving the client. The
client integration lands separately; this section is the Core contract. State is in memory only
and does not survive a daemon restart.

**Listener lease.** One client holds the wake listener at a time. `POST /api/wake/listener`
`{client_id, stream_id}` acquires it and returns `{token, lease_seconds, heartbeat_seconds}`
(20 s lease, nominal 5 s heartbeat). The latest acquire wins: it takes the lease from any current
holder (a client calls it when it gains focus with listening enabled). The request is bound to a
connected event stream reported at `POST /api/client/view`; a closed, unbound or different-client
stream is 409 (`stream_closed`, `stream_unbound`, `client_mismatch`). The token is a bearer
capability: Core stores only its SHA-256 hash and never publishes it in a GET or event.

`POST /api/wake/listener/heartbeat {token}` renews the lease (`200` public state); a wrong or
expired token is `409 not_holder`, and a detached stream is `409 stream_detached` until the client
acquires again. `POST /api/wake/listener/release {token}` releases it (`204`, idempotent; a stale
token never releases a different holder). Expiry releases the lease; a stream detach starts the
recorder's 20 s rebind grace, after which the lease expires if the client has not acquired it on a
new stream. `GET /api/wake/listener` returns the public state `{holder_client_id, since}`
(`since` is the holder's acquisition time, or `null` when nobody holds it). New clients learn the
current state from this GET.

Every change (acquire, takeover, release, expiry) publishes the global live-only
`wake.listener` `{holder_client_id, since}`. A client that is no longer the holder stops
listening and shows that listening is active elsewhere.

**Detection.** `POST /api/wake {token, phrase, score, at}` accepts only the current holder's
token: `phrase` is `nexus` or `hey_nexus`, `score` is a finite number 0–1 and `at` is the
client's timestamp (string or number). It returns `202 {accepted: true}` and publishes the global
live-only `wake.detected` `{client_id, phrase, score, at}`, where `client_id` is the holder's
label. A non-holder or expired token is `409 not_holder`; a malformed body is `400`. Core logs
only phrase, score and timing, never audio or the token.

**Acknowledgement.** `POST /api/wake/acknowledge` speaks a short local reply after a detection.
The JSON body may be `{}`; when it includes `token`, the same holder validation as detection
applies (`409 not_holder` for a non-holder, expired or stale token; `400` for a malformed
token). Core picks a random phrase from `[wake] acknowledgements`, avoiding the previous one
when the list has more than one entry, and returns `200 audio/wav` (mono PCM16; the header sizes
are `0xFFFFFFFF`) streamed exactly like `/api/voice/speak`, with the chosen phrase in the
`X-Nexus-Ack-Text` response header. An empty list or unavailable TTS returns `204` with no body.
The reply is a local UI sound: it adds nothing to the Manager or model context, the timeline or
the event log. While any wake listener lease is held Core keeps the speech worker and model warm
(a discarded tiny synth loads the model when the lease is acquired and the 10-minute idle unload
is suspended); on the last release or expiry the idle timer resumes.

**Speech playback.** A client reports when it starts or stops playing Nexus speech:
`POST /api/voice/playback {client_id, stream_id, playing}` returns the global state
`{playing, client_ids}` (`playing` is true if any client is playing, `client_ids` is the sorted
list of playing client labels) and publishes the global live-only `voice.playback` with the same
shape on change. The request uses the same connected-stream binding and validation as the
listener. `GET /api/voice/playback` returns the current state for newly connected clients. A
stream's playing state is cleared when that stream detaches or expires, publishing
`voice.playback` if the aggregate changed. Wake clients use it to pause listening while Nexus
speaks; Core does not otherwise act on the flag.

### The Manager

Full description: [manager.md](manager.md). General is the fixed first entry on Rune's project rail (also opened by the Manager dropdown's **View all
sessions**), not a project or a directory. `GET /api/session?kind=manager` lists Manager episodes (`kind: "manager"`, `project_id: null`); the
default session list remains user sessions. `kind=manager` cannot be combined with `project` or `directory`.
Snapshots include the same Manager episodes with a null `project_id`, and their events and messages appear in
normal streams and timeline endpoints. `session.created` identifies the episode as `kind: "manager"`. Manager
control events are durable global events (`session_id: null`) and episode events carry the episode session id.

**Audio is optional.** `audio: false` on start only requires the Manager model consent. It does not open a microphone or GPT-Live; `/live/start` retains its separate Live consent check.

**The call.** `POST /api/manager/start` with the `stream_id` from `server.connected` makes that client the *holder*
and returns a random, non-secret `call_id`. Every `manager.*` event carries `call_id`; a client ignores events for a
call it does not hold, and `stream_id` never appears in an event or a response. Only the holder's `stream_id` is
accepted by `stop`, `say`, `cancel`, `activity`, `card/dismiss` and `navigate/result`; any other value is `403
{"error", "code": "not_holder"}` with no identifier echoed. Starting from another client moves the call (new
`call_id`); the previous holder sees a `manager.state` with a different `call_id` and shows "Moved to <holder>". The
call ends when the holder's event stream closes. `409 manager_disabled` when `[manager] enabled` is false.

`GET /api/manager/context` is the palette's read-only formatted debug view. It needs no call or holder and returns the same text
for both clients: `document` has the exact voice assistant instructions text of the current or last call (soul and
memory included), the Manager's own `<soul>` and `<manager_memory>` blocks, the episodes (current and earlier), the
recap the current episode started with, each turn's `<nexus_state>` block (snapshot or delta, with the user view
when sent), and the recent log of messages, reasoning summaries, tool calls and results. It is bounded and says what it cut: the last 40 log entries
and last 12 state blocks are shown, entries are cut at 1200 characters, and `clipped` carries
`{entries, log, states}`. The full raw log stays in the inspector. This is not a Manager timeline or chat view.

`GET /api/manager` also carries `call.live`, or `null` when GPT-Live is not running: `{style, peer,
client_attached, pending, counts}`. `style` is the wire route (`codex`), `peer` the WebRTC connection state,
`client_attached` whether an audio socket is open, `pending` the delegations waiting for a Manager answer, and
`counts` the call's counters (`audio.from_client`, `audio.to_client`, `event.<EventName>` and
`unknown.<wire type>`) so a silent call can be diagnosed without logs.

**Events** (`data` shown):

Only Nex publishes `manager.*` events. The other General agents (Annie, Knuth and user-defined agents) publish no
`manager.*` event at all; their ordinary session events remain session-scoped, and every agent publishes
`general.agent` and `general.agents` (below).

| Event | Data |
| --- | --- |
| `general.agent` | global, durable: `{id, running, session_id}` for one General agent. Published when a turn starts (`running: true`) and ends (`running: false`), and when the agent's conversation changes (its current conversation is created or rolled over). `running` is whether a turn is running for that agent; `session_id` is its current conversation or `null` |
| `general.agents` | global, durable: `{}`. Published when General agents are added, changed or removed on disk (including a broken or cleared copy). Clients reload `GET /api/general/agents` |
| `manager.session` | `{session}` current Manager session metadata after episode creation/rollover; no call id because debug navigation also works without a call. Clients reload canonical context only while explicitly viewing the debug session. |
| `manager.preview` | `{call_id, preview: {source, lines: string[0..3], clipped, text, details_clipped, tool: {name, arguments, clipped, status: "running" or "done" or "failed"} or null}}`. Bounded, redacted current model details: `text` retains up to 12,000 trailing characters (`details_clipped` announces omission), and tool `arguments` are formatted JSON up to 4,096 characters with a `clipped` flag. The legacy three-line excerpt remains. Text updates at most once per 150 ms, tool transitions and final excerpts immediately. Also restored as `call.preview` in status and `preview` in the start response. |
| `manager.state` | `{call_id, active, phase: "idle" or "thinking" or "replying", holder, mode, working, error: {code, message, fix} or null}`. `working` is true while any Manager turn or delegated voice work is in flight, independent of voice speaking. `active: false` ends the call. `error.code` is `model_unavailable`, `model_failed` or `manager_error`; it stays until a turn succeeds |
| `manager.caption` | `{call_id, turn_id, role: "user" or "manager", text, final}` for text not otherwise spoken: the user's typed line (sent when `say` is accepted, `source: "typed"` only) and errors (`role: "manager"`) |
| `manager.speech` | `{call_id, turn_id, seq, text, urgent, proactive?}`: one sentence of the Manager's reply, `seq` counting from 0 within the turn, `urgent` true only for an unprompted line slipped into a reply, `proactive: true` only on an unprompted line (absent otherwise). A text-only client shows it at once; a speaking client fetches and plays it in order |
| `manager.card` | `{call_id, card: Card or null}`: the stage changed. Every card carries a stable `id`, `kind` and `type`. `null` closes it (navigation confirmed, `clear_stage`, a dismiss, a choice picked) |
| `manager.navigate` | `{call_id, request_id, project?, session?, panel?, back?}`: move the holder's view and answer with `POST /api/manager/navigate/result`. Sent only for a turn with the user's words, and only to the call (the holder checks `call_id`). With `back: true` the other fields are the view Core resolved from its back stack; a client may use its own history instead |
| `manager.acted` | session-scoped (in the target session's stream): `{tool, origin: "manager", ok, heard, result}` for every act the Manager attempted on that session |
| `open_url` | global, live-only; data `{url}`. Open the validated public HTTP(S) URL in the system default browser. |
| `start_recording` | global, live-only; data `{}`. The client ends any active Manager voice call first, then starts its standalone recorder. |

**Cards.** Every card has `{id, kind, type, focused, title?}` (`kind` equals `type`: the card kind) plus:

```jsonc
{"type": "board", "project": "nexus", "columns": {"needs_you": [Row], "running": [Row], "finished": [Row]},
 "more": {"needs_you": 0, "running": 3, "finished": 0}}      // project is optional; 4 rows per column
{"type": "sessions", "rows": [Row], "more": 0}                // 8 rows
{"type": "approval", "session_id": "...", "handle": "auth-refactor", "approval_id": "...", "summary": "run: alembic upgrade head",
 "detail": "exact command or arguments", "clipped": false}
{"type": "question", "session_id": "...", "handle": "...", "question": "...", "options": ["..."]}
{"type": "diagram", "source": "flowchart TD ...", "clipped": false}
{"type": "excerpt", "handle": "...", "session_id": "...", "markdown": "...", "clipped": false}
{"type": "note", "markdown": "...", "clipped": false}
{"type": "markdown", "markdown": "...", "clipped": false}     // title required; 8000 chars
{"type": "diff", "handle": "...", "session_id": "...", "path": "...", "diff": "--- a/x\n+++ b/x\n...", "clipped": false}
// diff: handle/session_id/path appear only when fetched from a session; a Manager-written diff has none; 12000 chars
{"type": "choices", "prompt": "...", "options": ["...", "..."]}  // 2 to 6 labels
// Row: {n, session_id, handle, title, project, state, why?}; n numbers across the whole card (1, 2, 3 ...)
```

`state` is one of `needs_approval`, `needs_answer`, `blocked`, `failed`, `working`, `archived`, `finished_unread`
(an unseen result, [Attention](#attention)), `idle`. Clients draw title and state from their own
store when they have the session. `focused` is true for every card a tool call produces; the unfocused proactive
cards of M4 will set it false. A card that picks a row opens that session through the client's normal navigation.

**Privacy notice.** `GET /api/manager` also returns `consent: {provider, version, required, accepted_at, notice}`
for the provider of `[manager] model`, and `fallback.consent` in the same shape for the fallback. The Manager reads
any session, so session text reaches that provider; the user acknowledges it once per provider and again when
`version` changes. While `required` is true for the model, `POST /api/manager/start` and `/say` answer `409 {"code":
"consent_required", "consent": {...}}`; missing fallback consent only skips the fallback (`fallback.usable: false`
with `reason`) and never blocks a call or turn. A client shows `notice` and acknowledges with `POST
/api/manager/consent {accept: true, version, provider?}` (a wrong `version` is 400; `accept: false` revokes): omit
`provider` for `[manager] model`, name its provider or the fallback's provider, or send `"codex"` for GPT-Live; the
response is the new `consent` object. The offline `mock` provider needs none (`required: false`, empty `notice`).

**Speech.** `POST /api/voice/speak` has two forms. `{session_id}` is unchanged. `{stream_id, text}` speaks one Manager
sentence: the `stream_id` must be the call holder's (`403 not_holder` otherwise, also when `stream_id` is missing),
`text` is non-empty and at most 1200 characters after masking (`422 speech_text_too_long`), secrets are masked first
(`[redacted]`), and the response is a streamed WAV like the session form. If the previous sentence is still
playing the request waits (up to 10 s) rather than answering `409 speech_busy`, so a client may ask for the next
sentence early; sentences are spoken in the order requested. `POST /api/manager/cancel` also stops the sentence being
synthesised and adds `speech_stopped` to its response. The thinking cue needs nothing from Core: a client plays it
after about a second of `manager.state.phase == "thinking"`.

**Unprompted lines.** Attention ([manager.md](manager.md#attention-unprompted-lines)) emits `manager.speech` with
`proactive: true`, a `turn_id` of the form `mp_<hex>` (never one a client sent), `seq` from 0 within the line, and
`urgent: true` when it was slipped in between two sentences of a reply. A client shows it as the caption alone, with
no header indicator and no scrim, unless the user had called the Manager. The only card it may raise is an `approval` or `question`
card with `focused: false`; it never sends `manager.navigate`.

**Navigation.** After `manager.navigate` the client performs the move as if the user clicked, then sends
`navigate/result` with `ok` (and a short `reason` when it cannot: the file panel on iOS, a deleted session) and
reports its new view with `POST /api/client/view`. Core waits 5 s for the result; without it the Manager tells the
user it could not confirm the move.

**Origin.** A message the Manager sent into a session has `"origin": "manager"` ([manager.md](manager.md#origin--manager)).
`permission.replied` and `question.replied` made by the Manager carry `origin: "manager"` and `heard`.

**Hidden sessions.** `/api/session`, `/api/project`, `/api/snapshot` and `/api/search` never list a Manager
episode or its project. The snapshot's raw `sessions` rows now include `kind` (`"user"`), `topic` (a one-sentence
description once written, else `null`) and `topic_seq`.

Channel chats (`kind: "chat"`) are hidden from the default `kind=user` session list, the project rail and the
snapshot's `sessions` list. They belong to a hidden `Channels` project under the Nexus home and one is created per
WhatsApp chat. `GET /api/session?kind=chat` lists them; `GET /api/session/{id}`, `/message`, `/event`, `/snapshot` and
`/export` read them. The Manager's (Nex's) `find_sessions`, `read_session` and `search_conversations` never find or
read them; Knuth reads them with his `whatsapp_chats` and `read_whatsapp` toolbox tools, and every Manager act on a
chat session is refused (see [channels.md](channels.md)).

### Channel chats

Full description: [channels.md](channels.md). `POST /api/channel/message` stores every WhatsApp group or approved
direct message as a fenced `user` message (`origin: "whatsapp"`) and can answer the user or an approved sender with
one sequential turn per chat (at most 30 answers per chat per local day); `GET /api/channel/message` waits for one
message's status and `GET /api/channel/chats` lists the chats with their current session and today's answer count.
`GET /api/channel/outbox` and `POST /api/channel/outbox/{id}` are the bridge's outgoing-message queue and report.
Messages arriving while a turn runs are stored after it in arrival order. A chat session has only `web_search` and
`web_fetch`, freezes its prompt from `channel_prompt.txt` with Knuth's character body and the safety sentence,
cannot be prompted from a client or changed by a client, and rolls over to a continuation session after more than
400 messages or about 60,000 tokens.

## Performance

(The Rust Core's report is the same with three differences: routes are named by their path pattern, `loop` measures how late
its scheduler wakes a sleeping task, and a stall has no `stacks` or `holders`. A request's `cpu` covers the thread it
finished on.)

Core times every API request in its route wrapper (`nexus/perf.py`) and answers
with `server-timing: app;dur=<ms>, cpu;dur=<ms>`: `app` is the handler's wall
time (auth, the idempotency lock, the handler and JSON encoding), `cpu` the CPU
the event-loop thread used while it was open. A request may carry
`x-nexus-trace: <id>` (up to 64 characters); Core echoes it and keeps it with
the timing. Requests at least `NEXUS_PERF_SLOW_MS` (default 250) are logged to
`logs/daemon.log` as `slow request …`. The daemon configures one logging format with a timestamp
(`%(asctime)s %(levelname)s %(name)s: %(message)s`), so its log lines start with the local date and time.

The sessions list reads each stored snapshot's `version` (not its text) and re-parses only snapshots whose version
changed (`Store.snapshots_shared`). `/session/{id}/children` stays per-session: a few children cost ~0.4 ms, the
batched path's full link scan ~2.3 ms. Response bodies of 128 KiB and more are gzipped off the loop by Starlette;
smaller ones take <0.6 ms inline.

A watcher wakes every 100 ms and records how late it woke. Lateness of 100 ms or
more is a stall: something ran on the event loop without yielding (SQLite work
that has not moved to the store's threads yet runs synchronously in the handler), and the
stall lists the requests that were open. Stalls are logged as `event loop
stalled …`. While the loop is stuck for 200 ms or more, a sampler thread reads the loop thread's Python stack
every 100 ms (up to 5 per stall) and the stall keeps them as `stacks` (`nexus/<file>:<line> <function>`, Nexus
frames plus the innermost one), so a stall with no request in flight still names the code that held the loop;
the log line and `nexus perf` show them. If another thread holds the store's write lock at that moment (the loop
is waiting for it), the stall also keeps `holders: [{lock, thread, stack}]`, the holder thread's name and stack,
so a lock wait names what it waited for. The hot read routes run on reader threads ([Storage threading](daemon.md#storage-threading-nexusstoreiopy-plan-50-phase-1a)), so a slow query holds only its own request.

The first request of each turn is timed from the start of `_begin_turn` until `begin_request` (the first
`turn_request`) completes. Its phases, with a monotonic clock, are `scheduling` (task scheduling delay from
`_begin_turn` to `_run` starting), `agent_build`, `hooks`, `prompt_persist`, `image_lookup`, `refresh`,
`writer_wait` (waiting for the writer thread) and `begin_request` (executing the request write), with the
non-negative remainder `other = max(0, total - sum(phases))`. Each phase is reported as measured, rounded to
0.1 ms, without adjusting one to make the sum fit. A total of 500 ms or more logs one
`slow turn start <turn id> <total> ms: …` line and keeps
the newest 200 as `slow_turn_starts: [{at, turn_id, total_ms, phases}]`; faster turns record nothing. Only the
turn id and timings are kept, never message text, paths, headers or other values.

`GET /api/debug/perf` returns, since the daemon started: `{since, pid, slow_ms,
turn_start_slow_ms, cpu_percent, loop: {ticks, max_late_ms, late: {100ms, 250ms, 1s}, tasks},
routes: [{route, count, errors, mean_ms, p50_ms, p95_ms, max_ms, mean_bytes}],
slow: [{at, route, status, ms, cpu_ms, bytes, trace}], stalls: [{at, late_ms,
inflight: [{route, open_ms, trace}], stacks?: [[frame]]}],
slow_turn_starts: [{at, turn_id, total_ms, phases}], inflight}`. Routes are named
`<METHOD> <handler>` (`GET turns`); percentiles cover the last 512 requests of a
route; `slow`, `stalls` and `slow_turn_starts` keep the newest 200. Only route names, sizes and
timings and code locations are kept, never bodies, query strings, headers or values.

The TUI sends a trace id (`tui-<pid>-<n>`) with every request and appends JSON
lines to `logs/tui-perf.jsonl` (restarted past 4 MB, one `.1` kept): each request
of 50 ms or more (`kind: request`, with `ms`, Core's `core_ms`, and
`outside_core_ms`, the time queued in Core's loop, on the wire or reading the
body), and every session-history load (`kind: history`, one `/open` request: `phases.open_ms`
and `phases.requests`; before API 1.6 `first_ms` and `older_pages`/`older_ms`).

JSON bodies and SSE frames encode with orjson (`nexus/jsonenc.py`): compact UTF-8, key order kept, non-ASCII
written raw (SSE `data:` lines no longer escape to `\uXXXX` or use `", "` separators), NaN and infinities become
`null`, `1e16` is written `1e16`, and integers beyond 64 bits or lone surrogates fall back to the stdlib encoder.
All decode to the same values in serde_json, `JSON.parse` and Python. Large bodies (`/context`, `/snapshot`, the
inspector, message pages, file reads) encode in a thread (`ajson`), so the loop regains the GIL every few ms.

`nexus perf` prints both side by side (`--json` for the raw data). Read it as:
a high `core_ms` with high `cpu_ms` is Python work in that handler; a high
`core_ms` with low CPU is waiting (disk, a lock); a low `core_ms` with a high
`outside_core_ms` is a request queued behind a stall; a history load dominated
by `older_ms` is the client's sequential paging (gone with `/open`). To see inside a slow handler,
profile the daemon with `py-spy record --pid <pid>`.

## Crash recovery

If the daemon crashes or is restarted while turns are running, the next startup
reconciles them before it accepts a request ([daemon.md](daemon.md#crash-recovery)).
Clients do not call a recovery endpoint; they resync and see the outcome in the
durable log:

- `session.status` `{"status": "idle", "reason": "the daemon restarted while the turn was running", "turn_id": "trn_…"}`
  for each recovered session.
- Ordinary `message.added` events for a restored assistant message (a response
  that had completed), for the one tool message closing its calls, and for the
  new `[Nexus recovery: interrupted turn]` user notice. The notice is new
  context; earlier messages are unchanged.
- `question.replied` with `outcome: "cancelled"` and `permission.replied` with
  `outcome: "cancelled"` for every wait the restart lost. The old ids cannot
  resume the turn: a question reply gets 409, an approval 404.
- One `turn.recovered` per turn with `{turn_id, session_id, outcome,
  reason, legacy, origin, continuation, request, assistant_message, tool_message,
  tools, waits, losses, partial_output, notice}`. `outcome` is `interrupted`, or
  `completed` when the turn's `ended` record proved the loop finished before the crash
  (then `notice` is null). `legacy` is true for a pre-execution-record session.
  `origin` is `prompt` or `continuation` when recorded (null for an older turn),
  and `continuation` is the predecessor link a continuation crashed with.
  `partial_output` is `{"diagnostic_only": true, "counts": …, "parts": …,
  "tool_calls": …}` for an interrupted stream, or null. `tools[].outcome`
  is `restored`, `not_run`, `approval_pending`,
  `approval_denied`, `approval_cancelled`, `question_answered`,
  `question_cancelled`, `unknown`,
  `unknown_code` or `legacy_unknown`; `losses` reports `{kernels, bash_jobs}`.
- One `turn.summary` per closed turn, after `turn.recovered`, equal to its
  `GET /api/session/{id}/turn` entry.

Partial provider output (deltas and completed parts of an interrupted stream)
stays in the event log but is **not** inserted into the conversation, because
an interrupted response cannot be replayed without pretending it completed.
A restored response comes from parts that were durable before the crash. A
completed tool result is preserved and inserted; a started call with no result
is labelled unknown and is never re-run. A session saved by an older version
with a trailing tool call and no execution records gets a legacy
`[Nexus recovery: legacy interrupted turn]` notice and unknown results; it is
never claimed to have not run. Recovery itself is repeatable: a crash
during recovery does not duplicate a result, notice, cancellation or
`turn.recovered` event.

## A turn, end to end

1. Subscribe: `GET /api/event?session=ses_…` (with `?cursor=` / `Last-Event-ID`
   when reconnecting) and wait for `server.connected`.
2. `POST /api/session/ses_…/prompt {"text": "…"}` → 202. To resume the stored
   context without a new user message, `POST …/continue` instead and follow the
   same events; a continuation has no user `message.added` before `step_start`.
3. Events: `session.status busy` → `message.added` (user) → `step_start` →
   `wire_request` → `wire_event`… with `text_delta`/`tool_call_started`… →
   `part_done`… → `usage` → `done` → `message.added` (assistant) → `tool_start`
   → (`permission.asked` → client replies) → `tool_end` → `message.added`
   (tool) → `step_start` … → `turn_end` → `turn.summary` → `session.status idle`.
4. `POST …/interrupt` at any point cancels. A tool call left without a result
   gets an error result ("interrupted while running" or "before it ran"), so the
   next request stays valid. A pending question is closed with
   `question.replied`/`outcome: "cancelled"`; its answer can no longer arrive.

```sh
TOKEN=$(jq -r .token ~/.nexus/daemon.json)
curl -N "http://127.0.0.1:4747/api/event?token=$TOKEN"           # watch everything
curl -H "authorization: Bearer $TOKEN" -X POST -d '{"path":"."}' http://127.0.0.1:4747/api/project
```

### Automations

Scheduled, condition-gated agent runs ([automations.md](automations.md)). An automation id is `<project id>:<name>` or
`global:<name>`.

| Route | Body | Returns |
| --- | --- | --- |
| `GET /api/automation?project=<id>` | — | `{automations: [...]}`: every automation and broken file; with `project`, that project's plus the global ones whose `directory` is the project |
| `GET /api/automation/{id}` | — | the summary plus `content` (the file) and `firings` (newest 50) |
| `POST /api/automation` | `{scope: "project" \| "global", project?, name, content}` | `201` with the detail; `400` for a file that does not parse, `409` when it exists |
| `PUT /api/automation/{id}` | `{content}` | the detail; the schedule starts again from now |
| `DELETE /api/automation/{id}` | — | `{deleted}`; the file, its state, firings and seen keys go, its run sessions stay |
| `POST /api/automation/{id}/pause`, `/resume` | — | the detail; `resume` refuses a broken file |
| `POST /api/automation/{id}/run` | — | the finished firing (`409` while one is checking) |

A summary is `{id, name, scope, project_id, path, directory, description, schedule, agent, general_agent, model,
run_in, enabled, condition: {kind, summary, mcp} | null, repeat, batch, limits, paused, active, next_due, running,
error, last}`, where `last` is the newest firing's `{id, status, reason, started, finished, sessions, trigger}`. A
broken file has `id`, `name`, `scope`, `project_id`, `path` and `error`. A firing is `{id, automation_id, scheduled,
trigger: "schedule" | "manual", started, finished, status: "checking" | "started" | "skipped" | "error", reason,
data, sessions}`; `data` holds the condition result, counts, keys, any plain-words `check` / `grouping` record
(`{model, input, answer, usage}`) and, for a General-agent routine, `routine: {outcome: "told" |
"nothing_to_tell" | "could_not_check", text}`. A General-agent routine is a global file with `general_agent` instead
of `agent` and `directory`; a firing more than three hours late is `skipped` with `reason: "more than 3 hours late"`.

Events (no session): `automation.updated {ids}` when the files or a pause changed, `automation.fired {id, firing_id,
status, reason, sessions}` when a firing ends, `automation.run_stopped {id, session, firing_id, reason}` when a run hit
a limit, and `automation.notified {id, name, firing_id, session, source, level, title, message, created}` when a run's
`notify` call, a General-agent routine's `tell_user`, or, with `notify: failures`, Nexus tells the user something ([automations.md](automations.md#notifications)). A project run session's JSON has `launched_by: "automation"` and `automation: {id, name, firing_id, stopped}` (`null`
for other sessions); a General-agent routine run is a `kind: "manager"` session owned by its `general_agent`, omitted
from that agent's episodes, with `automation: {id, name, firing_id, limits, notify}` and `last_user_message: null`.
Its first message has `origin: "automation"`.

### Tickets

Tickets are Markdown files in `~/.nexus/tickets/` (`$NEXUS10_HOME`), not in a project; [tickets.md](tickets.md) describes
the file, ids, pictures and limits. A ticket id is `<KEY>-<n>` (`GEN-<n>` without a project).

| Route | Body | Returns |
| --- | --- | --- |
| `GET /api/ticket?project=<id>\|global` | — | `{tickets: [summary]}`; without `project`, every ticket; `project=global` only tickets without a project |
| `POST /api/ticket` | `{title, goal?, project?, done_when?, agent?, model?, effort?, run_in?}` | `201` with the detail; `400` for a limit or invalid field |
| `GET /api/ticket/{id}` | — | the detail; a broken file carries `error` |
| `PATCH /api/ticket/{id}` | any of `title, goal, now, done_when: [{text, done}], status, project, agent, model, effort, run_in, archived: true\|false, before\|after: "<id>"`; `revision?` | the detail; `409` when `revision` is stale; `400` for a limit or a broken file. `archived: true` puts the ticket away whatever its status (`409` while its current session is busy); `before` and `after` place a To do ticket next to another one |
| `POST /api/ticket/{id}/undo` | `{revision}`: the revision the change returned | the detail, as before the last `PATCH`; `409` once anything else changed the ticket, or after Core restarted |
| `DELETE /api/ticket/{id}` | — | `{deleted}`; sessions and worktrees stay; `409` while its current session is busy |
| `POST /api/ticket/{id}/comment` | `{text}` | the detail; the log gets a `user` entry |
| `POST /api/ticket/{id}/start` | `{agent?, model?, effort?, run_in?, directory?, text?}` | `{ticket, session, created}`; sends to the idle current session or creates a new one; `409` while its current session is busy; a global ticket that was never started needs `directory` for a new session, otherwise the latest earlier session's project and directory are used |
| `POST /api/ticket/{id}/answer` | `{option?, text?}` (option from 1) | `{ticket, session, created}`; clears Needs you and continues, queues while busy, or creates a new session when archived; `409` without a pending question or while the question lives in the session (`answer it in its session`) |
| `GET /api/ticket/{id}/file/{name}` | — | the picture in `tickets/files/<ID>/`; only a plain file name inside that folder is served |

A summary is `{id, title, project_id, project_name, status, needs_you, now, checks: {done, total}, session: {id, title,
busy, archived} | null, worktree, branch, plan, agent, model, effort, run_in, created, updated, done_at, about, archived, position, revision, error}`.
`about` is the goal's first paragraph, cut to 400 characters. `archived` is when the user put the ticket away, or `null`;
`position` is its place in To do from 0, or `null` elsewhere.
`needs_you` is `{kind, question, options, recommended, images, asked}` or `null`; `kind` is `decision`, `review`,
`blocked`, or the derived `session` while the current session waits on a question or approval. A broken file is listed
with its `id`, `error`, project from its readable `project:` line or its file-name key through `index.json` (`null`
only for `GEN` or an unknown key), and its title and status from before it broke (else its id and `todo`); it is
included in `?project=<id>` for that project.

The detail adds `goal`, `done_when: [{text, done}]`, `decisions: [{date, text}]`, `log: [{time, by, text, images}]`
(oldest first), `sessions: [{id, title, busy, archived, created}]`, `path` and `other` (unknown sections as Markdown).
`start` and `answer` return the ticket detail, its current session summary and whether a new session was created.
Limits are refused with a message naming the limit. Order within a column: In progress has Needs you first (longest
waiting on top), then busy, then latest update; To do is by `position` (tickets the user never
placed first, newest on top); Done is latest first.

Event (no session): `ticket.updated {ids}` after any change, including a hand edit, a deletion and a change of the
linked current session's state. After a turn it is published only once the turn is over and the session is idle.

### Scheduled sends

One user message saved for a future time, sent to a **new** session ([scheduled-sends.md](scheduled-sends.md)).

| Route | Body | Returns |
| --- | --- | --- |
| `POST /api/scheduled-sends` | `{project? or directory?, agent?, model?, effort?, worktree?, text, deliver_at}` | `201 {scheduled_send}`; `deliver_at` is RFC3339 with any offset and stored as UTC |
| `GET /api/scheduled-sends` | — | `{scheduled_sends: [...]}`: pending sends sorted by `deliver_at`; `?all=1` also adds finished ones from the last 7 days |
| `DELETE /api/scheduled-sends/{id}` | — | `{scheduled_send}` cancelled; `404` unknown, `409` not pending |
| `POST /api/scheduled-sends/{id}/send-now` | — | `{scheduled_send}` fired now; `404` unknown, `409` not pending |

A record is `{id, project, directory, agent, model, effort, worktree, text, deliver_at, created_at, state, session_id,
sent_at, late, error}`. `state` is `pending`, `sent`, `cancelled` or `failed`; dates are RFC3339 UTC. `late` is true when
the send went out more than 60 seconds after `deliver_at`. `400` covers empty text, an unparseable or timezone-less
`deliver_at`, a delivery more than 60 seconds in the past, an unknown project, an unknown or disallowed agent, and a
model whose provider is not known. A failure while creating the session or prompting is recorded as `failed` with
`error`. The session's first message has `origin: "scheduled"` (clients label it `via Scheduled`) and the session has
`launched_by: "scheduled"`. The global event `scheduled_send.updated {scheduled_send}` is published on create, cancel,
sent and failed.

## Not yet

Automatic continuation after a crash is not performed: recovery closes the
turn, and manual continuation is an explicit request. External Git effects are
not transactional; an ambiguous worktree operation must be inspected rather
than repeated. Worktree merge, integration and branch cleanup do not exist.
A session's directory can move anywhere the user can reach; it is not confined
to its project.

Provider sign-in, project files and diffs, and steer/queue are implemented
(the tables above). Retention, idempotent mutation keys, bounded provider
retries, the consistent snapshot and client reconnect/resync are implemented too
([Mutations, retries, continuation and reconnect](#mutations-retries-continuation-and-reconnect)).

## Switches, files and jobs

Kernel execution and metadata limits: [tools.md](tools.md#code). `code.call` and
`code.cell` are stored session events; `kernel.deleted` announces kernel removal.

Question requests are in memory like approvals, but their durable
`question.asked` records let startup recovery close a lost wait with an explicit
`question.replied`/`outcome: "cancelled"`. A turn does not survive a crash
itself; recovery marks it interrupted and never resumes it (Step 11). Their
schema, limits and cancellation behavior are in
[tools.md](tools.md#ask).

Background bash jobs: `bash.started` and `bash.finished` are stored session
events (the finish event carries a clipped output tail). A finish also adds a
notice to the starting session's context. Jobs are killed when their session or
project is deleted, and on daemon shutdown. Limits and lifecycle:
[tools.md](tools.md#background-bash-jobs).

`disabled_tools` on session create or patch is a list of task/control tool names.
Unknown names return 400 with the known names. An empty list re-enables all
agent-granted tools. `tools` reports what the next turn offers after agent
restrictions and switches. Children inherit switches when the field is omitted;
an explicit list on user-created children overrides that inherited setting.

A session freezes its agent file, rendered prompt, tool definitions and
`AGENTS.md` at creation ([agents.md](agents.md#session-snapshots)). Agent-file
and `AGENTS.md` edits therefore affect new sessions only.
`GET /api/session/{id}/context`, `GET /api/session/{id}/snapshot` and the actual
outgoing request all use the stored snapshot; they agree on `model`,
`instructions` and `tools` at any point where the message history is unchanged. A tool switch changes later request schemas
and appends a `[Nexus notice: tool availability changed]` user message; the
frozen system prompt is not rewritten. An agent switch rebuilds the snapshot
from the current files and appends `[Nexus notice: agent changed]`. An already-running call keeps its configuration; explicit changes apply to
subsequent model/tool calls, including within the same turn.

`disabled_tools` accepts task tools, `session`, `message_session`, the workspace
control names and the two browser tool names. New sessions offer
`change_session_directory` and `worktree` directly. Older snapshots retain their
frozen entry point and can activate the controls without rewriting the prompt.
A pending directory move is visible in `directory_change`.

A session created before snapshots existed returns `snapshot.origin:
"reconstructed"` after its first use and carries a visible snapshot note. It is
not presented as the exact historical prompt; the reconstruction is stored once
and stays stable. It also starts with `workspace: {entry: false, active: false}`;
activate it explicitly if needed.

### Project files and Git

`GET /api/project/{id}/worktrees` lists the worktrees of the project's own
checkout (`repository`, `main`, `worktrees[]`, `project_directory`) when there
is no session to ask. It is the same shape as the session endpoint and returns
400 outside Git.

`GET /api/project/{id}/files?path=&session=` lists one directory level under
the project directory or the named session's directory. Entries report name,
kind, byte size, modification time, Git status and ignored status. Symlinks are
listed as links and are not followed when opening files or directories. `GET /api/project/{id}/file?path=&session=` returns UTF-8 text,
a SHA-256 content revision and a MIME-based language hint. Reads reject binary
or non-UTF-8 data and files over 1 MiB with 415 `not_text`; the JSON body also
reports `mime` (the guessed type, or null), `size` in bytes and `reason`
(`binary` or `too_large`). `GET /api/project/{id}/file/raw?path=&session=`
serves the same confined file as raw bytes, streaming it rather than reading it
into memory: the content type comes from the path (falling back to
`application/octet-stream`), with `content-disposition: inline`, `nosniff`,
`sandbox`, `no-cache`, `etag` and `last-modified`. It accepts one HTTP `Range`
(`206` with `content-range`; an unsatisfiable range is `416`) and always sends
`accept-ranges: bytes`. Paths are relative to the selected root; the session
must belong to the project. Writes are `PUT /api/project/{id}/file` and publish `files.changed` ([File writes](#file-writes-k10)).

`POST /api/project/{id}/files/exists` reports in one request whether workspace
paths exist, so clients only turn inline-code paths into links when the target
does. The JSON body is `{"paths": ["plans/25-release", "src/ui.rs"], "session":
"<optional session id>"}`. The response is `{"paths": {"plans/25-release":
"dir", "src/ui.rs": "file", "/btw": "missing"}}`: every input path is a key and
the value is `file`, `dir` or `missing`. Root resolution, path confinement and
symlink handling match the file endpoints above, and any path that a read would
refuse is `missing` rather than an error. Requests with more than 500 paths are
400; an empty list returns `{"paths": {}}`. Only metadata is stat'ed, never file
contents.

### Session images

`GET /api/session/{id}/image?src=` serves the image behind a markdown `![alt](src)` in a session's messages, even
when it lives outside the session directory (for example `../Spiral-v4-images/…`, a sibling worktree). Unlike
`file/raw`, which is confined to a root and rejects `..`, this endpoint is bounded by the conversation instead:
the raw `src` string must occur in the text of that session's own messages, or in the reply it is streaming now
(clients draw images before the message is stored), otherwise 403. That keeps it from being an arbitrary file read
for anyone holding the API token, while still resolving what the model actually wrote.

`src` is resolved by stripping an optional `file://` prefix, percent-decoding, expanding a leading `~`, joining a
relative path to the session directory (project path as fallback) and normalizing. Any other scheme (`http(s):`,
`data:`, …) or an empty `src` is 400. Status codes: 404 unknown session or missing file; 403 `src` not referenced;
415 extension not png, jpg, jpeg, gif or webp (case-insensitive); 400 not a regular file; 413 over 64 MiB. Symlinks
are followed. There is no `Range` support. Ordinary Bearer authentication applies (no query token).

`GET /api/project/{id}/files?path=<directory>&count=true&session=` returns the number of descendant entries without following symlinks for a delete confirmation. Counting stops with an error after 50,000 entries or three seconds; it never presents a partial count as exact.

`POST /api/project/{id}/files?session=` accepts `action` (`create_file`, `create_dir`, `rename`, `delete`, `duplicate`, or `trash`), workspace-relative `path` and, for rename, `to`. Rename refuses an existing destination; deletion is permanent and recursive for directories. Duplicate copies beside the source as `name copy.ext`, then `name copy 2.ext`, never overwriting; symlinks inside a copied folder stay links; folders over 2,000 entries or 500 MiB fail with `too_large`, and a failed copy leaves nothing behind. Trash uses the system trash and fails with `trash_unavailable` instead of deleting permanently when no trash is available. Symlink entries and symlink traversal are rejected. Successful operations publish a global `files.changed` event with `source: "user"`; no session timeline receives it. Errors use `{error, code}`. These operations do not belong to task tools.

`GET /api/project/{id}/files/search?q=&limit=&directories=&session=` returns
`{"query", "paths"}`: visible file paths under the selected root (relative,
POSIX, with a trailing `/` for directories when `directories=1` or `true`)
matched case-insensitively, with fuzzy subsequence support. `q` defaults to `""`,
which lists the first visible paths. Results rank exact basename, basename prefix,
basename substring, path substring, then fuzzy subsequence (word-boundary and
contiguity bonuses); ties order by depth, directories ahead of files, then path.
`limit` defaults to 30 and is capped at 100. The walk never opens
files, skips hidden entries and all symlinks, and stops after 50,000 entries.
Inside a Git work tree only paths Git would not ignore are listed. The result of
the walk is kept per root as an in-memory index (at most 8 roots): queries filter
it and never touch the disk. The index is built off the event loop on the first
query, queries run off the event loop, and it is rebuilt before answering after a
file mutation or a watcher `files.changed`/`git.changed` (editor writes through
either file route also invalidate it), and refreshed in the background once it is
3 seconds old (that query is answered from the older index). Invalid input returns
400: `q` must be at most 256 characters, contain no NUL or backslash, and not
start with `/` or contain a `..` segment; `limit` must be a non-negative integer.

### Host files

`/api/fs/stat`, `/api/fs/list`, `/api/fs/file`, `/api/fs/raw`, `/api/fs/open` and `/api/fs/mutate` take absolute host paths on Core's
machine, expanding a leading `~` or `~/`; relative paths get 400 `path_not_absolute`. They are for the trusted local
client only (loopback peer, no proxy identity header, and a loopback same-origin `Origin` when sent), else 403
`local_only`. Symlinks are followed and `path` is the resolved realpath with `requested` beside it. Operations open
with `O_NONBLOCK` then `fstat`, so FIFOs and devices never hang and are refused with 400 `not_regular_file` (directories
too for file reads; listing a non-directory is `not_directory`). Text stays capped at 1 MiB with the same 415 `not_text`
facts body as project reads. Writes replace the resolved target atomically, keep the target's mode and leave a symlink
a symlink; writing inside a known project publishes `files.changed`. `stat` reports `kind`, `size`, `mtime`, `mime`,
`editable`, `too_large` and `project` (deepest known project root or worktree). See [files.md](files.md).

`POST /api/fs/mutate` takes `{action, path, to?}` for `create_file`, `create_dir`, `rename`, `duplicate` or `trash`
(no permanent delete) and returns `{action, path, to}` with resolved paths. Rename and trash act on a final symlink
itself; renaming or trashing `/`, the home folder, a filesystem root, a registered project root, or a folder containing
one is 403 `protected_path`. Duplicate and trash follow the same `too_large`/`trash_unavailable` rules as the project
route. It publishes `files.changed` for each known project or worktree touched, both sides for a cross-project rename.

`GET/POST /api/recent-files` keeps the last 50 opened paths in `$NEXUS10_HOME/recent-files.json`, most recent first,
deduplicated, written atomically and tolerant of a corrupt file. Untrusted clients can list workspace-relative entries
but see no absolute ones, and their absolute POST is 403 `local_only`.

### Content search

`GET /api/project/{id}/files/grep?q=&limit=&regex=&case=&word=&include=&exclude=&session=&worktree=`
searches file contents under the selected root: the project checkout, a named
session's directory (`session=`), or a registered checkout/session worktree
(`worktree=`, a path or session id). It replies
`{query, files: [{path, matches: [{line, column, length, text, text_offset?}]}],
file_count, match_count, truncated, engine}` grouped by file in path order. Lines
and columns are 1-based characters and `length` is the match length in characters;
long lines are clipped around the first match within 300 characters and
`text_offset` states the clipped window's 0-based character offset in the full
line. Every match is returned as its own entry, including several matches on one
line; entries on the same line share the window clipped around the first match.
`regex=1` treats `q` as a regular
expression and an invalid expression is 400 with a readable message; `case=1`
matches case (the default ignores case); `word=1` requires whole words.
`include=`/`exclude=` are comma-separated shell globs (`**` spans directories);
`limit` defaults to 200 and is capped at 2,000 matches in total, with at most 200
matches per file; `truncated` reports either cap being reached. Visibility matches
the name search: Git tracked plus untracked minus ignored, hidden files and `.git`
skipped, symlinks never followed, binary files and files over 1 MiB skipped. `rg`
is used when it is on PATH (same lookup as the `grep` tool); otherwise a killable
Python scan produces the same result and `engine` reports `rg` or `python`. Either
engine runs in a subprocess off the event loop, takes at most 10 seconds, and is
killed after the match budget, when the client disconnects or when a newer search
for the same root supersedes it. Query text is always passed as the pattern value
(`-e` and `--`), never as a flag.

`GET /api/project/{id}/prompts?q=&limit=&before=` is the prompt history for Up-arrow
recall: `{"prompts": [{"id", "text", "image_count", "session_id", "created"}]}`,
newest first, from every session of the project. Only what the user sent counts
(a prompt, a steer or a queued input once delivered); notices, child results and
sessions' own child prompts do not. A text sent several times appears once, at its
newest use; `image_count` mentions attached images, which are not stored here.
`q` is a case-insensitive substring, `limit` defaults to 50 (1-200) and `before`
is an `id` to page past. Rows live in `prompt_history`, which sessions from before
it existed get once from their stored user messages (notices excluded), and which
goes with the session when it is deleted.

`GET /api/session/{id}/git` returns branch, ahead/behind counts and changed
paths. Each change has `staged` (index column set), `unstaged` (worktree
column set, also true for untracked files), the porcelain v1 `status` code
(`"MM"`, `"A "`, `"??"`, with X as the index and Y as the worktree state) and
tracked line counts. Clients treat `"??"` as untracked.
`GET /api/session/{id}/git/diff?path=` returns separate staged and unstaged
diffs for a relative path. Untracked file contents are not included in diffs.


`GET /api/project/{id}/git` and every other `/git/*` route accept an optional absolute
`worktree` path, defaulting to the checkout containing the project. The path must be a
registered non-bare worktree in the project's repository. The full contract for the
added fields, history, blame, stash, partial staging, conflict resolution, errors and
Git output log is in [Git control-plane API](git.md). Status returns the existing
porcelain branch header, NUL-safe changed paths and local/remote branch rows (`name`,
`local`, `current`, `upstream`), plus `head`, `upstream`, `ahead`, `behind`,
`operation`, `conflicts`, `stash_count`, and per-change `staged_added`,
`staged_removed`, `unstaged_added`, `unstaged_removed`; `added`/`removed` remain the
staged-plus-unstaged totals. Live returns `working` and
`idle` session records; active turns, approvals, questions and running jobs
count as working, including children of sessions in the checkout.

`GET /api/project/{id}/git/diff?path=&worktree=` returns `path`, `staged`,
`unstaged`, `staged_clipped`, `unstaged_clipped`, `staged_id` and `unstaged_id`,
each diff capped at 1 MiB; the ids are SHA-256 digests of the complete unclipped diff
text. For an untracked file, `unstaged` carries Git's synthesized new-file patch
(equivalent to `git diff --no-index /dev/null <path>`, with `a/<path>` and
`b/<path>` headers); a binary file yields `Binary files /dev/null and b/<path>
differ`. `staged` stays empty.

`GET /api/project/{id}/git/file?path=&ref=&worktree=` returns `path`, `ref`,
`commit`, `exists`, `text`, `size` and `reason`. `ref` is `HEAD`, `:index`, a
branch, tag or commit, validated with `rev-parse --verify --end-of-options`
(never an option); `:index` reads stage 0 from the worktree's index. The path is
confined like `/git/diff`. `text` is null with `reason` `binary` or `too_large`
for binary/non-UTF-8 or over-1-MiB files, and `exists` is false for a path
absent from that ref. Rune uses this plus the working file for full two-sided
Git diffs: staged is HEAD vs `:index`, unstaged is `:index` vs the working file,
untracked is empty vs the file; stored hunks are the honest fallback when a
side is binary, large, renamed or unavailable.

`POST /api/project/{id}/git/action` requires `Idempotency-Key`. Existing actions
are `stage`/`unstage` (`paths`), `discard` (`paths`), `commit`, `fetch`, `pull`,
`push`, `switch`, `branch_create`, `branch_delete` and `branch_delete_force`.
Added actions are `stage_all`, `unstage_all`, `sync`, `create` (`from`),
`checkout_remote` (`branch`), `resolve` (`path`, `keep`), `patch` (partial line
staging/discarding) and `stash_push`/`stash_apply`/`stash_pop`/`stash_drop`;
`commit` also accepts `amend` and `signoff`. Details, exact response fields, the
`stale_diff`/`stale_stash`/`markers_left`/`binary`/`mode_change` error codes and
the partial-staging contract are in [Git control-plane API](git.md). Discard
restores tracked worktree contents or deletes regular untracked files without
following symlinks. Force branch deletion additionally requires
`force_confirmed: true`. All actions except `stage`, `unstage`, `stage_all`,
`unstage_all`, `resolve` and `patch` stage/unstage require `confirmed_live`, the
IDs of working sessions shown in the confirmation; `stash_drop` and `patch`
discard follow the same rule. Core rechecks them under its worktree mutation
lock and returns 409 `worktree_live` with the fresh lists if any new session is
working. This is a pre-operation check, not an exclusive lock on subsequent
session activity or external Git processes. Pull is fast-forward only and push
never forces. When exactly one remote can be proposed for a branch without an
upstream, status includes `push_upstream: {remote, branch}`; the confirmed push
must pass that remote as `value`. Safe branch deletion uses `-d`, force deletion
requires separate confirmation, and Git hooks run on commit. A merge allows
commit once nothing is unmerged; rebase blocks mutations with an error saying to
finish it in a terminal. Local commands have a 120-second timeout; network
commands get 300 seconds. Git stdout is capped at 16 MiB and stderr at 64 KiB;
exceeding either returns an error. Status exposes at most 10,000 changes and
10,000 branches, with `changes_omitted` and `branches_omitted` counts. Mutations
publish global `git.changed`; switch, pull, discard, sync, stash actions,
checkout_remote, resolve and patch discard also publish `files.changed`. These
events do not enter a session timeline. The Rune Source Control UI is not part of
this Core change; the TUI is unchanged.

### Worktree review and integration

Control-plane only (no task or control tool reaches it; agent access needs its own approval design, see plan 9.15).
`GET /api/project/{id}/worktree/review?worktree=&base=` reads, never writes. `worktree` must be a registered,
non-main checkout on a branch; `base` defaults to the main checkout's branch and must be checked out in a
worktree. It returns `{worktree, branch, head, base, base_head, base_worktree, merge_base, ahead, behind,
fast_forward, commits (50 newest: sha, author, time, subject), commits_omitted, files (500: path, status,
added, deleted), files_omitted, conflicts (names; null when this Git is older than 2.38 and cannot predict),
blockers, live}`. `blockers` lists why integrating would be refused now: nothing to integrate, uncommitted
changes in either checkout, a Git operation in progress on the base, a predicted conflict. `live` is the
`/git/live` record of both checkouts.

`POST /api/project/{id}/worktree/integrate` requires `Idempotency-Key`:
`{worktree, expected_head, mode: "ff" | "merge", base?, message?, remove?, confirmed_live?}`. `expected_head` is
the full branch tip the user reviewed; a branch that moved since is refused. `ff` is `git merge --ff-only` (a
base that moved on is refused); `merge` is `git merge --no-ff` with `message` or Git's default. Everything is
rechecked under the worktree lock, a conflicting or failing merge is aborted and changes nothing, nothing is
forced, and hooks and Git's own identity rules apply. As for Git actions, a session working in either checkout
that `confirmed_live` does not list gives 409 `worktree_live` with `{live: {worktree, base}}`. With `remove`,
a session, project, pending directory move or background job using the worktree refuses the whole call before
anything is merged; after the merge Nexus removes the clean worktree and runs `git branch -d` in the base
checkout. The reply is `{merged, mode, branch, base, worktree, base_worktree, previous_base_head, head,
branch_head, removed: {worktree, branch, error}}`; if a removal step fails the merge still stands and `error`
says what was left. It publishes global `git.changed` and `files.changed` for the base checkout and
`worktree.integrated`. Archive and delete never touch a worktree.

### Image prompts

`POST /api/session/{id}/prompt` accepts `{text?: string, images?: [{name?: string, data_url: string}]}`.
At least text or one image is required. Up to eight PNG, JPEG, GIF or WebP
images are allowed, at most 8 MiB of decoded bytes combined. Data URLs must use
base64; remote URLs and SVG are rejected. Validation runs before creating the
turn. Images become ordered `image` parts alongside the user text. When the message is stored, each image's
bytes go to the artifact store ([Artifacts](#artifacts-k8), source `user`) and the part becomes a reference
(`{type: "image", name, artifact, mime}`, API 1.7). Core puts the bytes back for provider replay and exports;
clients fetch them by id. Retention moves older messages' inline images over a few messages per pass. They are not
workspace files or ephemeral browser URLs; a queued (pending) input keeps its bytes until it is delivered.
A General agent's session accepts images too, in `send` mode only; it refuses `pastes` ([manager.md](manager.md)).

Clicking a pasted composer thumbnail in desktop/web clients (the TUI and Rune) opens the image markup modal
(`nexus-annotate`): four pen colours (`#ff3b30`, `#ffcc00`, `#34c759`, `#0a84ff`), freehand strokes, undo (`u` / `⌘Z`),
redo (`⌘⇧Z` in Rune), clear (`x`), cancel (`esc`), and save (`enter` / Done), which flattens the marks into the
attachment while keeping its `[Image X]` letter and marker so only the marked-up image is sent.

### Collapsed text pastes

A client that shows a large paste as `[Pasted ~N tokens]` sends the marker in
`text` and the full content in `pastes`: `[{marker: string, text: string}]`. Core
replaces each marker with a `text` part carrying the full text and
`collapsed: true`, in marker order. Providers receive that text as ordinary
context; clients render the marker instead and show the part in a modal.
Markers must be unique and present in `text`. A prompt allows at most eight
pastes, 1,000,000 characters each and 4,000,000 in total. Ordinary text parts
keep their existing JSON shape; only a collapsed part includes the flag.

The TUI and Rune collapse a paste of at least 500 characters, independent of line
count, so shorter multiline pastes stay inline. The composer shows only the
marker; pasting the same text again reveals it in place. Immediately reversing
an edit to the marker restores the full paste, including in a new session's first prompt.
After sending, the user message shows the marker inline at its place in the text;
clicking it opens the full text.
A failed send restores the collapsed draft.

## Configuration, provider login and context budget

See [Configuration](config.md) for the config revision/patch contract and the
provider login lifecycle. `POST /api/provider/{id}/login` returns 202 for a
browser, device or CLI flow, or 200 for an accepted OpenCode key. `GET` reports
progress; `DELETE` signs out (204). Global `provider.login` events report
progress: `{provider, status, message}`, plus `verification_uri` and
`user_code` while a flow waits (null once it ends), so clients show the link
and code on the provider's row. A browser flow has a `verification_uri` and no
`user_code`. A key is never in an event.

`GET /api/session/{id}/context` retains the provider request fields and adds
`used`, `window` and `exact`. The newest request's measured input is used when
its model matches the current model; otherwise `used` is a character-based
estimate and `exact` is false. A missing catalog window is null. Measured usage
refers to that request, rather than tokenizing newly appended context. The right sidebar
labels a fallback **Estimated context** rather than prefixing each number with `~`.
The estimate counts the context-bearing request: the
reasoning effort (`reasoning_effort`, `reasoning.effort` or Claude's `effort`)
is a request option, not context, so changing it does not move `used`.

Add `breakdown=1` (with `summary=1`, for the composer's context popover) to that
answer for an existing session:

```json
"parts": {"instructions": 1043, "instruction_file": 312, "tools": 8120, "skills": 402, "mcp": 918,
          "conversation": 610, "tool_history": 1500, "messages": 2110},
"parts_exact": false,
"stats": {"turns": 4, "tool_calls": 11, "requests": 12, "created": 1765152000.0,
          "model": "codex/gpt-5.1", "cost": 0.0421, "usage_since": 1765152003.4}
```

`parts` estimates the next request body's tokens by category: the system prompt
(`instructions`) without the AGENTS.md section, that section (`instruction_file`),
tool definitions (`tools`) without the skill and MCP schemas, `skills` and `mcp`
(each omitted when no such tool is present, as the draft does), tool calls and
results in the request history (`tool_history`), and `conversation` (the remainder,
including request overhead). The legacy `messages` is the sum of `conversation`
and `tool_history`; do not count it again. `parts_exact` is
always false, and they are estimates even when `used` is provider-measured
(which stays exact and is not scaled). `breakdown` therefore always builds the
request body. `stats.turns` and `stats.tool_calls` are session-wide counts of
retained turns and tool calls (indexed `COUNT`s); turn pruning removes old
terminal turns and their tool calls, so they can be smaller than the lifetime
figures. `stats.requests` and `stats.usage_since` come from the spend ledger and
outlive pruning; `created` is the session's stored epoch seconds and `model` its
current model. `stats.cost` is the ledger cost in USD, or `null` when a model
used has no models.dev price.

`GET /api/session/{id}/subagent-usage` returns a map keyed by descendant ID (including nested children).
Each row has `used` (the last request's measured input when its model matches the current model),
`window` (the known capacity for that measurement), `tool_calls` (retained count), and `cost` (estimated
USD at catalog base rates for the child's recorded usage alone). Missing measurements or pricing are `null`.
It does not rebuild the descendants' request bodies.

`POST /api/draft/context` (session drafts, PLAN K4) takes the fields of a
session-creation request (`project` or `directory`, and optionally `agent`,
`model`, `effort`, `disabled_tools`), plans the session exactly as creation
does, and returns the request its first turn would send, with nothing stored:
the `/context` fields (`used`, `window`, `exact`, always false here), `model`,
`agent`, `parts` (`instructions`, `tools`, `instruction_file`, estimated tokens
of the system prompt, tool schemas and the AGENTS.md inside the prompt; `skills` and `mcp` when those tools are present, the part of `tools` they cost; `worktree` with the switch on, the notice) and the
`snapshot` summary, `tool_info` (each tool's `description`), `details` (per-section text of the starting context: `system_prompt`, `instruction_file` `{path, status, bytes, content, error}`, `tools` `{name: {description, parameters}}`, `skills` and the fenced `mcp_listing`, exactly what the first request carries), and
the lists the session would start with: `tools` (names, in request order),
`skills` and `mcp` (the session JSON's rows, with `state` and `locked`; nothing the draft's own `disabled_tools` switched off is locked, since the session has not started, so only an unavailable server is), and `session` (`model`, `effort`: what creation would store, configured defaults included; null when unset). Clients show these, not their own defaults, so the screen does not change when the session is created. Enabled
MCP servers are connected first, as for creation. Clients draw the new-session
context from these lists alone: they keep no tool list of their own and show
"loading" until it answers.
When no model is selected, the same planner returns skills and MCP without a provider-specific request body or context window; its token count is an estimate.

The draft also takes `worktree` and always answers `worktree`: `{available, on, repository, checkout, branch, head,
dirty, changes}` (`available: false` alone outside Git or in a repository with no commit; clients then hide the row).
With `worktree: true` where it is available, the answer is the session's first request with the switch on: the
workspace tools are in `tools` and their schemas in the counts, and `notice` is the text the session will receive (`worktree.notice` carries it with the switch off too, for the clients' details dialog).

### Starting in a worktree

Both desktop clients place the draft's Worktree row above total, aligned with the other context headings. NSH uses a graphical switch; the TUI uses its terminal state marker. Context totals show only the count and window percentage (for example `total ~13,425 · 1.3%`).

`worktree: true` on `POST /api/session` (plan 48) applies to root sessions in a Git checkout with a commit; anything
else is 400. Core does not create a worktree. The session starts with the workspace tools already active
(`workspace.active` in the session JSON), and before the user's first message its context gets a visible notice, a
user-role message starting `[Nexus notice: start in a worktree]`, asking the model to create a new worktree with
`worktree` (choosing the branch name; base and repository given) and move into it with `change_session_directory`,
and telling it, if the checkout has uncommitted changes, to ask the user whether to commit the current progress first and
create the worktree from that commit. Clients show it as a notice row.

The session JSON carries `worktree_request` (null without the switch): `{repository, branch, head, dirty, state}`, where
`state` is `requested`, `entered` (with `path` and `entered_branch`, once the session moved into a worktree other than
the checkout it started in) or `not_entered` (a turn ended without that move). `session.updated` is published when the
first turn ends, so clients show `not_entered` as a warning line under the fixed header. The warning is for the user
and is not sent to the model. The Manager's `start_session(worktree=true)` uses the same flag.

## Pending inputs: steer and queue

`POST /api/session/{id}/prompt` accepts `mode: "send" | "steer" | "queue"`.
The default `send` retains its busy-session 409 behavior. `steer` and `queue`
return 202 `{input_id, mode, state: "pending"}` and stay outside model context
until delivery. While the session is idle the daemon starts that input as a turn
immediately; the response is still the pending input, not `{turn_id}`. During a running turn,
they wait. Steers are inserted before the next model request, after all results
from the current tool step. A steer arriving during a final answer causes
another model step. Queued inputs start subsequent turns in order.

`GET /api/session/{id}/input` returns `{inputs, held}`. `PATCH
/api/session/{id}/input/{iid}` edits `text` or promotes `mode` from queue to
steer; `DELETE` removes the input and returns its parts for draft restoration.

`PATCH` with `{mode: "interrupt", text?}` takes a pending `steer` or `queue` input,
applies `text` first, interrupts the running turn as `POST …/interrupt` does, and
starts a turn with that input. Other pending inputs stay and run after it. An idle
session just starts it, even when the queue is held. The 200 response is the input
(`{id, session_id, parts, created, position, state: "pending", held: false,
origin?}`) plus `mode: "interrupt", turn_id, interrupted` (false when nothing was
running). It leaves the list with the usual `input.delivered`. External workers,
archived and closing sessions get 409 before anything is cancelled. If it is
refused or the new turn cannot start, the input stays pending.
`POST .../input/{iid}/move` with `{before: iid}` reorders pending input.
`POST /api/session/{id}/input/next` releases a held queue and sends its next item.
Pending inputs and held sessions are included in `/api/snapshot`.

Interruption holds the queue. Restart preserves pending inputs, converts
undelivered steers into queued inputs, and holds them until explicit release.
A hold only says "do not start queued work by itself": removing the last pending
input clears it, so the next queued message after an interrupt is not stranded.
Both clients react to an interrupt by taking the queue back: they delete every
pending steer and queued message, oldest first, and put the parts in the
composer joined by newlines above the draft, so nothing stays held out of sight.
Archive and deletion refuse pending inputs unless `drop_inputs: true` is given.
`input.added`, `input.updated`, `input.removed`, `input.delivered` and
`input.held` events update client activity. Delivery includes the stored
`message_id` and `turn_id`; the corresponding user message has `delivery:
"steer"` or `"queued"`. Steers delivered at the same boundary share one user
message, whose text joins them with newlines, and their events carry the same
`message_id`. Pending items themselves are not timeline messages.


## Handoff, titles and `/btw`

Titles and handoff make one tool-free model request (`nexus/oneshot.py`); tool specs ride along so the prefix matches
the session's cache, and a tool call in the reply is ignored. Each request and reply is stored as a `oneshot` event
(`kind` `handoff`, `title`), never as model context.

- **Handoff.** `POST …/handoff` or, after a completed turn of a root session whose newest measured request used at
  least `[context] handoff_percent` (default 80, 0 = off) of the model's window, automatically. A named child at
  depth 1 or 2 (never a fork) hands off automatically after a step's tool results are appended and before the next
  request (or at completed-turn end) when it reaches `[context] child_handoff_tokens` (default 350000) input tokens or
  `[context] child_handoff_percent` (default 60) of its model's window, whichever comes first; the old turn ends with
  stop reason `handoff` and no final report step; the continuation keeps the same `parent_id`, sets
  `continued_from` to the old child and `parent_call_id` to null, and starts its next turn with
  `Continue the task from the handoff above.` The old child's session JSON has `state: "handed_off"` (and
  `continued_to`), produces no report, and moves its parent report route (in memory and durable `report_to`) to the
  continuation. A waited launch keeps awaiting the continuation chain and returns the newest session's report; a
  background or `message_session` route delivers exactly one report from the chain head. The new session's
  first message is `[Handoff from session <id>]` plus the summary and has `delivery: "handoff"`.
  **Carried tail.** After the summary, units from the end of the old session's live context are copied as ordinary
  stored messages before the continuation's next request: a user message, or an assistant message with all its tool
  results (never splitting a call from its result, never carrying a dangling call), while the total stays within
  `[context] handoff_tail_tokens` (default 20000) estimated tokens and at most `[context] handoff_tail_turns`
  (default 3) turns are touched (`0` in either key disables the tail). A partial oldest turn is fine: the tail may
  start with an assistant unit because the summary user message precedes it. Only when the very last unit alone
  exceeds the token limit is nothing carried. Reasoning parts are dropped from copied assistant messages;
  tool-result media stay artifact references. Copied messages carry `"origin": "handoff_tail"`; the first one also
  carries `"notices": [{"kind": "handoff_tail", "from": "<old id>", "turns": N, "steps": S}]` (`steps` counts
  assistant units, `turns` counts turns touched with a partial turn counting as one), plus `"partial": true` when
  that oldest carried turn is incomplete. Clients draw the divider before that first copied message: `Carried from
  ses_… (last N turns)` for a complete oldest turn, or `(last S steps)` when `partial` is true. When the last unit
  was oversized, no messages are copied and the summary message carries
  `"notices": [{"kind": "handoff_tail", "from": "<old id>", "turns": 0, "omitted": "oversized", "tokens": <estimate>,
  "limit": <limit>}]` so clients can say nothing was carried. The copied messages are sent to the model in order
  after the summary (then the child's `Continue the task from the handoff above.` prompt, where applicable), so the
  timeline still equals model context. When a non-empty tail will be carried the handoff instruction tells the model
  the last turns follow verbatim and need not be repeated. Events:
  `session.handoff_started {handoff_id, reason, started_at}` when the attempt begins,
  `session.handoff {from, to, reason, usage, handoff_id}` on the old session (reason `user` or `auto`), `session.created`
  and the message on the new one, and `session.handoff_failed {error, handoff_id}` when an attempt failed (the session is
  unchanged and the next completed turn tries again). The new session reloads the MCP configuration and connects
  enabled servers like any new root session; see [mcp.md](mcp.md#lifecycle). Session JSON carries `continued_from` (the session whose summary this one starts from; stored on the session row and cleared if that session is deleted), `continued_to` (the newest session started from this one), `carried_to` (the continuation session this child was carried into, or null), `state` (`"handed_off"` when `continued_to` is set, otherwise null), `handoff` (`{id, reason, status: "running"|"stopping", started_at}` or null) and `stopped_handoffs` (`[{id, started_at, stopped_at}]`, oldest first, removed ones omitted). The handoff card names the original and `/origin` opens it. `/continuation` has been removed from both clients; manual `/continue` is unchanged.

  **Stopping a manual handoff.** A user-started handoff (`reason: "user"`) can be stopped with
  `POST …/handoff/{hid}/stop` before the commit point, which cancels the provider's summary request and emits
  `session.handoff_stopping {handoff_id}` then `session.handoff_stopped {handoff_id, started_at, stopped_at}`; the
  original POST answers 409 `handoff_stopped`, no continuation session is created, and the old session's messages,
  snapshot and next request prefix are unchanged. The commit point is just before the new session is created: a stop
  after it waits for the run and reports `completed` (with `session`) or `failed`. Automatic handoffs (`reason: "auto"`)
  never accept stop or remove (409 `handoff_auto`). `POST …/handoff/{hid}/remove` forgets a stopped handoff (emits
  `session.handoff_removed {handoff_id}`); it is idempotent and 409 `handoff_not_stopped` for any other status. A Core
  restart mid-run leaves no continuation session and no running state: recovery records a user-started run as
  stopped (`session.handoff_stopped`) and an automatic one as failed. Queued prompts and blocked sends behave after a
  stop exactly as after a failed handoff, and a client disconnect of the original POST does not itself stop the run.

  **Children across a handoff.** When the old session has candidate owned sub agents (its direct children plus
  children carried into it; running, with an undelivered
  report, or idle and active in its last 50 steps), the handoff request lists up to 30 of them (ID, agent, title, state,
  then `and N more`) and asks the summary to end with `Carry sub agents: <ids>` or `Carry sub agents: none`. Core
  parses that line tolerantly (case, spacing, backticks, trailing punctuation), keeps only candidate IDs, notes ignored
  ones, strips the line from the summary, and appends a Core-written block to the same first message: `Sub agents
  carried: ...` and `Not carried: ...`. A missing or unparsable line carries every running child and every child with an
  undelivered report and says so in the block. Carried children move their report route (`notify` and durable
  `report_to`) to the new session and record `carried_to` on their row, so `message_session`, `inspect_session` and
  `list_session` from the new session reach them when walking `continued_from` (uncarried children of the old session
  are not reachable, and `parent_id`/`parent_call_id` are never rewritten). Not-carried running children are interrupted
  at handoff; a not-carried child with an undelivered report has its route cleared and is listed as report dropped; idle
  not-carried children are untouched. A child finishing while the summary is written has its report deferred under the
  route lock until the carry is applied: a carried child's report goes to the new session exactly once, a not-carried
  child's report is dropped and listed as report dropped, and an aborted handoff delivers deferred reports to the old
  session. Report-route moves and delivery are serialized so each report is delivered exactly once.
- **Titles.** The first words of the first prompt are the title at once; a model-written title (Title Case, a few
  words, from the first message only) replaces it unless the user renamed the session meanwhile. The model comes from `[context] title_models`, tried in order; if all fail the first words stay. The `mock/` provider is skipped.

`/btw <question>` opens a live modal in both clients, including mobile. Core copies the parent's settled
request prefix, model, effort and prompt-cache key into a hidden `kind: "btw"` fork, with its own marker,
messages, turn records and inspector history. Its relational `parent_id` is null so it does not make the parent
busy or deliver a report; `fork.parent_id` records the source. Session JSON includes `kind`; clients exclude
btw creation/update events from user-facing session lists. Deleting the source session cleans up its side runs;
project removal/deletion includes them in its pending-work checks and shutdown.

A btw follows the `fork` tool's rules with a smaller budget: at most 10 tool calls (outer and nested code calls) and
120 seconds per turn. At 8 calls it gets the fork's budget notice; once the budget is used the 11th attempt is not
executed and tools are disabled so the model gives an honest partial report. Write tools, workspace/control tools,
subagents, forks, messaging, background shell jobs, extensions without READ_ONLY and MCP tools without a read-only
annotation are refused, as in a fork; reading shell commands and configured hooks run as they do in a fork. The one
btw-only refusal is `ask`, since the hidden modal cannot answer questions. The marker is fixed text ahead of the
user's question and asks for a short reply (a few sentences or a short list, no headings, no preamble, no recap of
what was looked at) unless the question asks for more detail. Tool definitions remain identical to the parent's for caching, not as an execution grant. A call that would need a user approval under the session's permissions is refused rather than asked, because the modal has no approval card; allow rules, grants and permission `allow` pass as usual and deny rules still refuse.

The modal shows the full question at the top, a small status chip (spinner and elapsed time while running, then
Finished or Failed, with the `N/10` call count), and the streamed Markdown answer as its main body. `y` or **Copy
answer** copies the answer. Tool calls appear as compact muted one-line rows while running and fold to a single
finished row once the answer arrives (`t` expands them). The inherited request prefix (`i`) and full ordered side-run
context (`c`) expand as timeline-style message and tool rows (the marker, canonical tool arguments/results,
model-visible notices and replies), not JSON. A quiet footer says `Not added to the session's context`; on the phone
the folds stack and the footer keeps only the Esc hint. Closing/Esc cancels only the side run with
`POST …/interrupt`. A request token prevents late responses attaching to a different modal; periodic child
checkpoints recover missed SSE events and an idle outcome after reconnect. Past-answer navigation remains deferred.
The parent's messages and timeline never change. Real-provider cache reuse for this new path has not been measured.

Session outcomes (errors, interruptions, retries, recovery and cancelled waits) are displayed above the composer,
not as timeline/footer rows. The non-dismissible strip derives the latest outcome and count from the newest turn
summary or its live scratch, restores on revisit and clears on busy. It offers `/continue` when applicable and the
desktop inspector for full HTTP/body/history details. Model-visible notice/recovery messages and `via Manager`
decisions remain in the timeline; ordinary directory/notification/wait metadata is inspector-only.

## Search, paging, approvals, artifacts, writes, usage (K5–K11)

### Search (K5)

`GET /api/search?q=` matches the sessions' titles, the user's own messages and each turn's final assistant text
(notices and tool output are not indexed) with SQLite FTS5 (`search_index`, kept up to date as messages and titles
change and when a turn closes; final answers for older sessions are backfilled once in bounded slices). Every word of
`q` is a prefix, all must match, and `q` is never FTS syntax. A hit is the session's title when that matches, else
its best-ranked user message or final answer; `snippet` marks the match with `[ ]`. Prompt history
(`/project/{id}/prompts?q=`) stays a plain substring match, which is what Up-arrow recall wants.

### Message paging (K6)

`GET /api/session/{id}/message` returns the whole list as before. With `limit` (1..500, default 100) or `before`
it returns a page, `{messages, more, oldest_seq}`: the `limit` messages before sequence `before` (the newest when
absent), oldest first. Pass `oldest_seq` as the next `before` until `more` is false. `/api/snapshot` still caps its
selected session at `message_limit` and reports `messages_more` and `oldest_seq`, so a client loads older messages
with this endpoint, passing `turns=1` to receive the turns covering the page ([Open a session](#open-a-session)). `GET /api/session/{id}/turn` pages with `before=<turn id>` as before.

### Approvals (K7)

`POST /api/session/{id}/permission/{pid}` takes `{reply: "allow" or "deny", scope?: "once" or "session", note?}`.
`scope: "session"` (allow only) also grants the same call for the rest of the session: the tool, for `bash` the
exact command, and for an MCP call the exact `server/tool` target. A deny rule still wins over a grant, and a grant
covers an `ask` rule too. Grants live in memory
(a daemon restart forgets them; `GET`/`DELETE …/grant` shows and clears them). `note` (deny only) is added to the
refusal the model reads: `the user declined this tool call: <note>`. Both show in `permission.replied`.

### Project MCP servers

A project's `.mcp.json` and `.agents/mcp.json` are trusted configuration. Every enabled, valid
entry starts with a new session in that project; there is no approval endpoint. The files are
arbitrary code: opening an untrusted project and starting a session runs their commands
([mcp.md](mcp.md#project-servers)). `GET /api/project/{id}/mcp` returns
`{project_id, file, exists, revision, error, warnings, servers, files, duplicates}` and never
starts a server (it reads the files and may close a changed or removed connection). `revision`
combines the SHA-256 of each file's bytes, or `missing` when neither exists. `files` lists each
file's `name`, `file`, `exists`, `revision`, `error`, `warnings` and parsed `servers`; a duplicate
name also appears in `duplicates` as `{server, used, ignored}`. `.mcp.json` wins a duplicate name.
Each `servers` row has `server`, `state`, `error`, `tools`, `enabled`, `source: "project"`,
`project_id`, `file` (the winning file), `warnings`, optional `duplicate` and the non-secret facts
from `config.describe()`. `state` is `idle`, `connecting`, `connected`, `failed`, `disabled` or
`invalid`; a file error is the special server `(file)` with `state: "invalid"`. Environment and
header values are never returned; a remote URL has credentials, query and fragment removed.

`POST …/restart` reconnects a project entry. `GET …/mcp/{name}` adds `tool_names` and `log`.
Changes are picked up at the next read; a new session uses them ([mcp.md](mcp.md#changes-and-invalidation)).

### Artifacts (K8)

Media a session produced is stored once per content in `~/.nexus/artifacts/<sha256>` with a row per session in
`artifact` (id, media type, name, size, source). The source is an MCP `image` or `audio` result (the tool
result names the artifact) or `user`, a user's image in a message (the `image` part names it). An image (PNG, JPEG, GIF, WebP) also reaches the model beside the text, in each dialect's
tool-result item ([llm-providers.md](llm-providers.md#tool-result-media)); for a model without image input the result
says `[N image not sent: …]`; audio stays text only. Media types are
cleaned to `type/subtype`, anything else is `application/octet-stream`; up to 16 MiB each. `GET /api/artifact/{id}`
serves the bytes with `content-disposition: attachment`, `nosniff` and `content-security-policy: sandbox`, so a
server's HTML or SVG never runs. Deleting a session removes its rows and any bytes no row names.

### Cache warning (K9)

`GET /api/session/{id}/switch-cost?model=&agent=` says whether the switch would make the next request start cold:
`reasons` lists why (a different model; a different agent, which replaces the system prompt and tool definitions at
the front of the request), `cached_tokens` is what the newest request read from the cache, and `cache_lost` is true
only when there is a reason and something was cached. Clients ask before `…/model` or `…/agent` and confirm with
the user; the switches themselves are unchanged.

### File writes (K10)

`PUT /api/project/{id}/file?path=&session=` with `{content, expected_revision}` writes a UTF-8 text file (at most 1
MiB) only if it is still at the `revision` a read returned; `"new"` creates a file that must not exist. A stale
revision is 409 `stale_file` with `current_revision`. Paths are opened without following symlinks and cannot leave
the workspace; the write is a temporary file renamed over the target and keeps the file's mode. The event
`files.changed` follows.
The request body may be up to 8 MiB because JSON escaping can expand a 1 MiB file; the content limit itself is
unchanged.

### Usage (K11)

Per-session totals are the `session_usage` ledger (`GET /api/session/{id}/usage`, and in `/turn`). `GET /api/usage`
returns the last saved snapshot without contacting providers (`fetched` is null before the first snapshot). Core
refreshes on startup when due and every `[usage] refresh_minutes` minutes (default 10, range 1–1440); POST
`/api/usage` refreshes on demand. The snapshot survives daemon restarts. Each snapshot has one row per connected
provider. Codex, Copilot, OpenCode, Grok, Claude and OpenDesign are asked for their plan windows; a
window is `{label, used_percent, resets_at, period_seconds, kind, detail}`. Providers that expose no plan limits
(OpenAI, Groq, NVIDIA) still get a row with a note saying so and no windows. OpenDesign without a stored
`control_key` (for example after only pasting an API key) gets a row saying to sign in with Open Design; with one it
shows the Coding Plan's 5-hour, weekly and monthly windows from the control-key preflight endpoint, and a workspace
without a Coding Plan says so. A provider that fails has an
`error` in its row and the others still answer. Nothing in the response is a credential. Both clients open the
usage modal immediately via `/usage` or Ctrl+U, show the snapshot age, and offer `r` to refresh; closing it does not wait for the response. Rune also accepts Cmd+Shift+U.
The clients hide xAI prepaid credits and Copilot chat, completions and AI-credit details, including in older saved
snapshots; the API retains those details.
The planned usage table shows a ten-cell usage gauge, percent left, reserve, runs out and expiry. Runs out
extrapolates the usage so far over the elapsed part of `period_seconds` and is `—` when the window would reset first. Window `detail` remains
available to other API consumers but is not shown in the table. Reserve is elapsed period percentage minus used
percentage, calculated by the client only for periods of at least seven days with a future reset and known usage.

Every row also has `dashboard_url` (string, `""` when unknown): the provider's own usage page (codex
`https://chatgpt.com/settings/usage?tab=overview`, claude `https://claude.ai/settings/usage`, copilot
`https://github.com/settings/copilot`, opencode `https://opencode.ai/auth`, opendesign
`https://open-design.ai/cloud`; others `""`), and `reset_credits`:
`{"available": int, "expires_at": [epoch, ...ascending]}` for granted early resets of usage limits, or `null` when the
provider has none, the lookup failed, or it is not eligible. Both are present even on error rows; snapshots saved
before they existed lack them, so clients treat a missing key as `""` / `null`. Claude requests
`api/oauth/usage?cedar_ember=1`: `reset_credits` sums `resets_left` over grants of an eligible block that are not
paused, started and not ended (`expires_at` repeats each grant's `ends_at` per reset left, at most 8). Claude rows omit
`seven_day_breakdown` and any `seven_day_*` window without utilization.

Claude usage reads the Claude Code macOS Keychain item first, then the configured `.credentials.json` file. It never
refreshes or writes credentials; expired credentials are reported. The OAuth request uses Claude CLI headers with the
installed CLI's version (a fixed recent one for extra accounts or without a CLI): Claude reports no resets to an old
version. It retries
without `cedar_ember` on HTTP 400 or a 403 other than a `user:profile` scope error; that fallback has no reset inventory.
Malformed grants are ignored, while more than 200 grants or more than 50 available resets invalidate the inventory.
On HTTP 429 Core respects `Retry-After` (default five minutes) per credential; the last successful in-memory result is
returned with `stale: true` and a note during the cooldown, or an error if there is no previous result. The cache and
cooldown do not survive a Core restart.

Subscription usage is data-driven, not a table of hardcoded quotas by plan name:

- Codex reads `wham/usage`, including individual monthly credit limits at the root,
  within `rate_limit`, or within `spend_control`. Managed accounts with spend controls
  can additionally read their selected account's `spend-controls/current-user/monthly-usage`;
  a failure there keeps the main windows. Codex rows carry no credit notes. Early resets
  come from `GET chatgpt.com/backend-api/wham/rate-limit-reset-credits` (same headers):
  credits with `status == "available"` that have not expired.
- Claude reads `api.anthropic.com/api/oauth/usage` with the selected CLI profile's
  existing OAuth file when available. The CLI still owns sign-in and refresh; Nexus
  never rotates or persists its tokens, and never reads Keychain through `security`.
  Missing/stale file credentials or rejected authorization fall back to an isolated
  interactive CLI `/usage` probe, with hooks, tools and ambient MCP disabled. The probe
  verifies the usage command palette before pressing Enter; unknown setup fails closed.
  This fallback requires POSIX. Personal, Max, Team and Enterprise response shapes
  include five-hour, weekly, model-specific and spend-only limits. Extra-usage money
  is in minor currency units. A spend-only response is valid even without quota windows.
- Missing utilization or reset times stay unknown, not zero or unlimited. Monthly spend
  endpoints without a reset do not get an invented expiry or reserve. API-key providers'
  note means limits are not exposed by this integration, not that the provider has none.

Both desktop clients consume these same windows and notes without a client-specific
subscription implementation. Monetary amounts remain in API `detail` (the table still
shows percentage left). Account plan labels reflect provider metadata; a reported
`Business` is not silently relabeled `Enterprise`. Protocols were researched against
[CodexBar](https://github.com/steipete/CodexBar). Approved read-only checks on 2026-11-11
returned a Codex monthly credit limit and a Claude Enterprise spend cap through CLI
2.1.322. The CLI fallback accepts both known usage-action captions; it never submits
an unverified command. Date-only CLI spend resets remain unknown until their exact
reset instant can be established. Other subscription types have offline fixture
coverage, not live-account verification. UI screenshots were not captured for this
backend-only change.

### Leased workspace watching

`POST /api/project/{id}/watch?session=` accepts `{client_id, action: "renew" | "release"}`.
It uses the same project/session confinement as Files and returns `{status, lease_seconds: 60, poll_seconds: 3}`.
This ephemeral lease needs no idempotency key: renewing the same client/workspace
extends its expiry, and releasing it is harmless when already absent. Desktop
clients renew every 20 seconds only while Files or the file editor is visible;
closing the surface releases the lease. Mobile never leases a watcher. Core ends
a watcher when all leases expire, on release, or during shutdown. Limits are 32
watched workspaces and 256 client leases.

Native events debounce for 250 ms, skip Git-ignored paths, and watch checkout
metadata plus a linked worktree's common Git directory. A batch publishes at most
256 workspace-relative paths; `omitted` announces further paths and tells clients
to invalidate broadly. No file contents are stored in these global events. If
the native watcher cannot start, `files.watch` announces polling and clients show
**Polling every 3 seconds**. The fallback invalidates Files and Git every three
seconds only while a lease is alive. A disk invalidation reloads clean editor
text; a different disk revision marks unsaved edits stale without replacing them.
