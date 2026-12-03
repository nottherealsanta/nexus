# 62 Nexus Chromium, the Nexus extension and per-session Chrome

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
- **Clients:** new UI is **NSH desktop/web only** (approved client-specific difference; ledger row when it lands). The
  TUI gets no new browser surface; it keeps the timeline (screenshots, comments) and answers the Chrome approval through
  the ordinary approval card. Mobile answers the Chrome approval only.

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

- [ ] With browser-use 1.0.2, launch a Chrome for Testing binary with a persistent `user_data_dir`,
  `--load-extension=<dir>`, headed, then minimise it via CDP `Browser.setWindowBounds` without stealing focus on macOS.
  Confirm the agent's `browser_exec` targets the tab we expect.
- [ ] Run two connections at once (Nexus Chromium and the user's Chrome) and route a call to each.
- [ ] If browser-use cannot take these launch options, Core launches Chromium itself and browser-use connects over
  CDP. Record the choice in [decisions.md](decisions.md).

### 62.2 Nexus Chromium download

- [ ] Pinned Chrome for Testing build per platform, installed under `$NEXUS10_HOME/browser/chromium/`; persistent profile
  under `$NEXUS10_HOME/browser/profile/`; the extension under `$NEXUS10_HOME/browser/extension/`. Never in session
  storage.
- [ ] `nexus browser init` plus a consented download with progress in Settings > Browser (voice pattern),
  `GET /api/browser` reporting install state. Without it, fall back to today's system browser discovery.
- [ ] Settings > Browser: **Clear browser data** (the profile is now persistent and shared by sessions).
- [ ] Ledger row: Nexus now downloads a browser (reverses "install from the OS, never download").

### 62.3 Two browsers and per-session Chrome permission

- [ ] Tool schemas gain declared, fixed arguments: `browser: "nexus" | "chrome"` (default `nexus`) and `reason`
  (required for `chrome`). Definitions never change after a call; eligibility is checked at execution (AGENTS.md
  prefix rule).
- [ ] A `chrome` call without a grant always asks, even in an `allow` session. The card shows the reason; answers are
  Allow for this session / Deny. Global **Always allow your Chrome** in Settings > Browser. Phone and TUI answer it
  through the existing approval card.
- [ ] `BrowserService` holds up to two connections; tabs are owned by (session, browser). `/api/browser/tabs` reports
  which browser each tab is in.
- [ ] Config migration from `use_my_chrome`; ledger row.

### 62.4 Show browser and the agent overlay

- [ ] Window state: headed and minimised on a display host, headless otherwise. `POST /api/browser/show` restores and
  focuses the window (optionally beside a given screen rect). Disabled with an explanation when Core is on another
  machine ("the browser is on <host>").
- [ ] Extension overlay in the Nexus browser: the agent's cursor and click ripple, a label with the session and step.
- [ ] NSH desktop/web: a browser chip in the session header showing which browsers the session uses (Nexus, or your
  Chrome in a warning colour with Revoke) and **Show browser** / **Bring to front**. Timeline browser steps show their
  screenshots (check what is shown today first).

### 62.5 Point and comment

- [ ] Extension inspect mode: hover highlights an element, click opens a comment box; several pins can be sent together;
  a dragged rectangle marks a region.
- [ ] Sent as one user message to the session that owns the tab: the comment, a short selector, role, visible text,
  URL and a cropped image. Labelled `via Browser` (generalise the `via Manager` origin; the prompt endpoint takes an
  origin). It is in the model's context and the timeline like any user message.
- [ ] Extension → Core authentication: Core writes a per-launch token into the extension's config inside the Nexus
  profile; loopback only.

### 62.6 Take control

- [ ] **Take control** (extension banner and NSH chip): the user drives the page; the agent's browser calls wait,
  shown in the timeline as waiting for the user (so every client, including the phone, sees it).
- [ ] The agent can ask for control back; the banner and NSH show the request. **Hand back** resumes the waiting call
  and tells the agent what changed (URL, title, a screenshot).

## 5. Open questions

1. Shared persistent profile: should all sessions share one Nexus profile (logins carry over), or one per project?
2. A comment on a tab no session owns (the user opened it): pick a session from the extension, or the most recent?
3. Settings for the Chrome permission and the Nexus Chromium download: NSH only, or also the TUI's existing
   Settings > Browser (it already has browser settings)?
4. Should a waiting browser call while the user has control time out?

## 6. Checks

- Core: `uv run pytest -q`, `uv run ruff check nexus tests`; a test that tool schemas stay fixed while `chrome`
  calls are authorised or rejected before dispatch.
- Real launch on macOS: download, headed-minimised without focus steal, Show browser, extension loaded, persistent
  profile, both browsers in one session; headless on a displayless host.
- NSH focused web tests and screenshots (`nexus-nsh-web-screenshots`); TUI and phone approval card checked.
