# Configuration

Core reads `$NEXUS10_HOME/config.toml` (normally `~/.nexus/config.toml`).
A missing file uses defaults. Invalid keys fall back independently and appear
in the API's `errors` and in each client's Settings (under Configuration);
malformed TOML is never overwritten by a patch.

The initial inventory is `defaults.effort`, `defaults.agent`,
`defaults.permission` (`allow` or `ask`) and `tools.disabled`. New root sessions
apply these values; explicit creation fields override them, and existing
sessions keep their frozen configuration. Child sessions retain inheritance.
The sections below are the settings the file has now. A key that is not one of
them is listed in `errors` and ignored.

There is no default model ([daemon.md](daemon.md#model-selection)) and no model setting: a `defaults.model`
in the file is listed in `errors` as an unknown setting and ignored.
The onboarding Session model row instead writes the remembered model selection, not configuration.

`[agents.models]` maps each child-capable agent name to a non-empty list of
unique `provider/model` refs, for example `scout = ["codex/example", "copilot/example"]`;
a ref naming an unknown provider is refused. A new child without an explicit
model picks one ref uniformly from those whose provider is connected; the
selected ref is stored on the child and does not change when config changes.
Refs of disconnected providers are skipped, never silently: the child's snapshot
records `model_pick` (`pool`, `eligible`, `chosen`, `skipped`, and a `note` when
nothing was eligible), shown in the session JSON's `snapshot` summary. With no
eligible ref, or no list, the agent file's `model` applies, else the parent's. `[agents.fallbacks]`
uses the same format for an ordered list of fallback refs. A new child's fallback
list is frozen at creation (as `model_fallbacks`, with disconnected refs under
`skipped`) and is ignored when an explicit model is supplied.

`[agents.efforts]` sets the reasoning effort per agent and per model: `[agents.efforts.scout]` with
`"codex/example" = "low"`. A value is a lowercase word of up to 20 characters (`low`, `medium`, `high`, `xhigh` …) and a
ref needs a `provider/` part; a malformed table is refused. A new child with a pool (or fallbacks) freezes the entries
for the refs it can run as `model_efforts` in its snapshot, so a later edit does not move a running child. The effort a
session runs a model with is, in order: the session's own, this entry (`effort_source: "config"`), the agent file's
`effort`, the provider's default. A fallback model switches to its own entry (else the agent's or provider's default)
rather than inheriting the failed model's effort. Settings › Agents › name shows each model's effort next to its
odds. Open the effort picker to choose a catalog-listed level or clear the override; ←/→ also steps through the choices.
The default identifies an agent-file effort when present, otherwise the model default. Models with no listed levels have
no control unless an existing override can be cleared. Onboarding offers the same per-agent, per-model choice after a
model is selected; changes apply to new children.
After retries, a failed request can switch to the next fallback only before any
response stream event; partial responses are never replayed automatically. The
switch and a notice in the model's context are visible, and the new model remains
the child's model. Both clients edit both lists on the Settings → Agents page.
While an agent with the `session` tool (`orchestrate`) has delegates (scout, quick, build) with no pool and no
`model` in their file, that page and the agent picker warn that they would run on the orchestrator's model, and
`nexus doctor` warns too. `nexus doctor` also reports pool or fallback keys that name no agent (such as `plan`, removed
on 2026-11-30); Core ignores them.

## Settings layout

Both clients draw Settings as one two-pane dialog: a search field, the section
rail on the left, and the selected section on the right. The manifest fixes the
section order. The dialog is larger than other modals (TUI: 120 cells and up to
90% of the height; NSH: 960 px and about 89% of the window). The selected page
starts with the section's title and its manifest `note`; every row shows its label
and value on one line and its manifest `note` beneath, with space (TUI: a blank
line; NSH: padding and a divider) between rows. Every Settings section and row has
a `note` written for users: what it does, the choices, the default and when a
change applies. A long section note wraps; a wrapping chip set (Tools' available
tools) takes its own line under the label. On desktop, Appearance groups its rows under Display,
Workspace and timeline, and Sessions; the shared manifest defines the group boundaries. The phone's grouped
Settings list is unchanged. The TUI moves with ↑/↓ inside a pane, Enter or → to leave the
rail, ←/→ to change a value, and Esc to step back to the rail and then close;
Tab swaps panes. NSH uses the same rail and content pane with the pointer and
keyboard focus.

Rows that cannot be changed are not shipped in the manifest. There is no Skills
section, no custom-provider action and no dictation engine/language choice yet. The
Providers, Agents and MCP sections render their content in the right pane (`page = true`)
rather than opening a separate screen.

- **Providers** lists every provider from `GET /api/provider` with its state
  (connected, `using $KEY` when the key comes from the environment, the model
  count, unverified). Each provider row opens a detail modal with one action
  per method in `methods`: `Sign in with browser` (Codex: the daemon listens on
  `127.0.0.1:1455` and the client opens the URL), `Sign in with a device code`
  (the link and code are separate actions: Enter or a click opens the link;
  Enter or Copy copies the code), `Sign in with Claude Code` and
  `Use the local server`. Add API key opens a masked field, Disconnect warns
  when agent model lists name the provider. The row says `sign-in pending ·
  open`; the modal waits for authorization without blocking Settings. Rune keeps an entered key in the
  masked field if Core rejects it, and its rows and modal show the same `using $KEY`, model count,
  API-key, unverified and key-hint details as NSH and the TUI. Refresh
  models re-reads the catalog.
- **Agents** has "Default agent for new sessions" (`defaults.agent`) and "Default
  effort" (`defaults.effort`), then one line per agent that can run as a
  subagent, summarising its models (`parent's model`, one ref, or `3 models ·
  2 fallbacks · 1 skipped`). Selecting one opens its detail pane (Settings ›
  Agents › name): its Models, each with its real odds over connected providers,
  and its ordered Fallbacks. Rune shows connected-provider odds and skipped models in agent details;
  its effort picker names the agent-file default when set, and adjacent controls or left/right on the focused
  effort label step through levels. Built-in agent controls customize or reset a copy through Core.
- **MCP** lists the servers (every project's, then this project's) with their state, and opens
  one in a detail modal. *Add a remote server* asks for an address only (*Add to this project* writes
  `.mcp.json`); a server that uses OAuth has **Sign in** (Core hands the link to the client, which opens it).
  Rune's project-scoped add, toggle and remove requests and its OAuth link display are covered by fake-Core headless tests.
  The detail also has *Add a header* (`Name: value`, masked while typed), *Switch off/on*, *Restart* and *Remove*
  (confirmed). Below the list sit the two `[mcp]` rows. See [mcp.md](mcp.md#managing-servers). Desktop and
  web only: the phone's Settings tab does not show it.
- **Tools** keeps one "Default permission" choice for new sessions, labelled
  with the tools it actually governs (`bash`, `web_search`, `web_fetch`, `firecrawl`;
  read-only and file tools never ask), and one grid of the tools available to a
  new session. The TUI highlights one chip and ←/→ choose, Enter toggles; NSH
  toggles each chip directly. Both write `tools.disabled`. Below the grid, both
  clients show the web search service's state and a **Start web search** row
  (below), and a **ripgrep** status row: `ripgrep <version> · <path>` when Core
  finds it, or `Not installed · using the slower built-in search` with a
  **Copy install command** row (the package-manager command Core chose for its
  machine) only while it is missing. The row refreshes when Settings opens; see
  [tools.md](tools.md#grep-glob) for lookup and engine differences. Tools is not
  in the phone Settings list.

`GET /api/config` returns `{revision, values, defaults, schema, errors}`.
`PATCH /api/config` accepts `{expected_revision, set: {"defaults.effort":
"high"}, unset: []}`. Stale revisions return 409. Daemon patches are
serialized, preserve comments, and replace the file atomically using a private
temporary file. `config.changed` announces writes and outside edits detected
by the daemon's two-second poll. Both clients reload Settings on that event.
Shared `ui.detail` (`low`, `medium`, `high`), `ui.time_format` and `ui.reduced_motion` are
read and written by both clients. `ui.time_format` (`24h` default, `12h`, `system`) sets how both clients show clock times (`18:03` or `6:03 PM`); `system` follows the OS (Rune uses the macOS locale's preferred hour cycle, or `Intl` in the browser; the TUI uses macOS `AppleICUForce12HourTime`) and falls back to 24h when unknown. Ages such as `3h` are unchanged. `ui.onboarded` (boolean, default `false`) says the first-run tour ([plan 52](../plans/README.md) (archived in git history)) was finished or skipped: both desktop clients open it while it is `false` and write `true`, so it runs once per Nexus home. `ui.favorite_models` (list of `provider/model`) holds the
model picker's favorites, which both pickers list first, even while filtering. Client layout preferences remain local.

`links.open_in` stores the shared default for timeline links: `nexus` (default) or `system`. Clients must implement this preference; adding the setting to Core does not by itself change link behavior.

`[tools.permission]` holds permission rules, `"bash(git push*)" = "deny"`; see
[tools.md](tools.md#permission-rules). Rules that do not parse are listed in `errors`
and skipped, and the others still apply.

`[web]` configures the web tools: `search_url` (default
`http://127.0.0.1:18765/search`, the local SearXNG; any http(s)
SearXNG `/search` endpoint works) and `fetch_timeout_s` (default 15, 1 to 60;
a call may ask for less, never more than 20). The web tools read these on each
call. Neither client has a Settings row for these two values yet; the Tools
section's search row starts the service but does not edit `[web]`.

Core manages the local SearXNG behind `search_url`: whenever Core runs it starts the local service in the background
and health-checks it, without blocking startup. Settings › Tools shows its state and a Start row in both clients,
and the first-run tour's Web search step starts it in the background (TUI today; the NSH step is not wired yet).
`nexus search status` and `nexus search start` do the same from a shell. Core uses Apple `container` when installed,
else Docker, with a pinned image published on loopback only. The packaged `nexus/search/settings.yml` is copied once
to `$NEXUS10_HOME/search/searxng/settings.yml` (later edits are kept); a generated `SEARXNG_SECRET` lives in a 0600
`.env` beside it, where `SEARXNG_IMAGE` overrides the image. A non-loopback `search_url` (the user's own server),
a loopback URL without a port, a missing packaged settings file or no container runtime is reported as unavailable
instead of started; a non-local URL is never launched by Core. A failed startup is logged and reported in the service
status and in `web_search`'s failure message. The `nexus-search/` folder remains the manual Docker Compose or Apple
`container` setup.

`nexus mcp add|list|remove|login|logout|restart` manages servers through the running daemon ([mcp.md](mcp.md#managing-servers)).
`nexus config import-mcp <path>` imports `servers`, `mcpServers`, `mcp` and
`context_servers` maps into `[mcp.servers.<name>]`, refusing duplicate names.
Entries retain their source dialect and are read by the MCP manager ([mcp.md](mcp.md)); no server is offered by default (browser-use runs the `browser_exec` and `browser_screenshot` tools, not an MCP entry). The config API
exposes these entries with environment values, headers and credential fields
masked. PATCH of `mcp.servers` restores unchanged `********` placeholders from
the existing file. Importing configuration does not start an MCP server.

Provider credentials remain in the auth store. `POST /api/provider/{id}/login`
starts asynchronous device sign-in; `GET` on that path reports status and
`provider.login` events carry instructions and completion. OpenCode accepts
`{api_key}`. `DELETE` cancels a pending flow and signs out. Credentials never
appear in login events.

## `[context]` settings

`handoff_percent` (integer 0 to 100, default 80): after a completed turn leaves a root session at least this full,
Core continues in a new session from a handoff summary (docs/api.md, "Handoff, titles and `/btw`"). 0 turns it off.

`child_handoff_tokens` (integer, default 350000): after a step's tool results are appended (before the next request) or a completed turn leaves a named child
(depth 1 or 2, never a fork) with at least this many input tokens in its newest measured request, Core ends the turn
and continues it in a new child session from a handoff summary. `child_handoff_percent` (integer 0 to 100, default 60): the same for the share of the child's
model context window. The child hands off when either limit is reached first; 0 turns that limit off. Roots keep using
`handoff_percent`.

`handoff_tail_turns` (integer, default 3) and `handoff_tail_tokens` (integer, default 20000): a handoff carries
recent units of the old session verbatim after the summary, up to this many turns touched or this many estimated
tokens, whichever comes first; a unit is a user message, or an assistant message with all its tool results, so a
partial oldest turn is allowed and reasoning is dropped. Only when the very last unit alone exceeds the token limit
is nothing carried. `0` in either key disables the carried tail (docs/api.md, "Handoff, titles and `/btw`").

`title_models` (list of `provider/model`, default `copilot/gpt-6-luna`, then `codex/gpt-6-luna`): tried in order to
write a session title. If none answers (each gets 20 s) the first words of the first message stay as the title.

## `[sessions]` settings

`auto_archive_idle_seconds` (integer 0 to 315360000, default 3600): the daemon
archives a root session and its whole tree after no session in that tree has
had activity for this long. `0` disables automatic archiving. The value is read
on every sweep (about once a minute), so a config edit applies without a
restart. A tree stays unarchived while any session in it is running a turn,
waiting for an approval or question, holding pending input or running a
background bash job. Archiving is the ordinary transition: nothing is stopped
or deleted, and archived trees are shown by the clients' archived filter
([daemon.md](daemon.md#session-archiving)).

`keep_cache_warm` (boolean, default true): while an Anthropic session waits, Core resends its last real
main-loop request with zero output to keep the prompt cache warm. It applies while a turn is blocked in a
tool call and while an ended turn still has running `wait: false` children that will notify it; a refresh
adds nothing to the session's history or timeline and only its usage is added to the session ledger.
Refresh cadence, eligibility and stop conditions are in
[llm-providers.md](llm-providers.md#claude-direct-experimental). `false` stops both new warming and any scheduled
refresh. Non-Anthropic providers ignore it.

## `[automations]` settings

`enabled` (boolean, default true): run automations ([automations.md](automations.md)); `false` stops every scheduled
check and keeps the files and their state. `check_model` (provider/model, default empty): the model for plain-words
conditions and `batch: auto` when a file names none; empty tries each `[context] title_models` entry in turn. Both are
read on every scheduler tick.

## `[tickets]` settings

`tool` (boolean, default true): offer the `ticket` control tool to new sessions ([tickets.md](tickets.md#the-ticket-tool));
`false` leaves it out of new sessions. Existing sessions keep their frozen tools, and there is no client setting.

## `[mcp]` settings

`full_definitions` (boolean, default false) and `max_listed_tools` (integer 1 to 1000, default
25) choose how a **new** session lists MCP tools in its context; running sessions keep theirs
([mcp.md](mcp.md#what-the-model-sees)). Rune's limit field saves on Enter or Save, rounding and
clamping the value to 1–1000. Servers are `[mcp.servers.<name>]` tables.

## `[manager]` settings

The Manager ([manager.md](manager.md)) is off until its soak passes.

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `false` | allow the Manager call; `POST /api/manager/start` is `409 manager_disabled` while off |
| `mode` | `"duplex"` | the voice front end: `duplex` (self-hosted Nexus Full Duplex), `live` (GPT-Live over the ChatGPT sign-in) or `cascade` (Core's local STT/TTS); legacy `pipeline` resolves to `duplex` (see [manager.md](manager.md)) |
| `cascade_url`, `cascade_model` | `http://100.96.162.55:8081/v1` / `/Users/santa/repos/voice-cascade-bench/minicpm5-mlx` | OpenAI-compatible base URL and model id for Core's cascade voice. The default is MiniCPM5-15B-A2.5B on mlx-vlm, the only model kept on hamming (Loyal, Inkling 2 Mini and the DSpark drafter were tried and removed, plan 91) |
| `cascade_backend` | `"mlx"` | cascade LLM backend: `mlx` (mlx-vlm MiniCPM5-15B-A2.5B: extra-body params, optional `reasoning_effort`, result prefetch via `/chat/completions`) or `llamacpp` (any llama-server model: `chat_template_kwargs`/`cache_prompt`, `/apply-template` + `/completion` prefills) |
| `cascade_reasoning_effort` | `""` | top-level `reasoning_effort` sent to the mlx cascade backend; empty string omits it (default). Values: `none`, `minimal`, `low`, `medium`, `high`, `xhigh` or `max` |
| `cascade_extra_body` | `{ enable_thinking = false, temperature = 0.7, top_p = 0.8, top_k = 20, presence_penalty = 1.5 }` | table merged into every mlx cascade request (replies, result prefetch and compaction summaries); the default is MiniCPM5's non-thinking card sampling |
| `cascade_context_tokens` | `16384` | cascade voice context budget in tokens (1024 to 262144); past 75% the oldest turns are summarised, then dropped only if the summary call fails |
| `model` | `"copilot/gpt-6-luna"` | the primary model the Manager runs on, a `provider/model` ref. An exception to "no default model" ([models.md](models.md)): when it cannot run, the Manager tries `fallback_model` first and otherwise fails visibly (`manager.state.error`) |
| `fallback_model` | `"codex/gpt-6-luna"` | the model the Manager continues on when `model` fails before any reply, a `provider/model` ref; `""` disables the fallback. Skipped when equal to `model`, when its account is not signed in or lacks the model, or when its provider's Manager privacy notice is not accepted (missing fallback consent never blocks a call or turn). Changes apply at the next turn, including an open episode, without changing its frozen prompt or tools |
| `idle_episode_minutes` | `30` | a new episode (and recap) after this many idle minutes, 1 to 1440 |
| `max_episode_tokens` | `24000` | a new episode once the current one passes this many tokens, 2000 to 200000 |
| `proactive` | `"attention"` | retired; accepted and ignored. The Manager no longer speaks unprompted ([manager.md](manager.md#pull-no-unprompted-speech-or-cards)) |
| `proactive_interval_seconds` | `20` | retired; accepted and ignored |
| `approvals` | `"spoken"` | `spoken`: a spoken yes is enough, within the guards of manager.md section 9 |
| `talk` | `"tap"` | tap to talk; hands-free comes later |

There is no `stage` setting. The Manager's prompt and tool catalog are code and cannot be extended from a file.

## `[workers]` settings

External workers ([external-workers.md](external-workers.md)) run child sessions on the Antigravity ACP CLI.
User config only; a project file cannot set this. It is off by default and is not probed while off.

| Key | Default | Meaning |
| --- | --- | --- |
| `antigravity` | `false` | list `agy/…` models for subagent pools and run them on the `agy` CLI |

The old `[zmx]` table remains an alias. Legacy `claude_backend` values are accepted from existing files but ignored;
new writes selecting the PTY are rejected. Claude models use the direct Messages provider. Google's terms for
this use are not verified; Settings › External workers says so.

## ripgrep

There is no `rg` config key or on/off switch: `grep` always prefers ripgrep when Core finds it (every
call checks `PATH`, then `$HOMEBREW_PREFIX/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin`,
`~/.cargo/bin`). `GET /api/services` reports the `ripgrep` row (`found`, `path`, `version`,
`install_command`), with the version cached by path and modification time and probed off the event
loop. Settings › Tools shows it and copies the install command; Core never runs a package manager.

## `[web]`

`search_url` is the SearXNG endpoint `web_search` calls (default
`http://127.0.0.1:18765/search`). Settings → Tools shows whether it answers and can
start the local container when the URL is a local address
(`GET /api/search/service`, `POST /api/search/service/start`; see
[tools.md](tools.md#web_search) for the packaged settings and supported runtimes).
Core never starts it on its own.

## `[pwa]`

`enabled` (default `false`; Settings → Tools → **Phone app (PWA)**) lets Core supervise the Rune phone host:
build `nexus-rune/dist-pwa` when stale, serve it on loopback, and publish it through Tailscale HTTPS. Turning it
off stops the host and removes the Tailscale serve entry Core created. The services API reports the state and URL
as the `pwa` row, and `pwa.changed` announces changes. See
[development.md](development.md#phone-pwa) and [api.md](api.md#events).

## `[browser]`

`engine` (default `auto`) chooses the agent's Nexus browser: `auto` uses the CEF
`nexus-browser-engine` when installed, then Chrome for Testing, then a system Chrome/Chromium/Edge; `cef`,
`chrome-for-testing` and `system` select one explicitly. `cef` provides Rune's live pane and the browser window;
the other engines use the screenshot/status path. An explicit engine that is not installed fails with a clear error
and does not fall back. Core reads the setting at every browser call; `nexus browser init --engine cef|chrome-for-testing`
installs one engine. The user's own browser (`browser: "user"`) is a separate mode, never an
engine. See [components.md](components.md#browser-engines-are-part-of-the-composition).
`always_allow_user` (default `false`) lets sessions use the selected real browser (`browser: "user"`)
without asking. Otherwise the call asks with its reason once per session. `user_browser` chooses a detected
brand or `Custom`; the custom choice uses `user_browser_path` and `user_browser_profile`. Nexus's own browser
(`browser: "nexus"`) needs no permission. The old `always_allow_chrome` and `use_my_chrome` values are read
as `always_allow_user` when the new key is absent; the file is not rewritten. `show_window` (default
`false`; Settings > Browser > Show browser window): off, the Nexus browser is headed and
minimised on a display host (headless on a displayless one); on, the window is restored at
launch. All sessions share one Nexus browser process (and one Chrome process), so only one of each is ever
launched. Core reads both settings at every browser call; a `show_window` change replaces the running Nexus
browser at its next call.
A session's tabs close when it ends or idles for 10 minutes, and the browser process quits
after 10 minutes of no browser use ([tools.md](tools.md#browser-tools)). Nexus downloads only
Nexus Chromium, and only on explicit consent; a browser tool call never downloads anything.
Settings > Browser also shows whether the browser tools can run on this machine
(`GET /api/browser`); a `user` call also needs the selected Chromium browser installed and Chrome's
remote debugging switch, which Nexus cannot read, on.

## `[voice]` and `[speech]`

`stt_model` selects the STT engine by repo id: default
`mlx-community/cohere-transcribe-2.0-nano-8bit` on macOS arm64 (Cohere MLX) and
`moondream/parakeet-redux` on other supported platforms (Parakeet Photon; an explicit
Parakeet setting also keeps working on a Mac). `tts_model` defaults to
`gradium/phonon-40m-en`. Both are `owner/name` Hugging Face repos, edited in both clients
from Settings → Voice and speech. Downloads still need an explicit consent call
([voice.md](voice.md)).

`[speech] voice` is the assistant's voice: `default` (the model's built-in voice) or one of the English
Phonon voices (`nexus-core/nexus/voice/voices.py`, for example `Easton` or `Harper`). It applies to read-aloud
answers and to the Manager's cascade voice, and a voice's small file is fetched from `gradium/phonon-voices` the
first time it is used. Settings → Voice and speech → Assistant voice changes it; Test the assistant voice plays
a made-up sentence in it.

Command hooks are `[[hooks.<Event>]]` tables in the same file. They are not
schema paths: a bad entry is listed in `errors` and skipped ([hooks.md](hooks.md)).

## `[wake]` settings

`acknowledgements` (list of strings, default `["Yes?", "Mm-hm?", "I'm here.", "Go ahead."]`):
short phrases Core speaks right after a wake detection, one picked at random and avoiding an
immediate repeat. Settings shows it as a comma-separated line in both clients. Entries are
trimmed, empty entries dropped, and the list is capped at 10 phrases of 40 characters each; an
empty list turns the acknowledgement off ([voice.md](voice.md#wake-word)).

## Project `[checks]`

<a id="project-checks"></a>
`<project>/.nexus/config.toml` can name the project's own checks, for [turn checks](api.md#checks):

```toml
[checks]
smoke = "./scripts/smoke.sh"
e2e = "uv run python -m e2e"
```

A command whose words start with a prefix is recorded as a `custom` check of that name, ahead of the built-in
recogniser. The entries are only compared with commands, never run. As with project MCP files, the file is trusted
project configuration and is read without a prompt. Other keys in the file are not read.

## Language servers (`[lsp]`)

Code lookups through language servers ([plan 16](../plans/complete/25-release/16-lsp-kernel.md)) are **off by default**
(`enabled = false`) until the 0.25 trial. While off, Core starts no language server and no file watcher. Only the
user's own `$NEXUS10_HOME/config.toml` may name a server command; `[lsp]` in project files is ignored, and an
executable located inside the project root is refused even when it is on `PATH`. Nexus never installs a server.
Switching a server or all of LSP off stops the affected processes. `PATCH /api/lsp/{language}` ([api.md](api.md))
changes one language's `enabled` without touching anything else in the file, and `nexus doctor` lists the same
rows as `GET /api/lsp`.

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `false` | run language servers for `code`-kernel lookups |
| `idle_minutes` | `10` | stop a server after this many idle minutes (Rust defaults to 5 when the key is unchanged) |
| `max_servers` | `6` | most server processes at once; starting another stops the least recently used idle one |
| `max_memory_mb` | a quarter of the machine's memory | before a start, stop LRU idle servers while the whole process groups' RSS is above this; a busy server is never evicted, and one server larger than the budget may still run alone |

Built-in languages are Python (`ty server`, markers `ty.toml`/`pyproject.toml`, `.py`/`.pyi`) and Rust
(`rust-analyzer`, Cargo workspace root, `.rs`). A user entry adds a language or overrides a built-in one:

```toml
[lsp.servers.python]
enabled = true
command = ["ty", "server"]
extensions = [".py", ".pyi"]
root_markers = ["ty.toml", "pyproject.toml"]
initialization_options = {}
settings = {}
env = {}
ready = "immediate"        # or "server_status" (rust-analyzer), "progress"
```

Commands are looked up through the same paths as ripgrep, then `--version` is checked. Rust asks
`rustup which rust-analyzer` and treats failure as not installed. Rust runs with build scripts, proc macros and
check-on-save off; `cargo.extraArgs = ["--locked"]` keeps `cargo metadata` from rewriting `Cargo.lock` (a stale
lockfile is left unchanged).
A Python Git worktree without its own `.venv` uses the main checkout's `.venv` (`VIRTUAL_ENV` and `PATH`).
`ready` chooses when a server counts as ready: immediately, on rust-analyzer's `experimental/serverStatus`
quiescent `ok`, or when a `$/progress` cycle ends; after 20 seconds (or the caller's wait) a still-starting server
reports `indexing` instead of `ok`.
