# 62 Nexus Chromium, the Nexus extension and per-session Chrome

**2026-12-04 follow-up:** desktop approval cards now take keyboard focus on arrival and when opened, with the
composer draft kept. Chrome fallback errors preserve browser-use's connection note instead of asserting that remote
debugging is off. The reported real-Chrome attachment failure remains open: Chrome 158's `/json/version` 404 is
expected for its default profile, and the investigating agent could not read `DevToolsActivePort`; whether Core has
the same restriction and a successful real-Chrome attachment are not yet verified.

**Planning only** (user, 2026-12-03). Supersedes the design direction of [9.21](09-backlog.md#921-integrated-browser-mvp-old-144-deferred)
(frame stream into the clients). Nothing here is built.

## 1. Why

The user wants to watch what the agent does in a browser without leaving Nexus, point at an element on a page and
comment on it so the agent knows exactly what is meant, and take control of the browser when needed. The agent should
browse in a browser that has none of the user's data by default, and use the user's real Chrome only when the user
allows it for that session.

## 2. Decisions (user, 2026-12-03)

- **No frame streaming from Core to clients**, and **no Chromium embedded in NSH** (CEF was considered and dropped: it
  makes one client special, breaks with a remote Core, needs a handoff between two browser hosts and adds a
  150–250 MB download). Core owns one real, visible browser window instead.
- **Nexus Chromium** is an on-demand download (Chrome for Testing, pinned), like Firecrawl and the voice models.
  It is not bundled with any app.
- On a machine with a display, Core runs it **headed and minimised**; **Show browser** in NSH restores it (and places it
  beside the Nexus window when possible). On a displayless host it runs headless. One browser for all sessions, as
  today; no relaunch to show it.
- A **Nexus extension** is preloaded into the Nexus Chromium profile: agent cursor overlay and step label, point and
  comment, take control. (Chrome for Testing still honours `--load-extension`; branded Chrome no longer does.)
- **Both browsers in one session.** The Nexus browser is the default and needs no permission. The user's real Chrome
  is reached through Chrome's remote debugging, as today, but **per session**: the agent asks with a reason, the user
  approves for the session, and Settings has a global **Always allow**. `[browser] use_my_chrome` stops being an
  either/or switch.
- **Take control:** while the user has control, the agent's browser calls wait; the agent can ask for control back, and
  the user hands it back.
- **Clients:** new UI is **NSH desktop/web only** (except Settings > Browser, which is in both; see below) (approved client-specific difference; ledger row when it lands). The
  TUI gets no new browser surface; it keeps the timeline (screenshots, comments) and answers the Chrome approval through
  the ordinary approval card. Mobile answers the Chrome approval only.

Answered (user, 2026-12-03):

- **One Nexus profile** for all sessions and projects, for now.
- **Tabs and sessions:** a session can own several tabs. A tab no session owns is ignored by the extension (no overlay,
  no comments). A session can take over any tab, so a later session can continue in the tab an earlier one used;
  ownership moves to the new session. A tab can be taken over only when its owning session is idle (no turn
  running), to avoid two agents driving one page.
- **Settings** for the Chrome permission (Always allow) and the Nexus Chromium download live in Settings > Browser in
  both clients (the TUI already has that page).
- **User-control timeout:** if the user does nothing in the browser for one minute while holding control, the agent may
  take control back.

## 3. Current state (scout, 2026-12-03)

- `nexus-core/nexus/browser.py`: one daemon-wide `browser-use` MCP process (`uvx --from browser-use[cli]==1.0.2 python
  browser_launch.py`), a single shared connection, calls serialised under one lock, tabs owned per session.
  `use_my_chrome` picks `--cli-mcp` (user's Chrome) or `--mcp` (own Chromium) for the whole process; changing a
  browser setting replaces the process on the next call.
- `find_browser()` uses an installed Chrome/Chromium/Edge or the Playwright cache; Nexus never downloads one
  (`docs/tools.md` says to install from the OS). The own browser uses a temporary profile.
- `nexus-core/nexus/browser_launch.py` only patches `Browser(headless=...)`; there is no launch-argument, profile or
  extension pass-through. Whether browser-use 1.0.2 accepts an executable path, `user_data_dir` and extension args is
  **unverified**.
- Tool schemas are frozen: `browser_exec(code)`, `browser_screenshot(full?, max_dim?)` (`browser.py:122–153`).
- Approval: `_always_asks()` / `_approve()` in `runtime.py:4266–4356`; session grants are in-memory and keyed by tool
  (`runtime.py:4458–4513`). Browser calls run without a prompt in an `allow` session today.
- `POST /api/session/{id}/prompt` accepts images (≤8, 8 MiB). `runtime.prompt(..., via=...)` exists, but the HTTP
  handler does not pass an origin; `origin: "manager"` → "via Manager" is the label precedent.
- Downloads: Firecrawl is a CLI install under `$NEXUS10_HOME/firecrawl/`; voice has `GET /api/voice` plus a consented
  download with progress and Settings rows in both clients. Voice is the closer precedent for a Settings install.

## 4. Design

### 62.1 Spike: can browser-use drive our launch? (go/no-go)

**Done 2026-12-03: GO via Core's own launch** ([reports/spike-62/README.md](../reports/spike-62/README.md), CfT
158.0.8127.107 mac-arm64). browser-use 1.0.2 takes `executable_path` and `user_data_dir` but no extra args, and its
launch opens a focus-stealing window, so Core launches Chrome for Testing itself (`--user-data-dir`,
`--remote-debugging-port=0`, `--no-startup-window`, `--load-extension`, no-first-run and anti-throttling flags), reads
`DevToolsActivePort`, creates the first window with `Target.createTarget {background: true}` (no focus steal), minimises
via `Browser.setWindowBounds`, and runs the existing launcher with `BU_CDP_URL` and `--cli-mcp`. Pitfalls:
`Emulation.setFocusEmulationEnabled` is required per page or clicks/typing are silently dropped while minimised;
run **one browser-use process per browser**, because overlapping calls in one process cross-talk (process-global daemon
name). CfT publishes no checksum file (GCS md5/crc32c only). Unverified: the real user Chrome, placing the window beside
Nexus, multiple displays/Spaces, Linux/Windows, long-running occlusion.

- [x] With browser-use 1.0.2, launch a Chrome for Testing binary with a persistent `user_data_dir`,
  `--load-extension=<dir>`, headed, then minimise it via CDP `Browser.setWindowBounds` without stealing focus on macOS.
  Confirm the agent's `browser_exec` targets the tab we expect.
- [x] Run two connections at once (Nexus Chromium and the user's Chrome) and route a call to each (a stand-in
  Chromium, not the real Chrome).
- [x] If browser-use cannot take these launch options, Core launches Chromium itself and browser-use connects over
  CDP. Recorded in [decisions.md](decisions.md).

### 62.2 Nexus Chromium download

- [x] Pinned Chrome for Testing build per platform, installed under `$NEXUS10_HOME/browser/chromium/`; persistent profile
  under `$NEXUS10_HOME/browser/profile/`; the extension under `$NEXUS10_HOME/browser/extension/`. Never in session
  storage.
- [x] `nexus browser init` plus a consented download with progress in Settings > Browser in the TUI and NSH (voice
  pattern), `GET /api/browser` reporting install state. Without it, fall back to today's system browser discovery.
  Settings rows landed in the TUI and NSH (2026-12-03).
- [x] Settings > Browser: **Clear browser data** (the profile is now persistent and shared by sessions), with
  confirmation, in the TUI and NSH (2026-12-03).
- [x] Ledger row: Nexus now downloads a browser (reverses "install from the OS, never download").

### 62.3 Two browsers and per-session Chrome permission

- [x] Tool schemas gain declared, fixed arguments: `browser: "nexus" | "chrome"` (default `nexus`) and `reason`
  (required for `chrome`). Definitions never change after a call; eligibility is checked at execution (AGENTS.md
  prefix rule).
- [x] (Core; Settings toggle is the clients' builder) A `chrome` call without a grant always asks, even in an `allow` session. The card shows the reason; answers are
  Allow for this session / Deny. Global **Always allow your Chrome** in Settings > Browser (TUI and NSH). Phone and TUI answer it
  through the existing approval card.
- [x] `BrowserService` holds up to two connections; tabs are owned by (session, browser), several per session.
  `/api/browser/tabs` reports which browser each tab is in and its owner (or none).
- [x] A session can take over any tab (a tool argument naming the tab, or picking from the tab list); ownership moves
  to it and the previous owner's timeline gets a notice. Refused with a clear error while the owning session has a
  turn running. Unowned tabs are left alone by the extension.
- [x] Config migration from `use_my_chrome`; ledger row.

Landed in Core and the clients 2026-12-03: [tools.md](../docs/tools.md#browser-tools),
[ledger](../docs/porting-ledger.md). The approval's `title` is the card heading and its `reason` the summary line above
the arguments in the TUI, NSH desktop/web and the phone's compact card. NSH desktop/web also shows the session header's
browser chip (Nexus browser / Your Chrome with Revoke, live from `browser.session`); the TUI has none (approved
difference, [ledger](../docs/porting-ledger.md)). Known gaps: takeover only sees a tab id written literally in a
`switch_tab(...)` call; the first `new_tab` into the blank startup tab of a browser is not counted as a new target, so
that tab is not owned (62.2 behaviour; changed in 62.4: a blank page a call navigates is now owned by that session).

### 62.4 Show browser and the agent overlay

- [x] (Core, 2026-12-03) Window state: headed and minimised on a display host, headless otherwise. `POST /api/browser/show`
  `{tab?}` restores and focuses the window and activates the tab, `POST /api/browser/hide` minimises it, `browser.window`
  event (409 headless, 503 not running). Not done: "beside a given screen rect". Disabled with an explanation when Core is on another
  machine ("the browser is on <host>").
- [x] (Core + extension, 2026-12-03) Extension overlay in the Nexus browser: the agent's cursor and click ripple, a label with the session and
  working/idle (the step text is not shown). Verified in Chrome for Testing: `reports/62.4/`.
- [x] (2026-12-03) NSH desktop/web: the session header's browser chip shows which browsers the session uses and offers
  **Show browser** (`POST /api/browser/show` with the session's most recent Nexus tab), **Hide** while the window is
  `normal`, and **Bring to front** for its Chrome tab, disabled with an explanation when headless or stopped, live from
  `browser.window`/`browser.tabs`. The tooltip names Core's machine when it is remote. Timeline browser steps already
  show their result screenshots.
- [x] (2026-12-04) Stale targets: the tab list, Show and Bring to front reconcile owned ids with `Target.getTargets`
  and drop pages closed outside Nexus or lost when browser-use restarted, publishing `browser.tabs`. Show falls back to
  another live tab of the session, else restores the window; Bring to front answers 410 "tab … is closed". A stale
  window target from Core's own CDP connection is a friendly 503 instead of a 500, and the window restore falls back to
  another live page. NSH/TUI toasts show Core's message.

### 62.5 Point and comment

- [x] (2026-12-03) Extension inspect mode: hover highlights an element, click opens a comment box; several pins can be sent together;
  a dragged rectangle marks a region.
- [x] (Core, 2026-12-03; clients 2026-12-03) Sent as one user message to the session that owns the tab: the comment, a short selector, role, visible text,
  URL and a cropped image. Labelled `via Browser` (generalise the `via Manager` origin; the prompt endpoint takes an
  origin). It is in the model's context and the timeline like any user message.
- [x] (2026-12-03) Extension → Core authentication: Core writes a per-launch token into the extension's config inside the Nexus
  profile; loopback only.

### 62.6 Take control

- [x] (Core + extension, 2026-12-03; clients 2026-12-03) **Take control** (extension banner and NSH chip): the user drives the page; the agent's browser calls wait,
  shown in the timeline as waiting for the user (so every client, including the phone, sees it). NSH's chip offers
  Take control (after Show browser) and says You have control with Hand back; the TUI and phone answer the same card.
- [x] (Core + extension, 2026-12-03; clients 2026-12-03; the notice has URL and title, no screenshot) The agent can ask for control back; the banner and NSH show the request. **Hand back** resumes the waiting call
  and tells the agent what changed (URL, title, a screenshot). The card with `grantable: false` has no Allow for
  session, and says Hand back / Keep control in the TUI, NSH desktop and the phone.
- [x] (Core + extension, 2026-12-03) Idle timeout: after one minute with no user input in the controlled tab, control returns to the agent
  automatically, with a notice in the timeline and the banner.

### 62.7 Phone/device emulation in a hidden browser

- [x] (Core, 2026-12-04) `new_phone_tab(url, device="iphone"|"android", width?, height?, scale?)` in `browser_exec` opens
  the page in a separate headless Chromium, launched lazily on its own temporary profile (no persistent profile, no
  extension, never shown). Presets: iPhone 390×844 @3, Android 412×915 @2.625. A second browser-harness daemon is routed
  to that browser, so the existing helpers (`js`, `click_at_xy`, `type_text`, `page_info`, `cdp`,
  `browser_screenshot`, …) drive the phone tab once it is current. `use_phone()`, `use_desktop_browser()` and
  `close_phone()` switch/close it. The visible Nexus browser always stays desktop: device metrics, touch, emulated media
  and safe-area overrides set on visible tabs are cleared after every `browser_exec`, with a result notice pointing at
  the phone helper. Phone browsers are closed on `close_phone()`, the session's turn end, session deletion/archive and
  after 10 idle minutes; their Chromium process, daemon and temporary profile are removed. Phone tabs are not owned and
  never appear in `/api/browser/tabs`, the resources view, Show or Bring to front.
- [x] (Core, 2026-12-04) Verified with a real Nexus Browser launch in a scratch home: `new_phone_tab` reported iPhone
  390×844 @3, `js('window.innerWidth')` was 390 on the phone tab and unchanged (1825) on the visible tab, and
  `close_phone()` exited the phone Chromium (return code 0) and dropped it from the session.

## 5. Open questions

None at present.

## 6. Checks

- Core: `uv run pytest -q`, `uv run ruff check nexus tests`; a test that tool schemas stay fixed while `chrome`
  calls are authorised or rejected before dispatch.
- Real launch on macOS: download, headed-minimised without focus steal, Show browser, extension loaded, persistent
  profile, both browsers in one session; headless on a displayless host.
- NSH focused web tests and screenshots (`nexus-nsh-web-screenshots`); TUI and phone approval card checked.
