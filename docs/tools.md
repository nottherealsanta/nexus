# Tools

For the output-volume measurements and proposed changes, see [Tool output efficiency](tool-output-efficiency.md).

`nexus/tools/` holds the twelve task tools (read, grep, glob, bash, edit,
patch, write, web_search, web_fetch, firecrawl, ask, code) and the two companion tools for background bash. They act on the workspace, except `ask`, which asks the user a
question and returns the answer as data. Changing Nexus itself (session,
workspace, worktree, model) is never a task tool; it is the control plane
(PLAN.md, "Task tools vs. control"). The workspace controls in this document are
control tools: they are defined in `nexus/workspace.py`, executed by the daemon,
and are not part of `DEFAULT_TOOLS` or `nexus/tools/`.

`DEFAULT_TOOLS = (read, grep, glob, bash, edit, patch, write, web_search, web_fetch, firecrawl, ask, code)`.
The [terminal dock authority boundary](terminals.md#agent-control-boundary)
keeps the dock user-only: `bash`, foreground or background, never creates a terminal
resource and the agent has no raw keystroke access.

`BASH_JOB_TOOLS = (bash_output, bash_kill)` is granted with `bash` (unless
disabled individually), because a background command needs a way to be read and
stopped. Agents may also name a job tool explicitly; disabling `bash` removes
the automatic pair. A `Tool` is a `ToolSpec` (name, description and JSON schema,
what the model sees) plus `async run(args, ctx)` that returns text or raises
`ToolError`. The spec is the only place a tool is described: the system prompt
does not list tools, so each tool is described once, in the request, and a
disabled tool is described nowhere. `ToolContext` holds the `workspace` path, the model call id, the session's file
guard and whether the result is model-visible.

| File | Role |
| --- | --- |
| `tools/base.py` | `Tool`, `ToolContext`, `ToolError`, `resolve()`, `clip()` |
| `tools/read.py`, `bash.py`, `edit.py`, `patch.py`, `write.py` | Workspace tools |
| `tools/web_search.py`, `web_fetch.py`, `_html_markdown.py`, `net.py`; `searchservice.py` | Web tools, the HTML-to-Markdown converter, the public-only HTTP client, and the status and start of the local SearXNG |
| `tools/firecrawl.py`, `firecrawl.py` | The `firecrawl` tool, and the process and HTTP client of the local Firecrawl binary installed from its own release |
| `tools/grep.py`, `glob.py`, `walk.py`, `_grep_scan.py` | Search tools, the shared walk and the fallback scan worker |
| `tools/ask.py`, `questions.py` | `ask` spec and the validated question/reply contract |
| `tools/code.py`, `kernels.py` | Code spec and daemon-owned Monty kernels |
| `bash_jobs.py` | Daemon-owned background bash jobs |
| `workspace.py`, `worktrees.py` | Workspace control tools, directory moves and Git worktree operations |

## Permission rules

`allow`, `ask` or `deny` per tool and per pattern, from
`[tools.permission]` in the config file and from an agent file's `permission:`
map (`nexus/permissions.py`, adapted from old Nexus). A rule is `tool` (every
call) or `tool(pattern)`:

```toml
[tools.permission]
bash = "ask"                       # every command asks, even in an allow session
"bash(git status*)" = "allow"      # except this one: no prompt, even in an ask session
"bash(git push*)" = "deny"         # never runs; the model gets an error naming the rule
"read(*.env)" = "deny"
"edit(src/*)" = "allow"
web_fetch = "ask"
"web_fetch(https://docs.python.org/*)" = "allow"
```

The session's `permission` (`allow` or `ask`, set per new session in Settings)
only decides calls for tools that can ask: `bash`, `web_search`, `web_fetch` and `firecrawl`.
`read`, `grep`, `glob`, `edit`, `patch`, `write`, `code` and `ask` are
auto-approved, so Settings groups the permission choice with those three tools
rather than presenting one switch per tool. A `[tools.permission]` rule can
still make any tool ask or deny it.
The kernel-only [`lsp` function](#the-lsp-function) is auto-approved like `read`.

* **Key.** The pattern is matched against the call's key: `bash`, the command;
  `read`, `grep`, `glob`, `edit`, `patch`, `write`, `lsp`, the path (relative
  to the session directory with `..` and symlinks resolved, or absolute when
  outside it; a missing `grep`/`glob` path is the workspace, `.`); an
  `patch` has one key per file it touches (an `edit(...)` rule governs `patch` too); `web_fetch` and `firecrawl`, the URL without
  credentials, query or fragment and with a lowercased host; `web_search`, the
  query with spaces collapsed. Every other tool has no key, so only a bare
  `tool` rule matches it. `tool` may be a glob (`mcp__github__*`). In a pattern
  `*` matches any characters including `/`, `?` one character, `\` escapes;
  matching is case sensitive.
* **MCP target keys.** An MCP call is matched by the normalized
  `mcp__<server>__<tool>` key. If distinct targets known to the session share
  that key, an `allow` rule cannot say which one was meant: it is ignored and
  the call follows the session's `permission`, an exact-target grant, or asks.
  `deny` and `ask` rules still apply. Details: [mcp.md](mcp.md#what-the-model-sees).
* **Order.** Any matching `deny`, from either source, wins. Otherwise the last
  matching rule in `[tools.permission]` (file order) decides `allow` or `ask`.
  The agent's rules (`ask` and `deny` only) add an `ask`. A call no rule
  matches is decided as before: the session's `permission`, and the tools that
  never ask. For a patch, a `deny` or `ask` pattern matches if *any* file does,
  and an `allow` pattern only if *every* file does.
* **bash.** A compound command (`;`, `&&`, `|`, a newline, `$(…)`, backticks,
  an unclosed quote) is never matched by an `allow` pattern. `deny` and `ask`
  patterns are tested on the whole command and on each part, so
  `"bash(rm -rf*)" = "deny"` also stops `cd build && rm -rf .`.
* **Where it applies.** Every tool call, including calls nested in a `code`
  cell. A denied call is an error result: `bash was refused by permission rule
  `bash(git push*)` (config); do not retry it…`. A rule that made a call ask adds
  `rule` to `permission.asked`.
* **Always asked.** The `automation` tool's `create`, `update`, `resume` and `run`, and `write`, `edit` or `patch`
  into an automations folder, ask every time: in `allow` sessions, over `allow` rules, and a session grant does not
  cover the next call. A `deny` rule still refuses ([automations.md](automations.md#creating-and-changing-automations)).
  An automation's run never has the `automation` tool; it has `notify` instead, which never asks
  ([automations.md](automations.md#notifications)).
  The `ticket` control tool changes only tickets and starts no agent, so it never asks, even under an ask rule; a
  `deny` rule still refuses it ([tickets.md](tickets.md#the-ticket-tool)).
* **Live and frozen.** Config rules are re-read when the file changes, so an
  edit applies to running sessions at their next call. Agent rules are part of
  the session's frozen agent snapshot.
* **Errors.** A rule that does not parse is skipped and listed in the config
  `errors` (`tools.permission: …`); the valid rules still apply, so a typo never
  drops a `deny`. A write through `PATCH /api/config` with a bad rule is
  refused. A bad agent rule makes the agent file invalid (listed in `problems`).
* **Limits.** This is a guard against mistakes, not a sandbox. A rule on `read`
  does not stop `bash` from running `cat`. Rule tables per tool
  (`[tools.permission.bash]`) are not supported, because TOML orders sub-tables
  after plain keys and would change which rule is last.

## Shared rules

**Workspace confinement** (`resolve`). `path` must be a non-empty string.
Relative paths are relative to the workspace. The path is resolved (symlinks
followed) and must be the workspace or inside it, otherwise `ToolError("... is
outside the workspace ...")`. `edit`, `patch` and `write` also accept descendants of `/tmp` and absolute `$TMPDIR`
(after resolving symlinks; `/` is never a scratch root). These are shared locations, **not** private storage. Existing
permission rules still apply, including both ends of a patch move, using absolute keys outside the workspace. File tools
reject unknown options. `file_text` (write), `input` (patch) and `new_str` (edit) alias `content`, `patch` and
`new_string`; passing both forms is an error. The read-only tools `read`, `grep`,
`glob` may reach any path outside the workspace (allowed by default; the key is the absolute path, so
a rule such as `"read(/Users/*)" = "ask"` or `"grep(/Users/*)" = "deny"` gates it). `bash` is
not sandboxed: it starts in the workspace but can reach anything the user can
(PLAN.md, known gaps).

**Clipping** (`clip`). Output over 30,000 characters (`MAX_OUTPUT_CHARS`) keeps
the first and last 15,000 and puts this line between them:
`[… clipped N of TOTAL characters …]`. Clipping is stated in the output the model
sees, never silent.

**Errors.** `ToolError` text goes back to the model as an error result. See
[loop.md](loop.md#tool-execution) for the other exceptions the loop catches.

**Control tools (`session`, `fork`).** The `session` tool's `agent` enum is the calling
agent's allowlist: an agent file's `delegates` list, or every sub-agent-eligible agent
when it has none (`build` lists `[quick, scout]`; `orchestrate` uses the default).
Control tools are exposed by depth when the session is created and frozen in its
snapshot: depth 0 gets the agent's grant and the `ticket` tool; depth 1 (a `build` child) gets `session` and
`fork` (plus `message_session` and the listing/inspecting tools) when its agent grants
them, never `automation`; depth 2 and forks get none. `fork {prompt, wait?, title?,
max_steps?}` is read-only, defaults to 16 steps in total (the final no-tool report step
included), rejects `max_steps` outside 1-16, and clips its report at 4,000 characters
with a notice; named children keep the 30,000-character limit.
`session {agent, prompt, wait?, share_kernel?, title?, directory?}` accepts `share_kernel: true` with
`wait: true` to give the sub agent the caller's `code` kernel so it works on the caller's variables;
it is refused when `wait` is false or the caller has no `code` tool. `directory` (absolute, `~`, or
relative to the parent's directory) must be an existing directory that is not being removed; the
child starts there, keeps the parent's project (agents, config) and reads its instruction file and
snapshot from that directory. Omitted, the child starts in the parent's directory. `fork` does not
take `directory`. The descriptions tell the
model to read files with `read` and search with `grep`/`glob` (not `cat`/`head`/`tail`/`sed -n`),
start git review with `git diff --stat`, use quiet test/build flags and search stored output in
`outputs`, read `fork` as a short read-only task with the caller's context, and give a fresh sub agent
a complete short task.

**Approval.** Tools do not ask for permission. The loop calls an `approve` callback before each
call ([loop.md](loop.md#approval)). The daemon auto-approves `read`, `bash_output`,
`bash_kill`, `ask`, `edit`, `write`, the outer `code` call, the `session`, `fork`,
`message_session`, `escalate` and `ticket` control tools and every workspace control tool; `edit` and `write`
are approval-free inside the session directory by fixed policy, with no setting
to change that. `bash` (including `background`) still asks unless the session's
permission is `allow` (`--yes`), which is the default for new sessions. `ask`
is not an approval: its answers are data for the model, never a grant. Path confinement still applies to
every in-directory edit. Activation and moving do not ask a question. [Permission rules](#permission-rules)
can make any of these ask or refuse, and let `bash` or the web tools run without asking.

<a id="file-mutations"></a>
**File mutations.** There is no read-before-edit guard (Nexus 0.10 dropped it, as opencode and pi have none; ledger
2026-11-03). `edit`, `patch` and `write` act on the file as it is on disk: an edit that does not match says so, and the
model reads again. All Nexus file mutations in one daemon are serialized by one in-process lock (`Runtime.file_lock`,
passed to tools as `ToolContext.file_lock`). A multi-file patch validates every affected file before writing any.
New-file writes use exclusive creation so a destination appearing at write time is not overwritten. Replacement edits
preserve existing newline bytes. The `read` tool records nothing; the old `file_observation` table is dropped.
The one guard is optional and stateless: an `edit` with `version` + `lines` carries the file version the model read
(`read`'s first line, `[version abcdef]`: the first 6 hex digits of SHA-256 over the whole file's bytes, computed on
every read and never stored) and is rejected, under the file lock, if the file's current version differs
([edit](#edit)). **UI-only diff (approved 2026-12-02, plan 60):** a successful `version` + `lines` edit records the exact
unified diff of the changed lines as `ToolResult.diff`, and a successful `patch` records one unified diff per file
([patch](#patch-apply_patch-format)). Both are for clients and the inspector only. They are never sent to the model in
any provider request (the model gets the one-line result), which is a narrow, approved exception to the rule that the
UI shows nothing the model does not have; for the edit the version check proves the removed lines are what the model
read. See [stream-events.md](stream-events.md) and [api.md](api.md#tool-result-diff).
**Repeated reads (plan 89 W1.4).** After a model-visible `read` runs, the runtime (`nexus/read_repeat.py`) replaces the body
with `[version a1b2c3] unchanged since your read at call call_42; content omitted (same lines 1–400 of 920)` when a full
earlier `read` result still in the session's live messages (a fork's inherited context counts; a handoff's new session
does not) has the same resolved path, `[version …]` and normalized `offset`/`limit`. Errors, images, directory listings,
clipped results and different ranges always return full content, and `read` inside `code` is unchanged.

The Files tab, the editor and the Git actions are user surfaces, not task tools: they use the file routes in [api.md](api.md#project-files-and-git), and no task or control tool reaches the Git action route ([daemon.md](daemon.md#files-git-and-the-editor-desktop-and-web-only)).

**Enforcement boundary.** This protects the `edit` and `write` tools, direct and
nested. Unrestricted `bash` can still write files without those tools, so the
invariant is not a filesystem sandbox; full enforcement needs a sandbox or
restricted command execution (PLAN.md, known gaps). External processes can also
change a file between the in-process check and the write; the hash detects a
change up to that point, but the lock does not control other processes.

**Session snapshot.** Each session stores the names, descriptions and JSON schemas
of the tools it was created with ([agents.md](agents.md#session-snapshots)).
Execution is rebound by name through the registry on each turn. A tool disabled
at creation is absent from the stored definitions, the provider request and the
system prompt. A later switch removes or adds the definition for subsequent
turns and appends a visible `[Nexus notice: tool availability changed]` message;
the frozen system prompt is not rewritten, and a running call keeps the tools it
started with. Explicit updates are rebound before each subsequent model/tool
call, including calls later in the same turn. Nested code cells see exactly the effective task tools, so a
disabled tool is not callable there either.

## Workspace control tools

New sessions start with `change_session_directory` and `worktree` in their
request schemas. They are control tools, never task tools, and they never ask
for approval or an `ask` question.

| Tool | Arguments | Effect |
| --- | --- | --- |
| `change_session_directory` | `directory` | Move where this session's tools run |
| `worktree` | `action` (`list`/`create`/`delete`), `path?`, `branch?`, `base?` | List, create or delete Git worktrees |

### Availability and older sessions

- Both controls are present from the first request of new root and child sessions,
  including sessions started in a worktree. An agent's task-tool list does not grant
  or remove them; `disabled_tools` can switch either off individually.
- Existing sessions keep their frozen tool definitions. Older snapshots that
  contain `expose_workspace_tools` can still call it to activate the controls;
  the `POST /api/session/{id}/workspace-tools` endpoint also activates them for
  older sessions. Activation is idempotent and never rewrites the frozen prompt.
- Control tools, including the legacy entry point, are not bound inside `code`
  (`agents.NEXUS_CONTROL_TOOLS`).

## Browser tools

`browser_exec` and `browser_screenshot` give the model a real browser. They are
ordinary grantable tools, like `bash` or `web_fetch`: an agent without a `tools`
list (such as `build`) has them, and an agent with a list has them only if it names
them (`scout` does). `disabled_tools` switches either off. They run on upstream
browser-use (pinned `browser-use[cli]==1.0.2`, started with `uvx`; see
`nexus/browser.py`), which is not an MCP server in
Settings. browser-use's other tools (`browser_login` for its cloud, and
`browser_feedback`, which reports to its team) are not offered.

| Tool | Arguments | Effect |
| --- | --- | --- |
| `browser_exec` | `code`, `browser?`, `reason?` | Run Python that drives the browser (`new_tab`, `goto_url`, `page_info`, `click_at_xy`, `type_text`, `js`, `cdp`, …); the namespace persists, one per browser |
| `browser_screenshot` | `full?`, `max_dim?`, `browser?`, `reason?` | The current page as an image (saved as an artifact and sent to the model). No side exceeds 1800 px: `max_dim` defaults to 1200 for new sessions (older definitions retain 1800) and larger values are clamped, because Anthropic rejects images over 2000 px once a request has more than 20 |

`browser` is `"nexus"` (default) or `"user"`; `reason` is required when it is `"user"`. Both are declared in the
frozen definitions from the start: the schemas never change in a session, and whether a `user` call is allowed is
checked when it runs (the prefix rule in [AGENTS.md](../AGENTS.md)).

The browser requirements response includes `user_browsers`, an inventory of installed Chromium-family browsers.
Settings selects one of these or a custom executable and user-data directory. The browser must already be running with
remote debugging enabled; Nexus attaches to its DevToolsActivePort and does not launch a separate profile.
Google documents the [Chrome 144+ remote-debugging toggle and consent prompt](https://developer.chrome.com/blog/chrome-devtools-mcp-debug-your-browser-session).
[Microsoft's Edge DevTools MCP guide](https://learn.microsoft.com/en-us/microsoft-edge/web-ai/devtools-mcp-server)
describes Edge remote debugging. [Brave's flag reference](https://support.brave.app/hc/en-us/articles/360044860011-How-Do-I-Use-Command-Line-Flags-in-Brave)
documents debugging flags, not a confirmed default-profile toggle. The equivalent flows for Brave, Chromium, Arc,
Vivaldi and Opera are unverified; their inspect URLs are suggestions, not verified instructions.

`browser_exec` also provides `show_browser()` and `hide_browser()` (Nexus browser only, installed with the namespace's
other helpers): they restore or minimise the window on the current page, like `POST /api/browser/show` / `hide`, and
are a clear no-op when the browser is headless. The tool description tells the agent to call `show_browser()` when the
user asks to open, show or look at something, or would benefit from seeing it; otherwise it keeps working minimised.
When a call opens or navigates a page while the window is minimised, its result ends with
`[Nexus: the browser window is minimized; call show_browser() if the user wants to see this page]` (once per page,
never when the window is visible or headless), so sessions whose tool description was frozen before this helper
existed learn it too.

- **Phone and device emulation is a separate hidden browser.** The visible Nexus browser always stays desktop. Device
  metrics, touch, emulated media and safe-area overrides set on it are cleared after every `browser_exec` call; when a
  call did set one, its result ends with `[Nexus notice: device emulation reset] …` and names the phone helper. For a
  phone layout use `new_phone_tab(url, device="iphone"|"android", width=?, height=?, scale=?)` (iPhone 390×844 @3,
  Android 412×915 @2.625; width/height override the preset). It launches a second headless Chromium lazily on its own
  temporary profile (never the persistent Nexus profile, no extension, never shown), opens the page there and points
  the same helpers (`js`, `click_at_xy`, `type_text`, `page_info`, `cdp`, `browser_screenshot`, …) at that tab; the
  choice persists per session across calls. `use_phone()` returns to it, `use_desktop_browser()` returns to the visible
  browser, and `close_phone()` closes the hidden browser. Core also closes it when the session's turn or the session
  ends, and after `PHONE_IDLE_SECONDS` without a browser call (10 minutes), so its Chromium, browser-use daemon and
  profile never leak. Phone tabs are not owned tabs and never appear in `/api/browser/tabs`, the resources view, Show
  or Bring to front.

- **Two browsers in one session.** `nexus` is Nexus's own browser and needs no permission. `user` attaches to the
  selected running browser with its tabs and sign-ins, through its existing remote debugging endpoint. It never
  deliberately falls back to a temporary browser. Each has its own process, lock, namespace and CDP daemon.
- **User-browser permission.** A `user` call needs a non-blank `reason` and always asks unless the session holds
  `browser:user` or `[browser] always_allow_user` is on. A deny rule still wins. The approval is titled
  "Use your browser". A session grant is in memory only; `DELETE …/browser/user` revokes it without closing tabs.
  The old `always_allow_chrome` config value is read as `always_allow_user` unless the new key is present.
- **Which Nexus browser.** `[browser] engine` chooses the agent's browser engine: `auto` (default) keeps the original
  precedence, the CEF `nexus-browser-engine` when installed, then Chrome for Testing, then a system Chrome/Chromium/Edge;
  `cef`, `chrome-for-testing` and `system` select one explicitly (plan 67, user decision 2026-12-08). The engine is
  read at every browser call. An explicit engine that is not installed does not fall back: the browser tool returns a
  clear error naming it and `nexus browser init --engine <name>`, and the rest of the tools still work. `auto` is
  unchanged from before this setting. The user's own browser (`browser: "user"`) is a separate mode, never an engine.
  `NEXUS_BROWSER_ENGINE=<path>` still points at a local CEF build and is the CEF candidate. On macOS with the CEF engine
  installed, Nexus Browser is that engine: see the engine paragraph at the end of this item, the live Rune pane and
  window, and point and comment in the viewer. With Chrome for Testing or a system browser the live pane and window are
  not available; clients use the existing screenshot/status path, as web, phone and remote clients already do. Core
  launches the browser itself. On a display host it is headed and its first window
  is created in the background and minimised, so launching it does not steal focus; on a
  displayless host it runs `--headless=new`. The Chrome for Testing choice is **Nexus Browser**, a pinned
  Chrome for Testing build (`nexus/browser_install.py`) on the persistent profile
  `$NEXUS10_HOME/browser/profile/`, with the packaged Nexus extension loaded from
  `$NEXUS10_HOME/browser/extension/`. browser-use then attaches over CDP with
  `BU_CDP_URL` and `--cli-mcp`. When `auto` finds no Nexus install, or `system` is selected, Nexus launches a
  system Chrome/Chromium/Edge with the same flags (branded Chrome may ignore `--load-extension`,
  so only the Chrome for Testing install reports `extension: true`).
  Chrome for Testing looks different from your Chrome because it carries a packaged
  indigo-frame/light-toolbar theme
  (`nexus/browser_theme/`, copied to `$NEXUS10_HOME/browser/theme/` and loaded as a second
  `--load-extension`). On macOS Core also makes, once, a branded copy `Nexus Browser.app` beside the verified
  download (renamed executable, `CFBundleName`/`DisplayName`, ad-hoc `codesign`, marker
  `.nexus-browser-prepared`), so the Dock, menu bar, Cmd-Tab and Activity Monitor say "Nexus Browser". The
  original app is never modified; any failure falls back to launching it. An existing install is prepared at
  its next launch with no re-download. On Linux the window class is `NexusBrowser`; Windows keeps Chrome's name.
  **Show browser window** (`[browser] show_window = true`) restores the window at launch
  instead of minimising it; it is read at every browser call and a change replaces the running Nexus
  browser on its next call. A `browser_exec` result names the browser
  in use. Nexus enables `Emulation.setFocusEmulationEnabled` on every page so clicks and
  typing reach a minimised window. The launcher wrapper `nexus/browser_launch.py`, run as
  `uvx --from 'browser-use[cli]==1.0.2' python browser_launch.py <flag>`, also defaults
  `Browser(headless=...)` from `NEXUS_BROWSER_HEADLESS=1|0` and disables browser-use's
  automatic Playwright Chromium download. `[browser] use_my_chrome` is gone as a mode switch; a config file
  that has it `true` reads as `always_allow_user = true` ([config.md](config.md#browser)).
  When the selected engine is CEF (or `auto` resolves to it), and `NEXUS_BROWSER_ENGINE` points at the CEF engine binary
  (or `.app`) or `install.sh` / `nexus browser init` has installed the pinned engine under
  `$PREFIX/lib/nexus/browser-engine/<ver>/`, Core launches the engine with
  `--profile $NEXUS10_HOME/browser/profile/`, `--socket $NEXUS10_HOME/run/browser-<id>.sock` (0700 `run/`),
  `NEXUS_BROWSER_CDP_TOKEN`, `NEXUS_BROWSER_VIEWER_TOKEN`, and `NEXUS_BROWSER_MOCK_KEYCHAIN=1` (a profile with
  cookies the engine cannot decrypt, such as the old Chrome for Testing one, makes it run in
  `browser/profile-throwaway/pid-<pid>/`, where Core reads `NexusGatewayPort` too), exposes
  `GET /api/browser/viewer` to local clients, and opens the local viewer when a page is shown
  (`show_browser()` or `POST /api/browser/tabs/{id}/front`) on a display host. A browser page starts
  hidden: a new tab opens neither a Rune tab nor a window. A connected Rune desktop app registers its
  event stream with `POST /api/browser/client`; Core then sends it `browser.open` and Rune opens (and
  focuses) a Browser tab beside the owning session's tab, and no `nexus-rune --browser-window` process
  starts. With no Rune app attached, or after it quits, Core opens `nexus-rune --browser-window` as
  before (unless the user closed the window, until the next show/front). If an engine viewer is already
  attached, or a Rune app is connected, the standalone window is not started. Core finds `nexus-rune`
  through `NEXUS_RUNE_BIN`, `$PREFIX/bin/nexus-rune`, or a checkout's
  `nexus-rune/target/{release,debug}/nexus-rune`, and only uses a binary whose `--browser-window --probe` prints the
  capability line (so an older Rune never opens as the full app). The window shows the Nexus browser's tab strip,
  title/URL, live surface and Close tab; it selects a new tab without taking focus, comes
  forward and selects the tab Core fronts (`POST /api/browser/tabs/{id}/front`, the TUI's `f`), and closing it leaves
  the tabs open. It opens at the top of the right half of the main screen where that fits, else the top-right of the
  work area (macOS placement is best effort). The phone-emulation engine runs on a temp profile with no viewer socket
  or token. `nexus browser init --engine cef|chrome-for-testing` installs only that engine (no fallback), and
  `nexus browser status` reports the selected engine, the resolved engine and whether the live viewer is available;
  `GET /api/browser` carries the same `engine` block.
- **Tab ownership and takeover.** Tabs are owned by (session, browser); a session may own several, in both.
  A tab a session opens is its own. `switch_tab(id)` with the tab id written in the call's code takes a tab over:
  a tab no session owns (yours, or one left behind) is adopted at once; a tab another session owns moves to the
  caller only while that session has no turn running, otherwise the call is refused before anything runs
  ("belongs to another session that is working right now"). The previous owner's timeline gets a short user
  notice, `[Nexus notice: browser tab taken over] …`, which is in its context too. Adopted tabs that nobody
  opened through Nexus are never closed by Nexus; tabs Nexus saw a session open close with whichever session owns
  them when it ends. Detection runs inside `browser_exec`: before each call Core sets, in the browser-use
  namespace, the tab ids owned by other sessions that have a turn running, and its wrapper around `switch_tab`
  (installed once; the agent sees the same `switch_tab`, and no `_nexus*` name is added) raises a clear error for
  them, whatever way the id was found (`list_tabs()`, a variable). The wrapper also records the ids it pinned;
  after the call Core turns them into ownership. A literal id in the code is refused even earlier, before the
  call runs. `switch_tab` is the only pinning helper wrapped. Both browsers' tab titles are the page's own:
  `BH_TAB_MARKER=0` is set for both processes (browser-use's `🐴` prefix is off). browser-use's `new_tab` reuses a
  blank page (its own, or the browser's startup page); a blank page a call turned into a page is owned by that
  session. Once a session owns a page, Core closes the unowned blank startup tab; it never closes an owned or real
  tab, and if the last tab closes it recreates a blank one so the browser stays usable.
  Ownership is reconciled with `Target.getTargets` whenever the tab list is read and before Show or Bring to front:
  a tab closed outside Nexus, or lost when browser-use restarted, is dropped and `browser.tabs` is published so clients
  refresh. Show then uses another live tab of that session (else just restores the window), while Bring to front answers
  `410` with "tab … is closed"; neither surfaces a raw CDP error.
- **Engine hit testing:** local viewers submit pins through `POST /api/browser/tabs/{id}/comment`. The native comment overlay (plan 68 D3) asks Core what is where, all in viewport CSS pixels and in an isolated world that creates no DOM: `POST /api/browser/tabs/{id}/hit-test/point {x, y}` returns the element under the point (selector, role, accessible name, tag/classes, clipped `outerHTML`, bounds) and the word under the cursor; `…/hit-test/rect {x, y, w, h}` returns up to 20 deduplicated meaningful elements mostly inside the rectangle (an empty list means an area pin); `…/selection {start?, end?}` sets or reads the text selection and returns its text, containing element and line boxes; `…/animations {action: pause|resume|state}` freezes the page (CSS/Web Animations via CDP playback rate; rAF, timers, SVG, media and GIFs in the main world; see api.md) until resume or the next navigation. Each response carries `latency_ms` (the in-page work) and `roundtrip_ms` (including Core's CDP call); hover should be throttled by the client. Real viewer input reports activity for soft yield with `POST /api/browser/tabs/{id}/input` (local only). The page's main world cannot call the hit tester. Engine 0.1.3 opens gesture-triggered popups as managed tabs, but does not preserve CDP `openerId` or JavaScript `window.opener`.
- **Rune live browser toolbar:** the collapsed top-centre pill shows the pending pin count. Expand it to toggle comment mode, pause or resume animations, open or remove pending comments, send them all, clear them or collapse the toolbar. A subtle outline previews the hovered element; the comment editor shows its keyboard and voice shortcuts below the input. Click to pin an element, drag to pin a group or empty area, Cmd-click to select multiple elements, and Option-drag to pin text. While comment mode is on, page input and scrolling are blocked; native markers therefore stay aligned. Esc peels one layer per press and never drops a pin: it cancels voice, then closes the editor (keeping its draft on the pin), then clears a pending Cmd selection, then leaves comment mode (pins stay in the pending list), then collapses the bar; only **Send all** and **Clear all** drop pins. This is available on the macOS live browser surface and the standalone browser window, not the TUI itself (user decision 2026-12-07).
- **The Nexus extension: overlay, show browser, point and comment** (plans 62.4 and 62.5; Nexus browser only: your
  Chrome does not have the extension and is never touched). On a page a session owns, the extension's content script
  (closed shadow DOM under a fixed `pointer-events: none` host, so it takes no part in layout and never intercepts
  the agent's clicks) shows a compact floating bar, centred 8 px below the top edge: a small sparkle mark, a live
  status dot (indigo with a soft pulse while the session has a turn running or a browser call in flight, grey when
  idle), a "Nexus agent" label, a hairline divider, the muted session title (ellipsised) and the status word; its text
  scales modestly (`clamp()`, 13 px to 15 px). While working it also draws a thin animated indigo glow around the
  viewport edge. In inspect mode the bar says "Click an element or drag a region" with Done/Esc; state changes
  cross-fade and the width animates. The pulse, glow and motion are static under `prefers-reduced-motion`. The overlay also draws the animated
  agent cursor and a click ripple at the agent's click and typing positions. Unowned pages show nothing. Channel and tokens: Core writes `config.json` (`{core, token}`, mode
  0600; Core's *loopback* URL and a random per-launch **extension token**, never the main API token) into the copied
  extension at each launch; the service worker keeps a WebSocket to `/api/browser/ext/connect` (hello frame with the
  token, `ping` every 20 s which also keeps the MV3 worker alive, reconnect with backoff and a 30 s alarm), and
  receives `{type: "state", targets: {<targetId>: {session, title, working}}, control: null}` (`control` is reserved
  for 62.6). Core pushes only changes (a 1 s check, plus at once on tab and call changes). The extension routes
  accept that token only (and only from loopback); the main token is refused there and the extension token is
  refused everywhere else; the token dies with the browser. **Tab to target mapping:** the extension asks the
  browser itself, `chrome.debugger.getTargets()` (which lists `{id: <CDP targetId>, tabId}` without attaching, so
  Chrome shows no "is debugging this browser" bar), and matches those ids with the owned targets Core pushed. A page
  cannot influence this (it cannot call extension APIs, never sees the token, and the content script is told its
  state by tab id from the worker), so it cannot claim another session's tab; Core also checks that a comment's
  target is owned by some session. **Agent cursor signals:** the same GUARD snippet that already wraps `switch_tab`
  also wraps (once, Nexus browser with the extension only) `click_at_xy`, `scroll`, `type_text`, `press_key`,
  `fill_input`, `dispatch_key` and `upload_file` in the agent's namespace: each first `js()`-dispatches a
  `nexus-agent` event (`{k: click|scroll|type|key|fill, x?, y?, sel?, key?}` as a JSON string) on the page's window,
  inside the same `browser_exec` call (one more CDP evaluate, never another browser-use call; still 3 calls per
  exec), then runs the real helper. No `_nexus*` name is left in the namespace; `fn.__wrapped__` is the original. A
  page can also dispatch that event, which only draws a cursor. `browser_exec` code that calls browser-use's own
  `capture_screenshot()` can still contain the overlay. **Screenshots:** Core hides the overlay around
  `browser_screenshot` over its own CDP connection (the same event, `hide` then `show`; no browser-use call), so
  the agent's screenshot does not show it. A tab preview (`GET …/screenshot`) and `capture_screenshot()` in code may
  show it. An action in the first call that opens a page is not drawn (the page is owned after the call).
  **Show browser:** `POST /api/browser/show {tab?}` restores and focuses the Nexus window and activates that owned
  tab (without `tab`, the last used session's tab), `POST /api/browser/hide` minimises it; both use Core's own CDP
  connection, never start the browser (503) and are 409 when headless; each change publishes `browser.window`.
  Chrome answers a window-state change late (seconds when the app is in the background), so Core checks the real
  state before failing; expect up to ~5 s.
  **Point and comment:** the toolbar action, the bar's `✎ Comment` button, plain `C` on an agent-owned tab or the
  `toggle-inspect` command (`⌥⇧C` on macOS) turns inspect mode on or off (plain `C` is ignored in any editable field or
  with a modifier; the command is a no-op off a session's tab); the content
  script tells the worker, which sends `{type: "inspect", target}` (the tab's CDP target) over its websocket so Core can
  reset a page-size emulation an earlier agent left behind. Hover coalesces
  to one hit test per animation frame and moves one persistent highlight box (140 ms `ease-out`, interruptible, with a
  small role/name tag) between elements; a click pins the element and a drag marks a region. Each pin gets a numbered
  badge on the element; clicking a badge reopens its editor. The editor is a popover anchored to that pin (below when
  it fits, otherwise above or beside, always clamped about 12 px inside the viewport and following scroll and resize)
  with an autofocused textarea: Enter sends, Shift+Enter adds a line, Esc cancels, Send submits every pin with a
  comment (the label says `Send N comments` when several are non-empty) and the × removes that pin. **Stack** (the
  secondary button beside Send, or Cmd+Enter on macOS / Ctrl+Enter elsewhere) saves the current comment, closes
  that pin's editor and leaves inspect mode on so the user can pin another element or region and comment on it;
  stacked pins keep their numbered badges and reopen by clicking one, and Send then submits them together. Stack is
  disabled while the current comment is empty and at the 20-pin limit Core enforces (clicking another element then
  shows a toast instead of adding a pin). In comment mode, holding Space records a voice
  comment in the extension's offscreen document (the page never gets the mic): the popover shows **Listening…** with
  live partials, release shows **Transcribing…** and puts the transcript in the textarea (appended to any draft) without sending,
  so the user reviews or edits it and sends with Enter or Send; a quick Space tap in the textarea types a
  space, Esc cancels and keeps the pin, an empty final shows **Didn't catch that**, and errors keep the draft. The
  recorder posts cumulative mono 16 kHz PCM16 WAVs every ~600 ms to `/api/browser/ext/transcribe?partial=1` and the
  final WAV without it; `503 no_model`, mic denial and a missing route become toasts. The popover footer carries the
  hint `Enter sends · Shift+Enter newline · Hold Space to talk` (the top bar shows none). The worker waits for the
  offscreen page to acknowledge `voice-start` and recreates and retries it (a page still closing from the last
  recording used to swallow the start), the page waits up to 8 s for the recording ack, and each failure path has its own
  toast (recorder page could not start / did not respond, extension did not respond, mic did not start). Only real (trusted) mouse events
  count and the page does not receive the inspect clicks. Each pin has a short
  unique CSS selector, ARIA role, accessible name or visible text (truncated), its box and the comment; an element
  pin also carries a clipped `outerHTML` snippet (at most 300 characters in the extension, with `<script>`/`<style>`
  content removed, input/textarea values and password-like fields dropped and whitespace collapsed). The service
  worker captures the visible tab (`captureVisibleTab`, only when it is the window's active tab), crops to the union
  of the pins plus a margin (scaled by the device pixel ratio, at most 1600 px a side) and posts it. Send closes the
  popover and pins at once and shows an optimistic `Sent` toast while the worker captures one frame after hiding the
  overlay and encodes the crop as JPEG quality 0.85 (WebP fallback); a failure restores the draft and shows an error
  toast with Retry. Core turns it
  into **one user message** on the root of the owning session's tree (walking `parent_id` to the topmost session that
  exists; the sub agent keeps owning and driving the tab) through the normal prompt path, `origin: "browser"` (clients
  label it `via Browser`), queued like any input while a turn runs.

  The message is an ordered list of parts: a visible text part per pin with the user's comment, then that pin's
  collapsed chip. The first text starts `Browser comment on <url> ("<title>"):` (or `… in <owner title>'s tab:` when
  the receiver differs from the tab owner) followed by `\n<n>. <comment> `; an element chip's text is
  `[element <n>: selector <selector> · role <role> · "<name>" · at x,y w×h\nhtml: <snippet>]` (the role, name and
  html clauses are omitted when empty) with label `element: <selector>`, and a region chip is
  `[region <n>: at x,y w×h]` with label `region x,y w×h` (labels are at most about 40 characters). A native
  multi-element pin is `[group <n>: <k> elements · at x,y w×h` with one `\n<j>. selector … · role … · "<name>" · at
  x,y w×h` line per element (label `group: <k> elements`); a text-selection pin is
  `[text <n>: "<selected text>" · at x,y w×h\nin selector … · role … · "<name>"]` (label `text: "<excerpt>"`).
  The crop follows
  as text `[Image A]` and the image. Clients show a chip as `[label]` and expand it to the exact text; the model
  receives every part's text unchanged and in order, so what it reads is the concatenation of the parts (one-timeline
  rule). Page-supplied text is one short line (whitespace collapsed, quotes softened, truncated) and the html snippet
  is one line clipped to 400 characters by Core, but both are still untrusted page data; the url and title come from
  the browser's own tab, not the page.
- **Shared control: soft yield** (plan 68 D2; Nexus browser only). The agent and the user use the same Nexus tab; there
  is no take control, no hand back and no prompt. Core records the time of the user's last real input per tab: Rune's
  live pane forwards pointer, wheel, key and IME input, and the Chrome extension reports it at most once a second.
  A `browser_exec` call waits while any Nexus tab owned by its session had user input within the last 1.5 s
  (`YIELD_PAUSE` in `browser.py`; `BrowserService.yield_pause` for tests) until that user has paused for 1.5 s, then
  runs. The wait is per session rather than per tab, so a call may wait for a different tab of the same session; the
  alternative would need the tab before the code runs. `browser_screenshot` and comment/hit-test requests do not wait.
  **Cap:** after 30 s of continuous user input (`YIELD_MAX`; `BrowserService.yield_max`) the call does not run and the
  model gets a clear tool message: the user has been actively using the tab, ask in chat or try again when they pause.
  The wait is checked when the call starts, so input that arrives during a long-running call does not restart it.
  There is no notice prepended to a call that waited. While it waits Core publishes `browser.activity
  {state: "waiting"}` and `idle` when it stops waiting, so Rune shows **Agent is waiting for you to pause**. The
  pointer and typing helpers record each action's target tab and viewport point; Core publishes `browser.activity
  {state: "acting", action, x, y}` and Rune draws a fading ring at that point. Clicks and scrolls have a point;
  `type_text`, `press_key` and fills do not (`x`/`y` are null), so their marker uses the last known point or none.
  Starting point-and-comment still clears device metrics, touch emulation or emulated media an agent left on the page
  (in browser-use's own CDP session) and the owning session's next browser call starts with `[Nexus notice: page size
  reset]`.
- **Installing Nexus Browser.** It is an explicit, consented download: `nexus browser
  init`, or the Settings > Browser download (`POST /api/browser/install`, progress as
  `browser.install`). Core downloads the pinned version for this platform into
  `$NEXUS10_HOME/browser/chromium/<version>/`, verifies the GCS object's size and
  `md5Hash`, and renames it into place only after both match. A failed attempt is
  `broken`, keeps a `.failed` marker and cleans its temporary files. The extension
  ships inside the Core package and is copied to
  `$NEXUS10_HOME/browser/extension/` at launch, refreshed when its contents change. A
  browser tool call never downloads anything.
- **Cleanup.** Core records the page targets (tabs) each session's `browser_exec` calls
  create (the target list before and after each call, one call at a time, so concurrent
  sessions are attributed exactly). A session's tabs close when it is deleted or archived,
  or after `browser.IDLE_SECONDS` (10 minutes) with no browser call from it. A tab Core
  did not see a session open (yours) is never closed; an unowned blank startup tab closes once a session owns a
  page, and if the last tab closes Core recreates a blank one. Your Chrome is never quit. With no browser call from
  any session for 10 minutes,
  Core closes remaining agent tabs and quits the browser-use process; quitting also ends
  the Chromium process Core started (Nexus Browser or the fallback); each browser's process idles out on its
  own. The next call starts
  it again and its result begins `[Nexus notice: browser restarted]`.
- **Tabs in the resources view.** The tabs sessions own, in both browsers (`browser` and `mode` say which), are listed by `GET /api/browser/tabs`
  (the Kernels and shells indicator and modal in both desktop clients), with a refreshing
  preview from `GET /api/browser/tabs/{id}/screenshot`, `DELETE` to close and `POST …/front`
  to bring one forward (in your Chrome, or by restoring the window of the browser Core
  launched). The preview uses
  `Page.captureScreenshot` on that tab's own CDP session, so it never activates or focuses the
  tab or window, and it is a user-only view: the agent's tool output, the timeline and the
  system prompt are unchanged. These requests share the browser lock with agent calls but are
  short, never start the browser, and do not count as agent activity for the idle timers. The
  `browser.tabs` event ([stream-events.md](stream-events.md)) tells clients to reload. Nexus's
  own snippets run inside functions, so they add nothing to the agent's namespace.
- **What it needs.** `uvx` (from uv, which the Nexus install sets up; Core also looks
  beside `uv` and in `~/.local/bin`, so a daemon started without uv on `PATH` still
  finds it) and a browser: Nexus Browser when installed, otherwise Google Chrome,
  Chromium, Microsoft Edge or Chrome Canary installed from your OS
  (`brew install --cask google-chrome` on macOS, your distribution's package on Linux),
  or a Playwright Chromium already in its cache. When neither exists the error points
  to `nexus browser init` / Settings > Browser. Nexus downloads only Nexus Browser and
  only on that explicit consent; a browser tool call never starts a download. It still
  never suggests `browser-use install`, and scrubs it from browser-use's own errors
  before the model reads them. A Snap Chromium does not count. Only a `chrome`
  call needs Chrome's remote debugging. `browser.requirements` checks this
  the way browser-use 1.0.2 looks, without starting anything; it feeds
  `GET /api/browser`, the `browser` row of `nexus doctor`, and the **Browser tools**
  status row in Settings > Browser (TUI and NSH: `ready` or `not ready`, the browser
  and profile, each gap with its fix). A browser call that would fail for one of
  these reasons fails at once with the same text instead of starting browser-use.
- **One process for the daemon**, shared by every session and started by the first
  browser call of any session (never at session start; the first start downloads the package, so allow up to 180 s) and
  stopped when the daemon stops. If it dies, the running call fails and says the next
  call restarts it. A call that has to start it again (it died, the setting changed,
  or the daemon restarted after this session used the browser) does so at once, with
  no MCP-style backoff, and its result begins `[Nexus notice: browser restarted]`: the
  `browser_exec` namespace and open tabs are gone. stderr goes to
  `~/.nexus/logs/browser/shared.log`.
- **Definitions** are Nexus's own, frozen in `nexus/browser.py`, so they never change
  within a session.
- **Upgrading browser-use.** The pin is `PACKAGE` in `nexus/browser.py` (1.0.2 since 2026-11-12, from 0.13.14).
  To upgrade, change it and check that the launcher flags (`--mcp`, `--cli-mcp`), the `Browser(headless=...)`
  default in `browser_launch.py` and the tool names still hold. Last exercised end to end on 2026-11-13: a real
  model used both tools on a live site.
- **Output** is untrusted page data, in the same fence as MCP output
  (`server: browser-use`), whose warning line says it came from the browser tools.
  Images are saved as artifacts (`source: mcp:browser-use/<tool>`).
- **Approval.** Both follow the session's permission setting and the permission rules
  (`browser_exec(...)`). A fork refuses both, and neither is bound inside `code`
  (they need the session's browser process).
- **Timeline rows** (TUI and NSH alike): the web glyph, `Browser` with the first line of
  the code, and `Screenshot` (`full page` when asked). A screenshot shows as the row's
  image, like any tool image.
- Events: `browser.failed` and `browser.tools_changed` (session-scoped) if the process
  fails or changes its tools.

### `change_session_directory {directory}`

Moves the session to an **existing directory**. It does not create a worktree,
create directories, or move files. Relative paths resolve from the current
session directory; the result stores the resolved absolute path. A directory
that is the current one is a successful no-op ("already works in …") with no
event.

A successful change:

- persists the new resolved directory on the session; the project stays the same
  (project identity is separate from where the session runs);
- reads `<new directory>/AGENTS.md`, else the nearest parent's up to the Git root (no nested search) and
  includes its labelled `# Instructions file` section in the announcement, with
  `Status: loaded`, `not found`, `unreadable` or `too large` and the error or
  limit stated;
- announces the previous and current absolute paths, the current branch and
  repository when they exist, and says that later calls resolve from the new
  directory;
- leaves earlier messages, the frozen system prompt and the instructions file
  recorded at session start unchanged (the snapshot keeps the starting
  directory, the original instruction file, and the last 20 moves);
- emits `session.directory_changed` with from/to, branch, repository/worktree,
  instruction-file status and the frozen directory, then `session.updated`.

**Timing.** The change is never applied inside a running tool call. A tool call
keeps the `ToolContext.workspace` it started with. When the model calls
`change_session_directory`, the validated move is queued and applied at the next
tool/model dispatch boundary (or when the turn ends); the next direct and nested
task calls then resolve from the new directory. A client request while a turn is
running gets **202** with `directory_change.status: "pending"`; the pending
target appears in session JSON. It is applied at the next boundary, or when the
turn ends. A second pending request for the same session gets 409. While idle,
the API applies the move immediately and returns **200**.

A client-driven move inserts the same announcement as a user message: now if the
session is idle, or before the next model request if a turn is running. A
tool-driven move normally uses its tool result as the announcement. If applied
at turn teardown without a saved result, Core adds forward context instead.
Destination instructions are reread when a pending move applies; if they differ
from a tool's earlier result, a forward notice carries the actual instructions.

Children created after the move inherit the new directory; existing children
keep theirs.

**Reporting while moved.** While the live directory differs from the frozen
prompt's starting directory, `bash` results begin with `[cwd: <directory>]`, and
`read`, `edit` and `write` report resolved absolute paths in their results and
errors. A file read also starts with `[path: <absolute path>]`. This keeps the
difference visible without rewriting the cached prompt.

If destination instructions exactly match the frozen prompt file or a verified recent move notice, the notice names the original delivery
instead of repeating it. After compaction, or without that proof, the file is delivered in full.

### `worktree {action, path?, branch?, base?}`

All operations use Git subprocesses with argument arrays (never an interpolated
shell), against the repository of the session's current directory. Paths from
Git's `worktree list --porcelain` decide what exists; a requested path is never
trusted. Relative paths resolve against the main checkout's root. For create with a named branch, omitting `path`
selects `../<main-directory>-<branch>` with branch slashes replaced by hyphens. Delete still needs a path.

- **`list`** returns the repository, main checkout and each worktree's path,
  head, branch, `main`/`detached`/`bare`/`locked`/`prunable` flags and
  working-tree state (`dirty`, `changes`). It emits `worktree.listed`.
- **`create`** creates a worktree at `path`, or returns an existing registered
  one (`reused: true`). `branch` reuses that branch when it exists, otherwise
  creates it; `base` is allowed only for a new branch and defaults to `HEAD`.
  The worktree is created or reused and its path returned; **the session
  directory does not change** — call `change_session_directory` to work there.
  Uncommitted changes in the original checkout are untouched. A path that exists
  but is not a registered worktree of this repository is refused, never reused
  or replaced, and the parent directory must exist. Emits `worktree.created`.
- **`delete`** removes a registered worktree with `git worktree remove` (no
  `--force`). It refuses the main checkout, a bare, locked, missing/prunable or
  dirty worktree, and a path used by any non-archived session (all projects), a
  project, or targeted by a pending directory change. Change those sessions'
  directories or remove those projects first; archived sessions do not block
  deletion and keep their recorded directory. Branches are never deleted. Emits
  `worktree.deleted`.
- Create and delete run under one daemon lock, so conflicting operations are
  serialized and delete revalidates the real state after waiting.
- Git failures are reported with Git's own message. A session outside a Git
  repository gets a clear error. Worktree tool calls never change the session.

API and CLI: `GET`/`POST /api/session/{id}/worktrees`,
`POST /api/session/{id}/directory`,
`POST /api/session/{id}/workspace-tools`, and
`nexus workspace expose|directory|list|create|delete --session …`
([api.md](api.md#endpoints), [daemon.md](daemon.md#workspace-controls)).

## read

Read a text file with line numbers, view an image file, or list a directory.

| Parameter | Type | Default | Meaning |
| --- | --- | --- | --- |
| `path` (required) | string | | File or directory |
| `offset` | integer | 1 | First line, 1-based |
| `limit` | integer | 2000 | Number of lines |

* `offset` and `limit` below 1 raise `ToolError`, and so does an `offset` past the
  last line of a non-empty file.
* A directory returns `"<path> is a directory (N entries):"` and the sorted
  names, directories with a trailing `/`. It includes hidden and ignored entries.
  Use `read` on a directory; frozen sessions with `ls` can still list directories through it.
  `ls` does not accept files. `read` permission rules also cover its directory listing.
* An image file (PNG, JPEG, GIF or WebP, recognised by its bytes) is stored as a session artifact and returned to the
  model as an image beside a one-line text, like an MCP image ([llm-providers.md](llm-providers.md)). A model without
  image input gets the text and a "not sent" note. Inside a `code` cell it is an error. `max_dim` defaults to
  1200 px (1–1800); downscaling sends the first frame, preserving aspect ratio. The result gives both dimensions.
* A missing path raises an error. A file with a NUL byte in its first 8192 bytes
  is refused as binary. An empty file returns `"<path> is empty"`.
* Every text read (also a partial one, and an empty file) starts with the line `[version abcdef]`: the first 6 hex
  digits of SHA-256 over the whole file's bytes. It is computed, not stored, so an unchanged file always has the same
  version; `edit` uses it ([edit](#edit)). Any `[path: …]` line follows it.
* Lines are `{number:>6}<TAB>{text}`. A line over 2000 characters is cut and ends
  with a notice giving the cutoff, original length and limitation. Re-reading the row cannot recover the suffix.
* Text and directory pages fit complete formatted rows in 30,000 characters including headers and footer.
  `[lines A–B of N; continue at offset=C]` gives the actual next offset when more remain. Use it, not `offset + limit`.
  Directory offsets count entries. Identical reads still return the content.
* After a directory move, the result starts with `[path: <absolute path>]` and
  errors/listings use the absolute path ([tools.md](tools.md#workspace-control-tools)).
* File bytes are decoded as UTF-8 with replacement.

## grep, glob

Adapted from old Nexus. Both are read-only and auto-approved. Like `read`,
an explicit `path` outside the session directory is allowed (since 2026-11-12;
old Nexus refused it): the walk or search is rooted there and results are
absolute paths, so they go straight into `read` and permission rules match
the absolute key. A symlink out of the directory being walked is still never
followed. Output is clipped to the 30,000-character rule, and every cut says
so in the result.

A missing path's error names up to three likely paths (`…; did you mean
nexus-nsh/App.tsx?`), as do `read`, `edit` and `patch`
(`tools/suggest.py`). They are found from the same Git-aware walk, matching
the base name (or its stem: `nexus/loop` → `nexus/loop.py`) or a close
spelling, and ranked by similarity of the whole path. Outside the workspace
only the nearest existing parent directory is consulted.

The walk (`tools/walk.py`) is what Git would show in a work tree (tracked and
untracked, minus `.gitignore`d, recomputed on every call so a file written a
moment ago is found) and a plain walk elsewhere. Symlinks are never followed or
listed, `.git` is never entered, hidden (dot-prefixed) entries are skipped
unless `include_hidden`, and the walk stops at 50,000 entries (announced).

### `grep {pattern, path?, glob?, regex?, case_insensitive?, include_hidden?, max_matches?, context?, output?}`

In the Rust Core, `context` (0 to 20, default 0, only with `output="content"`) also returns that many lines around each match. Match
lines keep their format; context lines use `-` (`path-line-text`, or `line-text` for one file), as ripgrep does.
Overlapping or adjacent windows merge, and `--` separates non-adjacent groups and files. `max_matches` and the
per-file cap count matches, not context lines; a match left out by a cap can appear as a context line. Context is
read from each matched file after the search, with lines split on `\n`; a file that cannot be read, or no longer has
that line, shows the match alone. It records no read observation.

A single file as `path` prints `[file: path]` then `line:text`. `output="files"` lists unique matching paths,
`"count"` counts matching rows, both within the match budget (additional matches are announced). In default content
mode use `read` instead of an empty regex, `^`, `.*` or `^.*$`. Literal searches are unaffected. Content searches over more than one file show at most 10 matching lines per file, then `… more matches in this file`; a single-file search shows all matches.

`path` is a directory or a single file (default: the workspace); a missing path
is an error. Lines are `path:line:text`, sorted by path, with paths relative to
the workspace (so they can go straight into `read`). `regex` defaults to true; `max_matches`
defaults to 100 and is capped at 2000, after which `[showing the first N
matches; there are more …]` is added. A line over 2000 characters is cut and
marked. `no matches` is the empty result. Files over 2 MiB and binary files
are skipped. A search over 20 s is stopped with an error.

Core looks for `rg` on every call: first on its `PATH`, then in `$HOMEBREW_PREFIX/bin`,
`/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin` and `~/.cargo/bin` (`nexus/executables.py`).
Core's own `PATH` is not changed; `rg` runs from the absolute path found. With `rg`, the search
uses Rust regex syntax, which cannot backtrack catastrophically, and is the only engine that reads
`.ignore` and `.rgignore`. Without it, a Python `re` scan runs in a killable subprocess
(`_grep_scan.py`, started with `-I`) over the same file list, so a runaway pattern is killed, not
run in the daemon. Both have the 20 s limit.

Settings › Tools shows whether Core found ripgrep (`ripgrep 16.0.0 · /path/to/rg`, or
`Not installed · using the slower built-in search`). When it is missing, a **Copy install command**
row copies the command Core chose for this machine (`brew install ripgrep`, otherwise `apt`, `dnf`,
`pacman` or `cargo`); Nexus never runs it. The row and the next `grep` pick up an install without
restarting Core. `nexus doctor` checks the same lookup and warns at startup while `rg` is missing.
Not on phones: Settings › Tools is desktop/web.

### `glob {pattern, path?, include_hidden?}`

A shell glob relative to `path` with brace alternatives such as `**/*.{rs,py}` (up to 64 expansions); `**` spans directories and a trailing `/` matches
directories only. Returns up to 200 sorted paths (directories end in `/`); more
adds `[showing 200 of N matches …]`. At most 4 `**` segments and 1024 characters.

`nexus doctor` checks for `rg` through the same lookup as `grep`. If missing, startup warns and the Python
scanner remains available. The installer can install ripgrep via Cargo with `NEXUS_INSTALL_RG=1`; otherwise it
prints package-manager hints.

## Web and browser errors

Empty web pages suggest Firecrawl or the browser, past-end page offsets name the total and how to restart, and
search failures distinguish network, timeout, HTTP and response errors. Browser helpers are synchronous. Diagnostic
hints precede the fenced error; page-controlled text stays inside. Screenshot capture has a 30-second deadline;
retry once with `full=false` if the page is busy. Missing skill resources list up to 40 available alternatives.

## web_search

`web_search {query, limit?, page?}` queries the SearXNG at `[web] search_url`
([config.md](config.md#web)). Core packages the SearXNG configuration
(`nexus/search/settings.yml`) and can start the service as a container on Core's host: Apple `container` when it is
installed, else Docker. It uses a pinned image, publishes the port on loopback only, and copies the packaged
`settings.yml` once to `$NEXUS10_HOME/search/searxng/settings.yml` (later edits are kept), so an installed wheel needs no
checkout. A generated secret lives in a 0600 `.env` beside it, and `SEARXNG_IMAGE` there overrides the image. Core starts
the local service in the background whenever it runs (unless it already answers) and health-checks it, without blocking
startup; a non-local `[web] search_url` is the user's own server and is never launched. Settings ›
Tools shows the state and a Start row in both clients; `nexus search status` and `nexus search start` do the same from a
shell, and the first-run tour's Web search step starts it in the background (TUI today; the NSH step is not wired yet).
A non-loopback URL, a loopback URL without a port, a missing packaged settings file or no container runtime is reported
as unavailable instead of started. The `nexus-search/` folder remains a manual Docker Compose or Apple `container` setup,
and any http(s) SearXNG `/search` endpoint can be set instead.

When the service is down, the error first says search could not be started and why (the recorded startup failure, or
that the configured server is unreachable), then tells the model not to start it or retry and to use `web_fetch` on a
known URL or tell the user. The user's options (Settings › Tools › Start web search, `nexus search start`, or
`[web] search_url`) follow in parentheses. Before 2026-11-12 it led with the start command, an invitation for an agent
to run Docker itself. Only JSON is read (`json` must be an enabled format in SearXNG's
`settings.yml`, which the packaged one does).
`query` is at most 1000 characters, `limit` 1 to 10, `page` 1 or 2, the response
at most 512,000 bytes, the call 15 s.

The result is a header (`Search query`, `Provider`) and the results between
`<<< BEGIN UNTRUSTED SEARCH RESULTS >>>` and `<<< END … >>>`: title, URL,
snippet (1200 characters), source engines and date. Control characters are
removed, text that imitates the markers is defused, duplicate URLs are dropped,
and only `http(s)` URLs without credentials are kept. Links are never fetched
by this tool. Results over the output limit end with `[results clipped]`. HTTP
429, 403, other statuses, a timeout, an unreachable service and a non-SearXNG
body each give a distinct error.

## web_fetch

`web_fetch {url, offset?, limit?, timeout_s?}` fetches a public page and returns
Markdown between `<<< BEGIN UNTRUSTED WEB CONTENT >>>` and `<<< END … >>>`,
after a header with `Source`, `Final URL`, `HTTP status`, `Content-Type` and
`Title`. The header never contains credentials, query or fragment. HTML is
converted offline by `_html_markdown.py` (scripts, styles, forms and navigation
are dropped; limits on input, nodes, depth and output); `text/plain` and
Markdown are returned as they are; JSON (`application/json`, `text/json`, any
`+json`) is re-indented with two spaces so `offset`/`limit` page through it,
or returned as sent when it does not parse (since 2026-11-12; the PyPI JSON API
was refused before); PDFs and other types are refused.
`offset`/`limit` select Markdown lines (1-based). The output is cut to the
30,000-character limit with `[showing lines A–B of N; use offset=… to read on]`,
a single line longer than the budget is cut and says so, and a download stopped
at 2,000,000 bytes says so. A status of 400 or more is an error.

`nexus/net.py` enforces the network policy for every hop:

* http or https only; no credentials, spaces or control characters in the URL;
* the host is resolved and **every** address must be globally routable.
  Loopback, private, link-local (including cloud metadata), unique-local,
  multicast, unspecified and IPv4-mapped forms are refused;
* the connection is made to the checked address, with the original `Host` and
  TLS server name, so the name cannot resolve differently afterwards;
* redirects (up to 5) are followed only within the same origin and re-checked at
  each hop; a redirect to another origin is an error naming it, and the model
  may fetch that URL itself;
* no proxy or environment settings are read.

The web tools (`web_search`, `web_fetch`, `firecrawl`) reach the network, so they are **not** auto-approved: a session
with permission `ask` prompts for each call, unless a [permission rule](#permission-rules) says otherwise.
The default agents without a `tools` list (`build`, `orchestrate`, `quick`) and `scout`
have them.

## firecrawl

`firecrawl {action, url, …}` reads the web through [Firecrawl Local](https://github.com/firecrawl/firecrawl/tree/main/apps/local)
(`firecrawl-local`, one Rust binary, AGPL-3.0; [notice](../THIRD-PARTY/firecrawl-local.md)). Nexus uses its **scrape, map and crawl** and the PDF and Office
parsing inside scrape; Firecrawl's search, data providers, extraction and cloud are not used and not reachable (below).
It is for what `web_fetch` refuses or does badly: PDFs and Office documents, pages that need JavaScript (rendered in the
Chrome or Chromium already on the machine; without one, static pages and PDFs still work and the result says
`Warning:` when a page needed a browser), a site's URL list and several pages of one site in a call.

| `action` | Arguments | Result |
| --- | --- | --- |
| `scrape` | `url`, `offset?`, `limit?` (Markdown lines, as `web_fetch`), `full_page?` | One page as Markdown after a header (`Source`, `Final URL`, `HTTP status`, `Content-Type`, `Title`, `Engine`, `Warning`) |
| `map` | `url`, `search?`, `limit?` (default 200, at most 2000) | The site's URLs from its sitemaps and start page, one per line, `http(s)` only, duplicates dropped |
| `crawl` | `url`, `limit?` (default 10, at most 50), `max_depth?` (at most 10), `include_paths?`, `exclude_paths?` (regexes on the URL path, at most 20 each), `entire_domain?` | Pages of one site with a title and URL each; robots.txt is respected |

`crawl` is one blocking call: Core starts the job, polls it once a second and returns when it finishes, so the model never
polls. After 150 s it cancels the job and returns the pages read so far, saying so. The 30,000-character output is shared
between pages (at least about 800 characters each); a page that does not fit says `[page cut at …]` and the model reads it
whole with `scrape`, and pages that do not fit at all are listed by URL. Content sits between the same
`<<< BEGIN/END UNTRUSTED WEB CONTENT >>>` markers as `web_fetch`, with the same defusing of forged markers, and links are
never followed by the tool. A page that answers 4xx or 5xx is an error.

**Install and process** (`nexus/firecrawl.py`). **Nexus does not build or serve the binary.** `install.sh`, for a release
or a checkout install, downloads the native binary pinned at **0.1.1**, `firecrawl-local-<os>-<arch>`, from the public
[nottherealsanta/firecrawl-local-builds](https://github.com/nottherealsanta/firecrawl-local-builds) release `v0.1.1`
together with that release's `SHA256SUMS`, verifies the checksum, and installs it in `$PREFIX/bin` (default
`~/.local/bin`). `THIRD-PARTY/firecrawl-local.md` records the licence, version and source. A missing release, a platform
with no asset or a failed download warns and leaves Nexus installed without the tool; a checksum mismatch stops the
install before anything is installed. Nexus's own release assets and `SHA256SUMS` no longer contain it, and its CI no longer
builds it (`NEXUS_FIRECRAWL_BASE` points the download at a mirror when needed). Users build nothing.

Core looks for `$NEXUS10_HOME/firecrawl/bin/`, then `$PREFIX/bin`, then `PATH`. `nexus firecrawl init` is only the fallback
for a platform or release with no binary: it builds the version pinned as `VERSION` in `nexus/firecrawl.py` (also 0.1.1)
from crates.io with `cargo install firecrawl-local --version <VERSION> --locked` into `$NEXUS10_HOME/firecrawl/` (needs Rust
and a C compiler). `nexus firecrawl status` and `nexus doctor` report it, and warn when the installed version is not the
pinned one (it is still used). Core never installs it, and when it is missing the error tells the model not to install it
or retry and to use `web_fetch` or tell the user (as `web_search` does). The first `firecrawl` call starts
`firecrawl-local serve` on a free `127.0.0.1` port with a random
bearer token and keeps it for the daemon's life; a call after it died starts it again; daemon shutdown stops it. Its log is
`~/.nexus/logs/firecrawl.log`. A startup failure reports the child PID and either its exit code or the last health probe
result. Nothing runs until a call.

**What it can reach.** Nexus starts the server with `FIRECRAWL_CLOUD=off`, a scrubbed environment (`PATH`, `HOME`, `LANG`,
`TMPDIR`, `USER` and its own `FIRECRAWL_*` values, so no API keys) and never `--allow-private`. A page this machine cannot
load therefore fails; it is never sent to Firecrawl's cloud (the binary's default is to do that, without an account). The
server refuses localhost, private, link-local and cloud-metadata addresses itself, after DNS and at every redirect, and the
browser it runs goes through the same check for subresources and WebSockets; the tool also checks the URL's shape first
(`http(s)`, no credentials, no spaces). This is the server's check, not `net.py`'s pinned connection, and it was verified
on 2026-11-23 against `127.0.0.1`, `localhost` and `169.254.169.254`.

**Permission.** Not auto-approved, like the other web tools: a session with permission `ask` prompts per call, unless a rule
says otherwise. The key is the URL as for `web_fetch` (`"firecrawl(https://docs.python.org/*)" = "allow"`), whatever the
action. Forks and side questions may call it (it changes nothing in the workspace).

## bash

Run a command with `/bin/bash -c` in the workspace.

| Parameter | Type | Default | Meaning |
| --- | --- | --- | --- |
| `command` (required) | string | | Non-empty |
| `timeout` | number | 120 foreground; none background | Foreground maximum 600 seconds; longer work uses a background job |
| `background` | boolean | false | Return a job id at once instead of waiting |

* stdout and stderr are combined. Stdin is `/dev/null` for foreground and
  background commands alike (pipes, no terminal).
* Foreground commands default to **120 seconds**, with an explicit maximum of
  **600 seconds**. Servers and longer work use managed background jobs, not long
  sleeps: wait for a job with `bash_output` using `until="exit"` or `until_text`.
  Background jobs have no default timeout. Cancelling a foreground call
  (an interrupted turn, or a code cell's `timeout_s`) sends SIGKILL to the whole
  process group, because the command runs in its own session.
* The output starts with `[exit code N]`, or `[exit code N, no output]`, or
  `[killed after Ns timeout]`. A non-zero exit code is a normal result, not an
  error result. Output is decoded as UTF-8 with replacement and clipped at
  **8,000 characters** in the Rust Core, 12,000 in the Python Core (head and tail; bash's own cap,
  `BASH_OUTPUT_CHARS`; other tools keep 30,000).
  Test/build output is first reduced by `tools/output_filter.py`. When the shown text differs from the raw output
  (folded, filtered or clipped), the full raw output is stored as `outputs["bash:<call_id>"]` (and `outputs["bash:last"]`)
  in the session's own `code` kernel when the agent has `code` (kernel lock wait at most 2 s; otherwise skipped) and always
  in the `bash_output` archive. The result ends with one line:
  `[clipped 41,200 → 8,000 chars; full output in code as outputs["bash:call_17"] (also bash_output job=… offset=0)]`,
  `[filtered …]` when the test filter produced the shown text, or `[… full output: bash_output(job_id=…, offset=0)]`
  without a kernel. When the archive kept only a prefix, the bash_output label adds
  `; retained prefix, N characters dropped`. Output captured inside a `code` cell is not stored in `outputs`
  (the cell already holds the kernel lock).
* **Hidden failures.** A foreground command that exits 0 can still hide a
  failure behind a pipe (`pytest 2>&1 | tail` reports `tail`'s status). An
  `EXIT` trap, prepended on the command's first line so bash's line numbers are
  unchanged, writes the last pipeline's `PIPESTATUS` to a temporary file. When an earlier stage failed,
  the status reads `[exit code 0 · pipeline exit codes 1 0]`. 141 (SIGPIPE from
  a reader such as `head` closing early) is not reported. When bash itself printed
  `/bin/bash: X: command not found` anywhere, the status adds
  `· command not found: X`. The exit code itself is never changed; there is no
  `pipefail`. Background jobs have it too (2026-11-16): the same trap and file, read when the job
  ends with exit code 0 (a killed or timed-out job gets no note). The note shows in `bash_output`
  (`job … · done · exit code 0 · pipeline exit codes 1 0`), in the finish notice and as
  `hidden_failures` in the job's JSON.
* Each call starts in the workspace; a `cd` does not carry over. The
  description says not to `cd` to the workspace itself (a third of calls did,
  2026-11) and not to use `timeout`, which macOS lacks.
* `background: true` returns `started background job job_…` immediately; see
  below.
* Inside a `code` cell, the cell's own `timeout_s` still bounds a foreground
  call (and kills it); a background job outlives the cell.


In a Git repository, bash commands (foreground and background) get `CARGO_BUILD_BUILD_DIR` so Rust builds in all worktrees of a repository share one intermediate build folder; see [daemon.md](daemon.md#shared-rust-build-folder-for-session-workspaces).

When `bash_output` is available, clipped foreground output and collapsed Cargo logs get a finished job id, not a
second command or notification. Retrieval starts at 0. The same retention and eviction limits apply; a log longer
than the cap announces the dropped count rather than promising a complete copy. Three or more recognized Cargo
package progress rows are summarized; warnings, errors and test results are not progress. `timeout_s` aliases
`timeout` on bash and `wait` on bash_output. Tool records carry structured shell status, exit code or signal,
job id and pipeline warning. Nonzero exit is not a tool failure.

Core also records which commands were tests, linters, type checks or builds and how they ended (foreground,
background and inside `code`), for the API and the `Code changed since checks ran` line in Turn details; see [api.md](api.md#checks). It changes no tool output or schema.

## Background bash jobs

A background job runs in the caller's directory in its own process group,
independent of the turn and of any code cell. It is owned by the session tree
that started it: inside a sub agent, `bash_output` and `bash_kill` see the
tree's jobs, not another tree's.

The job is always a pipe process: stdin is `/dev/null`, stdout and stderr are
combined, and there is no terminal, so no echo, CRLF or escape sequences (a program
that needs a TTY can use `script` or `unbuffer`). It is not a terminal resource and
never appears in the terminal dock; clients list running jobs under the
location strip's `N shell` indicator, whose Shells list (Enter opens a job's details) lets the user stop a
running job (the same kill as `bash_kill`; the finish notice reports `killed`). The job JSON carries the `turn_id` and
`tool_call_id` that started it when the call was recorded.

* `bash_output {job_id, offset?, limit?, wait?, until?, until_text?}` returns status (`running`, `done`,
  `timeout`, `killed`, `error`), exit code, duration and output. `offset` and
  `limit` page through it; `limit` defaults to and is capped at 30,000
  characters. Output beyond 1,000,000 characters per job is dropped and the
  count is announced. New sessions continue from the last page for this job and reading session; explicit `offset=0`
  replays and also updates that cursor. Frozen definitions without `wait` default to 0. `wait` (0–600 seconds)
  returns when data is available, the job ends, steering wakes it or the deadline expires. Cancelling the wait
  does not stop the command. Use explicit offsets for independent streams within one session.
  `until="exit"` waits for the job to finish instead of the next output; `until_text`
  (non-empty, literal and case-sensitive, no regex) waits until the text appears from
  the read's offset or the job finishes. Giving both is an argument error. With either
  and no `wait`, `wait` defaults to 600; an explicit `wait` bounds it and `wait: 0`
  checks once. New output alone does not release these waits; job end, timeout,
  steering (`wake()`) and cancellation still do. With `until_text`, the result says
  `found "<text>" at offset N` or `not found "<text>"` with why the wait ended (job
  finished, timeout, message arrived), and returns at once when retained output is
  already full (1,000,000 characters). `capture=True` inside `code` accepts the same
  arguments and reports the outcome as `until_text` in the shell facts.
* `bash_kill {job_id}` kills the process group. A finished job is unchanged.
* When a job finishes, the runtime publishes `bash.finished` and adds a notice
  to the starting session's context, like a `wait: false` child: immediately if
  the session is idle (that starts a turn), or before its next model call if it
  is busy. The notice begins `→ Background Shell Done: <command>`, then a line
  with the job id, status, exit code and any dropped-character count, a
  4,000-character output tail (`[… earlier output omitted …]` when clipped) and
  a `bash_output(job_id=…)` hint. In the Rust Core, the leading part of that tail which `bash_output`
  has already returned to the receiving session without a gap is left out
  (`[… output before this was already returned by bash_output …]`; `[output already returned by bash_output]`
  when that is the whole tail). `capture=True` reads, reads inside `code` and other sessions' reads do not count,
  so a handoff continuation gets the full tail. It is model context like any notice; the TUI
  and NSH render it as a context notice, not a user-message card, and transcript
  export treats it as a notice. A job killed because its session or the daemon
  is going away is silent.
* Concurrent launches share one admission lock, so they cannot exceed the live
  limit; shutdown waits for an in-flight launch before collecting processes.
  Explicit timeouts kill the process group even if the shell has exited while
  a descendant still holds its output open. Output decoding preserves UTF-8
  characters split across reads, independently of the terminal replay ring.
* At most 16 jobs run at once and 64 are retained (running plus finished) for
  output; the oldest finished job is evicted first. They do not survive a
  daemon restart. Deleting a session or project kills its jobs; interrupting a
  turn does not.
* `GET /api/bash`, `GET /api/bash/{id}` and `DELETE /api/bash/{id}` inspect and
  kill jobs from any client. The inspector lists them beside kernels.

`bash` itself asks for approval like before; the job starts only after that
approval. Reading or killing a job does not ask, and `background` does not skip
the start approval. The job id is not a capability boundary for API clients (the
daemon token is), but the tools refuse another tree's job id.

## edit

`edit` and `patch` are two tools. `edit` replaces text in one file, optionally
with an ordered `edits` array. `patch` changes several places or files at once.
`edit` takes no `patch` argument; `multiedit` no longer exists.

### `edit`

| Parameter | Type | Meaning |
| --- | --- | --- |
| `path` | string | Existing file |
| `old_string` | string | Non-empty text to find |
| `new_string` | string | Replacement; must differ from `old_string` |
| `replace_all` | boolean | Replace every occurrence |
| `edits` | array | 1–64 replacement objects, each with `old_string`, `new_string` and optional `replace_all`; use instead of the top-level replacement fields |
| `version` | string | With `lines`: the `[version …]` value `read` printed for this file |
| `lines` | array | 1–64 `{start, end, text}` ranges (all required); the third form, used instead of the other two |

Exact matching takes priority. If no exact match exists, `edit` first tolerates
curly quotes and en/em dashes, then also trailing line whitespace and CRLF/LF
differences. It never strips indentation. At the first matching tier the match
must be unique unless `replace_all` is true; ambiguity is an error, not a guess.
Untouched bytes remain unchanged, and fallback replacements retain a CRLF-only
file's newline convention. A fallback result says `normalized matching`.

An `edits` array runs sequentially against an in-memory copy and writes only after
every replacement validates. A later failure leaves the file unchanged. Top-level
replacement fields cannot be mixed with `edits`. Errors include not found,
ambiguous, identical strings, invalid replacement objects and missing file (with
likely paths, see [grep and glob](#grep-glob)). Within an `edits` array an
entry whose `old_string` equals its `new_string` must still match, but is skipped
instead of failing the whole call; the result adds `skipped N entr(y|ies) whose
old_string and new_string are identical`. A lone no-op edit, or an array of only
no-ops, is still an error.
Result: `edited <path> (N replacement[s])`. No approval is requested.

**Line ranges (`version` + `lines`).** `start` and `end` are 1-based, inclusive and numbered as `read` showed them at
`version` (lines split exactly as `read` splits them). Ranges must not overlap (two inserts at the same line also
conflict), may be listed in any order, and are applied together: everything is validated before the file is written.
`end = start - 1` inserts before `start` (`start` may be N+1 to append); `text: ""` deletes the range. The tool hashes
the file's bytes under the file lock; if the version differs it writes nothing and fails with `<path> changed since
version <old> (now <new>); nothing was edited. Lines around the requested ranges as they are now (retry with version
<new>):` followed by those lines in `read`'s format (3 lines of margin, windows joined by `…`, at most 200 lines and
20,000 characters), so the retry needs no separate `read`. A range that covers a line longer than 2,000 characters is
refused: `read` clips it, so a line-range edit would delete text the model never saw. Use `old_string`/`new_string`
for such a line.
Successful edits and patches give the new version for each resulting file. A failed string or hunk match shows
up to 50 numbered lines of current context; ambiguous string matches list occurrence lines. Mixing `version`/`lines` with
`old_string`, `new_string`, `replace_all` or `edits` is an error, and so is giving only one of `version` and `lines`.
Line endings: a CRLF-only file gets CRLF in the inserted text (LF otherwise); text that does not end in a newline gets
the file's line ending, except at the end of a file that had no final newline, where the result keeps having none
(appending after such a line first terminates it). Result (all the model gets):
`edited a.py (lines 120–180 → 14 lines; version now 7be014)`; inserts say `inserted K lines before line N` or
`appended K lines`; several ranges say `edited a.py (3 ranges: <each>, …; version now …)`. The result's `diff` is the
UI-only diff described under [file mutations](#file-mutations). The `edit` description carries one sentence about this
form; the schema's root `anyOf` has a third branch `{"required": ["version", "lines"]}`, which the Claude schema
normalizer and the Chat Completions flattener fold into the description like the other branches. Older sessions keep
their stored tool definitions; `run` accepts every form regardless.

### `patch` (`apply_patch` format)

| Parameter | Type | Meaning |
| --- | --- | --- |
| `patch` (required) | string | The patch text |

This is the Codex `apply_patch` format that GPT models are trained on.

```
*** Begin Patch
*** Update File: src/app.py
@@ def greet(name):
     """Say hello."""
-    return "hi " + name
+    return f"hello {name}"
*** Add File: notes/todo.txt
+first line
+second line
*** Delete File: old.txt
*** End Patch
```

Format:

* Starts with `*** Begin Patch` and ends with `*** End Patch` (surrounding blank
  lines are ignored). Blank lines between operations are ignored.
* `*** Add File: <path>`: every following line starts with `+`; the file ends
  with a newline. Fails if the file exists.
* `*** Delete File: <path>`: fails if the file does not exist.
* `*** Update File: <path>`, optionally followed by `*** Move to: <new path>`
  (fails if the target exists). Then hunks:
  * `@@ <anchor>` starts a hunk. The anchor line is optional and is searched
    for first, from the end of the previous hunk. The first hunk may omit `@@`.
  * Hunk lines start with a space (context), `-` (remove) or `+` (add). An empty
    line counts as empty context.
  * `*** End of File` after a hunk anchors the hunk at the end of the file.
* Matching tries an exact comparison, then ignoring trailing whitespace, then
  ignoring leading and trailing whitespace. The first tier with a match wins and uses the first match at or after the
  cursor; later matches in that tier are reported, e.g. `a.py: hunk 1 context also matches lines 5, 9; applied at
  line 2`. A hunk with no old lines is inserted after its anchor, or appended at the end of the file with no anchor or
  with `*** End of File`.
* An Update with no hunks is allowed only with `Move to`.
* Every operation is validated against the files first, and writes happen only
  if all pass, so a patch applies completely or not at all (a failure while
  writing is not covered). Parent directories are created. Patches over
  1,000,000 characters are refused.
* `Add File` fails if the destination exists (and is rechecked before writing).
  Missing hunk context rejects the whole patch with a near-match; repeated context applies at the first match and is
  noted in the result.
* Result: one line per operation, e.g. `updated src/app.py (1 hunks)`,
  `added notes/todo.txt (2 lines)`, `deleted old.txt`,
  `updated a.py → b.py (1 hunks)`. Version lines follow for the resulting files.
* The result's `diff` (UI-only, never sent to the model) is one unified diff per
  file, shaped like `git diff`: a `diff --git a/<old> b/<new>` line, then
  `---`/`+++` headers (`/dev/null` on the missing side of an added or deleted
  file) and hunks with real `@@ -a,b +c,d @@` ranges in that file's own
  numbering. A pure move keeps only the `diff --git` and `---`/`+++` lines.
  Clients show a section per file with a `path +N −N` header when the patch
  touches more than one file, the real old/new line numbers, and no
  `*** Begin Patch`, `*** Update File` or `diff --git` scaffolding row.
* All paths, including `Move to`, go through the workspace check. Operations are
  checked against the files as they are on disk, not against earlier operations
  of the same patch.

## write

Create a file or replace its whole content.

| Parameter | Type | Meaning |
| --- | --- | --- |
| `path` (required) | string | Created with parent directories |
| `content` (required) | string | The complete file |

Result: `created <path> (N lines, B bytes)` or `overwrote <path> (...)`. The
description tells the model to prefer `edit` for existing files. A destination
that appears while a create is in progress is refused. No approval is requested.

## ask

`ask {questions: [...]}` asks the user one or more questions and waits for the
answers. It is a task tool, not a control tool and not an approval. A request
carries 1-5 questions. In the TUI they are pages; questions, option labels and
optional previews wrap without a line limit. Focus the card with `alt+w` and use
Page Up/Page Down to scroll its content when it does not fit. NSH shows the
questions in one scrollable card. The answer fields and submit controls can be
reached by scrolling; drafts stay with their questions. In the TUI and Rune desktop, a question sits above the
normal composer, whose placeholder says **Add more details here**. Type or dictate in the composer to answer in
your own words or add context to a selected option. Options have the keys first: Up/Down
move, and a single-choice answer follows the highlight (Left/Right also move it on a lone
question); Space and Enter both lock the answer and go on, so Space sends a lone question at once
and opens the review after the last page; a number or a click chooses a single choice and goes on
(on a multi-select it ticks). Single-choice options use a bare selected dot (`•`), without square brackets. A
multi-select shows checkboxes and "Select all that apply"; arrows move, Space ticks and stays, and
Enter locks the ticks and goes on (with nothing ticked, Enter ticks the highlighted option and
stays). Typing, or
Down from the last option, moves into the line, and Space types normally there; Up or Esc returns
to the options. A question with
no options starts in the line. With several
questions, Left/Right and `Alt+Left`/`Alt+Right` change pages in the TUI while the options have
the keys (NSH has no page keys and uses its Back/Next buttons), and Left/Right move the caret in
the line. The last page is a review listing every question and its answer, where Space does
nothing and Enter sends the whole reply. The composer's own draft and attachments are kept separately and come
back afterwards. Long pasted text is included in the answer; images cannot be attached to an answer. The question
card does not show an elapsed timer.

Rune shows questions from the viewed session and its descendants in the dock on desktop and phone,
labelling a descendant's card `in child: …`. Each question has its own free-text draft, alongside
its options; Answer is enabled only when every question has a selection or text. The complete reply
goes to the asking session. A failed POST leaves the selections and drafts available for retry;
a successful reply clears them and the waiting card. Long question lists scroll inside the card.

```jsonc
// arguments
{"questions": [
  {"id": "db", "question": "Which database?",
   "options": [
     {"id": "pg", "label": "PostgreSQL", "preview": "Version 16 and extensions"},
     {"id": "lite", "label": "SQLite"}
   ],
   "multiple": false,
   "allow_free_text": true},
  {"id": "notes", "question": "Anything else?"}   // no options: free text
]}

// reply submitted through Core
{"answers": [
  {"question_id": "db", "selected": ["pg"]},
  {"question_id": "notes", "text": "Keep migrations small."}
]}
```

The `ask` tool's `parameters` is the question JSON Schema. The reply is one
object; every question appears exactly once:

```jsonc
{"type": "object", "additionalProperties": false, "required": ["answers"],
 "properties": {"answers": {"type": "array", "minItems": 1, "items": {
   "type": "object", "additionalProperties": false, "required": ["question_id"],
   "properties": {"question_id": {"type": "string"},
                  "selected": {"type": "array", "items": {"type": "string"}},
                  "text": {"type": "string", "maxLength": 2000}}}}}}
```

| Question field | Meaning |
| --- | --- |
| `id` (required) | Stable within the request: 1-64 characters `[A-Za-z0-9_.:-]`, starting with a letter or digit. Duplicates are rejected. |
| `question` (required) | Non-empty text, at most 2,000 characters. |
| `options` | Up to 10 `{id, label, preview?}` entries; option IDs are unique within the question, labels are at most 100 characters and previews 1,000. Omit or use `[]` for free text. |
| `multiple` | Boolean, default `false`. `true` allows several selected option IDs and requires options. |
| `allow_free_text` | Accepted for compatibility. Every question accepts free text, alone or in addition to selections; the flag is normalized to `true`. |

Limits are 5 questions per call and 2,000 characters per answer text. Tool
arguments are validated completely before a pending request exists; a malformed
request is an ordinary tool error, so the model can correct itself.

Every question must be answered. `selected` holds option IDs (single-select
allows at most one; multi-select at least one unless free text is also present),
and `text` is the free-text answer. A question with options can be answered by
text alone, so the user can write their own answer instead of choosing. Unknown
question or option IDs, duplicate or missing answers, invalid selection counts
and oversized values are rejected before the wait resolves.

The wait has no tool-specific timeout: it ends with an answer, or with
cancellation when the turn is interrupted, its session or project is deleted, the
daemon shuts down, or the enclosing `code` cell times out or is cancelled. A
daemon crash also closes it: startup recovery publishes `question.replied` with
`outcome: "cancelled"`, so the old id cannot resume the turn. A cancelled
question publishes `question.replied` with `outcome: "cancelled"` and a
reason; a late answer cannot resume the work (409 while the session exists, 404
once it is deleted). Each request resolves exactly once, so duplicate or
conflicting replies create no second result or event. Recent resolutions are
remembered in a bounded tombstone set; an id older than that gets 404 and still
changes nothing. If the answer was durable before the crash, recovery restores
that answer as the call's result instead of inventing a cancellation.

The model-visible result is one JSON object keyed by question id. Its size is
bounded by the question/answer limits; generic text clipping is not applied to
this structured result, so valid answers remain complete, parseable JSON:

```json
{"db": {"selected": ["pg"], "labels": ["PostgreSQL"], "text": null}}
```

It is subject to the shared 30,000-character clip as a defensive backstop; the
validated limits keep a normal reply well below it.

`question.asked`/`question.replied` are stored session events and are attributed
to the asking session and tool call. Endpoints:
`GET /api/question`, `GET /api/session/{id}/question`, and
`POST /api/session/{id}/question/{qid}` ([api.md](api.md#endpoints)). The CLI
shows the questions, collects answers and submits them; the inspector shows the
request, reply or cancellation, and pending status. Child questions belong to the
sub agent and appear on its parent's descendant event stream.

Granted like any task tool: `ask` is in `DEFAULT_TOOLS`, so an agent that omits
`tools` gets it, while an explicit list or a session switch controls it. A session
snapshot stored before `ask` existed does not gain it. Inside `code`, `ask` is
available only when the caller has it, and questions it creates are attributed to
the nested call id.

## code

Prefer code for multi-step inspection, independent tool batches and processing
large results down to relevant evidence. Single simple operations should stay direct. Scouts grant code with only their read-only nested tools.
See [agents.md](agents.md#choosing-code-mode) for rollout and evaluation.

`code {code, kernel_id?, timeout_s?}` runs Python in a persistent Monty 1.1.0
sandbox, not full CPython. Omit `kernel_id` for a session-private kernel (created on
first use); pass a live `krn_…` to share with a sub agent you wait on (it is told the id and one variable name to
use, e.g. `scout_results`; never share with a background sub agent), or launch that sub agent with
`session(..., wait=true, share_kernel=true)`. Forks cannot borrow another session's kernel.
The kernel id is in every result's first line (`kernel krn_… · In [N] …`), which is how a session learns its own. Variables persist between cells. Kernels survive session deletion,
but archiving their owning session tree releases them, as does daemon shutdown.
Variables are memory-only: cell history and outputs are durable, but no kernel
checkpoint is saved to disk. Between cells, a trusted idle heap snapshot is kept
in memory and restored into a fresh worker checkout. This resets Monty's per-checkout
suspension counter without replaying source or tool calls. Workers are recycled after
each checkout. Unarchiving creates a fresh kernel on the next code call.
An owned kernel busy in another tree makes archive refuse until it is idle;
merely borrowing another tree's kernel does not transfer ownership. One cell runs at a time per kernel; waiting for a busy kernel counts toward the timeout.

At launch, a sub agent or fork starts its own default kernel with a copy of its launcher's variables (including `outputs`), taken when it is launched without waiting for a busy launcher cell. The heap stays in the sidecar by reference until the child's first cell, while Core keeps only the heap metadata; the copy is not listed by `GET /api/kernel`, takes no worker slot and does not count towards `MAX_KERNELS` until then. A launch copy retries a few times if the parent checkpoints between its snapshot and metadata, then leaves the child empty. `share_kernel=true` stays explicit borrowing and takes no copy; children without `code` and external-worker children take none. Pending copies are bounded to 256 entries and 256 MB of distinct snapshot bytes (siblings share one snapshot); the oldest is dropped with its Core metadata and the child then starts empty, logged. Unused copies are dropped with the child's tree, and after a sidecar restart a pending copy is lost so the child starts empty without error.

Every kernel also has synchronous built-ins `share(name, value)` and `shared(name)` / `shared()` (no `await`). They read and write one in-memory store per root session tree, keyed by the calling session's root even when borrowing a kernel, capped at 16 MiB per tree. Values are plain data (`str`, `int`, `float`, `bool`, `None`, `list`, `dict` and nested; dict keys `str`, `int`, `float`, `bool` or `None`) deep-copied on write and read; other types raise `TypeError` naming the type and location. Names are non-empty strings of at most 100 characters. A write over the cap changes nothing and errors with the value size, current size and cap; replacing a name frees its old size first. `shared()` lists `{name, type, size, writer}` (items for list/dict, characters for str, otherwise `None`), and `shared(name)` returns a copy. A missing name raises `KeyError` listing up to 20 existing names (then `and N more`), adding the "kept in memory only" restart wording when the root predates this Core or the sidecar restarted. Entries record the writer session and time. The store is dropped when its root session tree is archived or deleted, moves to the successor at a root handoff (carried sub agents move with it), and is lost when Core or the sidecar restarts; `GET /api/session/{id}/shared` shows it. A finished child's report ends with one line naming values last written by that child or its descendants and still stored (`shared: name (type, size), …`, at most 20 names then `and N more`); no line when none. Existing sessions keep their frozen `code` definition: session snapshots store tool definitions at creation and `sync_tool_definitions` (`snapshots.rs`) only adds missing tools.

Limits (`kernels.py`): `MAX_KERNELS = 256` registered kernels (idle ones are heap snapshots and hold no
process) and `MAX_WORKERS = 16` Monty worker processes held at once. A cell that needs a worker while all
16 are in use waits for one (a semaphore around checkout and hold; nested tool calls never need a slot, so
waiting cannot deadlock). Waiting for a slot and starting the worker are not counted in `timeout_s`: its clock
stops while the worker is made ready (the wait is unbounded, but an interrupt still cancels it, and slot holders are
bounded by their own timeouts). At the kernel cap a new kernel evicts
the least recently used **idle** kernel (lock free; last use is tracked per kernel) whose creating session is not running a
turn (the runtime passes `is_active`, true for a session in its running-turns map). A later call naming an evicted id fails with
`kernel <id> was reclaimed (idle, limit reached); its variables are gone` (the last 1024 evicted ids are
remembered). If a session's default kernel was evicted, its next call gets a fresh default kernel and the
result begins once with a note that the previous one was reclaimed. If every kernel is busy or owned by a
running session the call fails.

In the desktop timelines, an expanded Code tool shows the cell source rather
than its potentially large result. A notice marks the hidden result; raw view
reveals it without changing the model's context.

```python
import asyncio
results = await asyncio.gather(read(path="README.md"), bash(command="git status --short"))
print(results[1])
len(results[0])
```

Inside `code`, opt into a dictionary instead of display text with `capture=True` on foreground `bash` or
`bash_output`. No automatic execution, shell interpolation or extra permissions. A page contains up to 30,000
characters of combined stdout/stderr decoded as UTF-8 without headings, progress folding or a missing middle.
The variables persist; print the evidence needed before acting on it. For example:

```python
p = await bash(command="git diff --name-only", capture=True)
text = p["output"]
while p["remaining"]:
    p = await bash_output(job_id=p["job_id"], offset=p["next_offset"], capture=True)
    text += p["output"]
print(p["status"], p["exit_code"], p["signal"], p["warning"], p["dropped"])
paths = [name for name in text.splitlines() if name.endswith(".py")]
print(paths[:10])
```

`remaining` counts currently retained, unread characters; `dropped` counts unavailable characters. For a live job
check `status` as well. A later cell can pass a selected path to `await read(path=paths[0])`. Plain tool calls
still return strings: for example `hits = await grep(pattern="TODO", output="files")`. The shell dictionary is a
cell return value; the nested record keeps the text and shell metadata separately. When a cell fails, captured
results kept in `last_outputs` retain that same dictionary shape, including empty output and page coordinates.

Only the caller's granted task tools are available inside cells; `code` and
control tools such as `session` are excluded. Each function takes keyword
arguments and returns the usual text result. It runs in the caller's directory
and uses the caller's approval policy. Saved tool references cannot retain a
previous caller's permissions. `code` itself asks no approval; nested calls do.
A nested call uses the same pre-hook, modified-input approval, execution and
post-hook pipeline as a direct call. Hook notices reach ordinary visible context;
the raw nested result remains retained unless the cell prints it.
A failed or denied tool raises catchable `RuntimeError`. Each finished nested
call emits `code.call` with arguments, output, error, kernel, cell, index and
parent call id; a call stopped by a timeout or interrupt has an error and no
output. `code.cell` records the finished cell, source, stdout and value. These
events are durable in the calling session, even when intermediate output is
omitted from the model's context.

Results label the kernel id, cell number, duration and call count, followed by
stdout, the final expression's repr and a summary of nested calls. Errors show
the exception's last line. Stdout and results are clipped with explicit notices.
Printed stdout over 10,000 characters is clipped to 5,000 head + 5,000 tail and the result to 12,000. The full
stdout is kept as `outputs["code:In[n]"]` (also `outputs["code:last"]` and the `last_stdout` alias) when it fits the
300,000-character retention budget, with the notice `[stdout 48,000 → 10,000 chars; full text in outputs["code:In[7]"]
and last_stdout]`; print a slice or filter it in the next cell. `outputs` is a plain dict per kernel, filled by
`Kernels.store_output` (bash and code output): one entry at most 1,000,000 chars, 3,000,000 in total, oldest evicted
first (a later lookup is a `KeyError`). Larger stdout is
not retained, and its head and tail are shown. Large prints get a filtering hint.

The whole-cell timeout defaults to 300 seconds (greater than zero, maximum
600), including tool calls. A timeout or interrupt cancels the cell's nested
calls before the result is reported: a running command is killed, a pending
approval is withdrawn, and no further call can change the workspace afterwards.
Monty separately bounds compute to ten seconds per feed, memory to 64 MiB,
recursion to 200 and suspensions to 1024 per fresh cell checkout. Nested calls
are independently capped at 64 per cell, including failed attempts.
No mounts, filesystem or OS handler are provided.

### The `lsp` function

`await lsp(action=..., path=..., symbol=...)` exists only inside cells: it is not a
provider tool, has no switch, and a direct call to it is an unknown tool. The `code`
description of new sessions mentions it; stored descriptions are never rewritten, though
the function is bound in older sessions too. It returns a dict (`status`, `server`,
`items`, `total`, `note`) and otherwise behaves like any nested call: tool budget,
hooks (matcher `lsp`), approval, one `code.call` event (its `output` is the dict as
JSON text) and cancellation. Cancelling a cell cancels the lookup, not the language
server. Each caller of a shared kernel uses its own directory, rules and approval.

`path` may be a directory. `definition`, `references`, `implementations`, `hover` and
`symbols` with a query (or `symbol`) then search the language projects under or
containing it, chosen by a text search inside the directory; results may come from
anywhere in those projects, and several definitions return `ambiguous`. A `symbols`
outline and `diagnostics` need a file and return `unsupported`. A path that does not
exist returns `not_found`; malformed arguments still raise.

**Result shape.** `status` is `ok`, `partial` (the answer may miss something; the note says
why), `indexing`, `ambiguous`, `not_found`, `unsupported` or `unavailable`. Each item has
`path`, `line` and `text`; `end_line` only when it differs from `line`; `count` when the line
holds more than one reference; `severity` on diagnostics. `name` and `kind` are on each item,
except for `references`, where they are once at the top. `total` counts every reference, not
every line.

Before a lookup the server is told of files created, changed or deleted on disk by anything
(renames are a delete and a create). The comparison has 0.3 s; if it does not finish, or a
result still does not match the line on disk after one retry, the status is `partial`. Rust
`diagnostics` are always `partial`: only rust-analyzer's own checks run, so use `cargo check`
for compiler errors. A file that is not of the given `language` is `unsupported`. Python
`references` include import lines and are `partial` when other lines use `.name` without being
among the results (the server cannot follow a member through an untyped value; some of those lines
may belong to something else), so check them with `grep`. A name is resolved through inherited members, trait
defaults, fields and module paths (`pkg.mod.NAME`); a re-export does not make it ambiguous.

Permissions are checked as `lsp` and, when `path` is given, also as `read` on it: a
deny on either refuses (a session grant for `lsp` does not override it), and an ask on
either prompts once. Result files are checked against the `read` rules without
prompting. Forks may call it. A user extension tool named `lsp` replaces the function
and is not auto-approved by its name.
It returns file text, so a caller without the `read` tool (not granted, or switched
off) gets `status: "unavailable"` and no language server is contacted or started.

Ordinary Python errors preserve the kernel. **Interrupts, active-cell host
timeouts, worker crashes, and resource-limit errors discard the kernel and its
variables**, with a `kernel.deleted` notice; the next default call creates a new
one. Monty cancellation closes its worker checkout. A timed-out queued cell
leaves the active kernel alone. Daemon shutdown stops any running cell, then
closes every worker and the pool. This is persistent notebook-style execution,
with no state recovery after forced cancellation or restart. A daemon crash
loses every kernel; startup recovery says so for a recovered turn that used
`code`, and preserves the durable `code.call`/`code.cell` evidence without
claiming a successful call or recreating variables.

`GET /api/kernel`, `GET /api/kernel/{id}` and `DELETE /api/kernel/{id}` inspect
and delete kernels; deleting a busy kernel returns 409. `GET /api/kernel?summary=1`
keeps the metadata and variable previews but omits retained cell bodies, for
compact client lists. Kernel metadata carries `last_used` (monotonic, for the
daemon's eviction order) and `last_used_at` (wall-clock Unix time, for clients'
relative times). Metadata retains the
last 100 cells and announces omitted cells. Variable inspection tracks assigned
names (up to 200) and returns type and repr previews (200 characters); Monty
has no `globals()`/`dir()`. This is an approximate listing, not a full Python
namespace inspector. Full cell history remains in session event logs.

The pool is started with `binary_path` set to a per-daemon launcher script
(`nexus-monty-*` in the system temp dir, mode 0700, removed at shutdown). It
`cd`s into an empty directory and runs the worker under `env -i`, so workers
never see the daemon's API keys, tokens or working directory. The worker still
has the daemon's uid and no OS-level sandbox (no seccomp or `sandbox-exec`);
containment rests on Monty having no filesystem, network or OS handler.

### Evidence and partial failures

Tools are already bound; do not import `functions`. Modules such as `subprocess`,
`sqlite3` and `pprint` are unavailable. Use a bounded shell command when full local
Python is needed. Inspect printed current text before editing; there is no separate
read-coverage mechanism. Do not print every result by default.

For independent lookups, gather keeps successful evidence even if a tool fails:

```python
import asyncio
results = await asyncio.gather(read(path="README.md", limit=60), read(path="optional.md", limit=60))
print(results[0][:1200])
print(results[1][:300])
```

Monty's `asyncio.gather` takes no keyword arguments. Uncaught inner tool errors
in gathered coroutines become strings prefixed `[error]`; the cell's call summary
still marks them as errors and its footer counts gathered failures. A directly
awaited tool call still raises `RuntimeError`, and errors raised by user code are
not converted. Core routes `import asyncio` and imports of `gather`, `sleep` or
`run` through a sandbox proxy; aliases persist across cells. When a cell stops at
an uncaught error, the kernel stores the outputs of the calls that **completed** in
the variable `last_outputs`, a list indexed by the call numbers listed in the error.
Index zero and slots for failed or unretained calls contain `None`; slicing works.
The error text names them, so the next cell prints what it needs instead of
re-running tools; a call that may have changed the workspace is never repeated
blindly. The total kept is bounded (`MAX_KEPT_CHARS`, 300,000 characters); the
variable is replaced by the next failed cell with retained outputs. A call still running when the cell
stops is labelled `cancelled when the cell stopped at an uncaught error`, not
`interrupted or timed out`.

Images cannot be shown from inside a cell: `read` of an image there fails with
"a code cell cannot show images; call `read` directly". A direct `read` returns
the image to the model.

The earlier shared-default parent/child smoke is historical. Sharing now uses the per-tree
`share`/`shared` store or passing the kernel id explicitly; forks always keep their own default
kernel, started with a copy of the launcher's variables.


Workspace-control delivery details: activation describes enabled tools only and
labels switched-off tools unavailable. Worktree deletion includes users in
subdirectories and daemon-owned background jobs, and ignores archived sessions;
a deletion reservation blocks
new session/project users and directory moves until removal finishes. An
unavailable working-tree status is a refusal, not evidence of a clean tree.
Git subprocess cancellation kills and reaps the process group before releasing
the operation lock. Git's NUL-delimited worktree metadata preserves unusual path
characters. External processes and other daemons remain outside these checks.

## User tools

A user tool is a Python file in `~/.nexus/tools/` or `<project>/.agents/tools/`
(the project's replaces a global one of the same name). `nexus/extensions.py`.

```python
NAME = "hello"                # optional; the file name by default (a-z, 0-9, _)
DESCRIPTION = "Greet someone."
PARAMETERS = {"type": "object", "properties": {"who": {"type": "string"}}, "required": ["who"]}
GUIDANCE = "Use to say hello."   # optional; appended to the description
TIMEOUT = 30                     # optional seconds, at most 600 (default 60)
MEMORY_MB = 512                  # optional address-space cap, 64 to 16384 (default 2048)
READ_ONLY = True                 # optional boolean, default False; required for forks

def run(args):                   # or `async def`; returns text
    return f"Hello, {args['who']}!"
```

- **The daemon never runs the file.** Metadata is read with `ast.literal_eval`,
  so `DESCRIPTION` and the others must be literals. A call runs in a child
  Python (`-I`, a scrubbed environment of `PATH`, `HOME`, `LANG`, `TMPDIR`
  plus `NEXUS_WORKSPACE`, the session directory as cwd, killed as a process
  group on timeout or cancel). This is process quarantine, not a sandbox: the
  tool can do what the user can. Printed output is kept off the result channel.
- **Granting:** an agent with no `tools:` list gets every user tool; list a
  name to grant it to a restricted agent. A name may not shadow a built-in tool
  or start with `mcp__`. Approval follows the session's permission setting and
  the permission rules (`my_tool(...)` keys are not defined; use `my_tool` alone).
- **Effects:** forks refuse user tools unless their frozen metadata declares
  `READ_ONLY = True`. Missing metadata, including older snapshots, fails closed.
  This is the tool author's declaration, not an OS sandbox.
- **Frozen per session:** a new session's snapshot stores each granted tool's
  source (`snapshot.extensions`). A running session keeps running that code. If
  the file differs on disk, the result ends with a line saying so, so the
  timeline shows it. A new session uses the current file; an agent switch
  rebuilds the snapshot from the current files.
- **Errors:** an invalid file is a `problems` row in `GET /api/extension` and an
  `extension.failed` event. A tool that raises, times out or dies returns an
  error result; it never fails the turn.
- **Switches:** user tools appear in the starting-context tools grid and take
  per-session switches. A `[tools] disabled` entry in config must be a built-in
  tool name or a well-formed user-tool name, `skill:<name>` or `mcp:<server>`; a
  name the new session's project does not have (a project-only tool) is skipped
  for that session and never drops the other entries.
- **Memory and files:** the child sets `RLIMIT_AS` to `MEMORY_MB` (a `MemoryError`
  becomes the tool's error result) and disables core dumps. The address-space cap
  is enforced on Linux only; macOS ignores it, and it is not verified there.

## Skills and the `skill` tool

A skill is a folder `<name>/SKILL.md` in `<project>/.agents/skills/` or
`~/.agents/skills/` (the project's wins a name clash, and the clash is a
`shadowed` problem). `nexus/skills/`.

Both clients keep up to 12 skills inline in the starting-context card; above that,
only `Skills [N]` remains. The heading opens the Skills list at any count, the same
list modal as Tools, MCP and Kernels and shells: a switch, the name and one cut-off
description line per skill. Enter or a click opens a skill's Markdown details under its
row (inline skill names open the list with that skill open): full description, complete
`SKILL.md` and immediate supporting file/folder names (including resources outside the
tool's readable paths). This is discovery, not permission to read arbitrary resources
through the skill tool. Space toggles the selected skill; Esc closes the list.
The Skills modal also has **Open location** (local desktop only), which reveals the skill's `SKILL.md` in the system file manager on the machine Core runs on.

```markdown
---
name: deploy                 # optional; the folder name by default
description: Ship the app. Use when asked to deploy.   # required
allowed-tools: Read Grep     # parsed and shown; not enforced yet (see below)
---
# Deploy
Instructions…  (bundled files: scripts/…, references/…)
```

- **Lenient frontmatter.** Plain, quoted, folded (`>`) and literal (`|`) scalars,
  flow and block lists, one level of nested mapping and comments are read.
  Unknown keys (`license`, `metadata`…) are kept and listed as warnings, never
  rejected. A skill is turned away only for no frontmatter block, no
  description, an invalid name, more than 256 KiB, or invalid UTF-8; the file
  is a `problems` row (`kind: "error"`).
- **Progressive disclosure.** The `skill` tool's description lists
  `` `name`: description `` lines for the skills the session started with. `skill {name}`
  returns the body inside `<skill …>`, plus the bundled files it may read;
  `skill {name, resource}` returns one file under `scripts/` or `references/`
  as text. Nothing is run. Resources resolve fail-closed: no absolute paths,
  `..`, `~`, backslashes, other folders, links out of the skill, directories,
  binaries, or files over 128 KiB.
- **The tool exists only when a skill did.** A session whose start found no
  enabled skill has no `skill` tool and gets no skill notices (start a new
  session). An agent with a `tools:` list gets it by naming `skill`.
- **Frozen index, live body.** The body is read when the tool is called, so an edit is
  loaded as it is now (the result says the file changed if it differs from the session's
  record). A skill added after the session started is not listed in its index or tool
  description, but `skill` rescans the project's skill roots for a name it does not know and
  loads it if found. `/learn` run from a session sends that session one notice naming the new
  skills (plan 59.3); other sessions are not told, and clients refresh with `skills.changed`.
  The system prompt and tool definitions are never rewritten.
- **Switches.** `skill:<name>` entries in `disabled_tools`. Before the first message the draft's
  context header switches them; from the first send the header is fixed (read-only, plan 48), and
  `/skills` (servers: `/mcp`) is the only way to switch them in a started session (both clients). Only skills the session started with can be switched; one that was off at the start
  is `locked` and a PATCH that turns it on returns 400 ("start a new session"). A mid-session
  switch injects one JSON notice, visible in the timeline, and `skill` refuses a switched-off
  skill: `{"skill_unavailable": {"name": "x"}}`, `{"skill_available": {"name": "x"}}`. The
  session JSON carries `skills: [{name, description, scope, state: on|off, locked}]`.
- **API.** `GET /api/skill` (`?project=` or `?directory=`) lists
  `{skills: [{name, description, scope, path, sha256, allowed_tools, warnings}],
  problems: [{path, error, kind}]}`; `GET /api/skill/{name}` adds `body`,
  `extra` and `files`. `skills.changed` (live only) says a `SKILL.md`, a skill
  folder or an install changed.
- **Not yet:** `allowed-tools` narrowing while a skill is active (the result
  says it is not enforced), and the `npx skills` import.

### `/learn`: installing skills

`/learn <source>` (TUI and NSH composer, `skills.learn`) takes three steps: a modal for
**This project** (`<project>/.agents/skills/`) or **Every project** (`~/.agents/skills/`);
the fetch (`POST /api/skill/preview`); then a checklist of the skills found (Select all,
Select none, Invert; installed ones are tagged, and ticking one replaces it) and
`POST /api/skill/install`. If the source named skills (`owner/repo@name`, `--skill name`) and
none of them is installed, the checklist is skipped. It copies files; there is no npx and
nothing in a skill is run. `nexus/skills/install.py`.

| Source | Meaning |
| --- | --- |
| `owner/repo`, `https://github.com/owner/repo` | every skill in the repository |
| `owner/repo@name`, `… --skill name` | one skill (`--skill` takes several names) |
| `owner/repo/path/to/skills`, `…/tree/<ref>/<path>` | only that folder (and a branch or tag) |
| `git@host:o/r.git`, `https://host/o/r.git` | any Git remote |
| `./folder`, `../x`, `/abs`, `~/x`, `file:///abs` | a local folder; a bare `a/b` is always GitHub |

A leading `npx skills add` (or `skills add`) and the options `-g/--global`, `-y`,
`-a <agent>` are accepted; any other option is refused. A remote source is a shallow
`git clone` into a temporary folder (120 s limit, no prompts, only https, ssh and git; needs
`git`). `preview` keeps that folder for 10 minutes under a `fetch_id` and returns
`{fetch_id, source, scope, requested, problems, found: [{name, description, installed,
warnings}]}`; `install` takes `{fetch_id, skills, scope, project?, overwrite?}` and releases the
fetch (a failed install keeps it). `{source, …}` without a `fetch_id` fetches and installs in one
step (every skill, or the ones the source names). Every folder holding a `SKILL.md` below the
source (five levels deep) is a skill; unusable ones come back in `problems`. The copy leaves
out `.git`, symbolic links and special files, stops at 2000 files or 20 MiB, and goes through a
staging folder, so a failure leaves nothing half-installed. An installed skill is skipped
unless `overwrite` is true, which replaces the whole folder (local edits are lost; the result
says `replaced`). Verified against `anthropics/skills@frontend-design` on 2026-10-29. The
reply is `{installed: [{name, description, path, files, warnings, replaced}], skipped, problems,
available, scope}`, and `skills.changed` is published.
