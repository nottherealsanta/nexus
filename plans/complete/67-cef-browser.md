# 67 — CEF browser engine, launched by Core

**Status: in progress** (user decisions 2026-12-07 and 2026-12-08, §2). Steps 1–6 done on macOS and merged to `main`
(engine repo `nottherealsanta/nexus-browser-engine`, release v0.1.3 pinned); step 8 (engine selection) done
2026-12-08. Remaining: step 7 (Linux and Windows engine builds, displayless mode, native `nexus-rune` there), plus
the real-hardware checks listed under §5 and in steps 4–6. The former step 8 ("retire Chrome for Testing and the
extension") is **withdrawn**: Chrome for Testing stays a first-class selectable engine (D9). Reference:
`references/opencode-rune`
(`apps/browser-engine`, `crates/browser-pane`; MIT, CEF is BSD-3-Clause), clone with
`git clone https://github.com/anomalyco/opencode-rune references/opencode-rune`.

## 1. Goal

Replace Chrome for Testing as the **Nexus browser**, on every platform, with a CEF engine ported from
opencode-rune:

- **Core launches and owns it**, as it owns Chrome today. The agent keeps driving it with `browser_exec` /
  `browser_screenshot` through browser-use over CDP.
- The **Rune desktop app shows live tabs** in its browser pane. Frames are shared on the GPU (IOSurface on macOS),
  with mouse, keyboard, scroll and IME passed through. Today the pane shows a screenshot refreshed every 2 s.
- **TUI-only users see the browser without asking.** When the agent opens a tab and no live viewer is attached,
  Core opens a browser window (§4.4). There the user can click, take control and **point and comment**.
- Web, PWA and phone clients, and remote Cores, keep today's screenshot pane.
- **The engine ships with Nexus.** It is built in its own repository and installed by `install.sh`, like
  `firecrawl-local` (§4.6).

`nexus` with no arguments still launches the TUI.

## 2. Decisions

| # | Decision |
|---|---|
| D1 | Core starts the CEF engine; the Rune app does not own it (user, 2026-12-07). |
| D2 | The TUI stays the default client for now (user, 2026-12-07). |
| D3 | **CEF everywhere** (user, 2026-12-07; amended 2026-12-08): macOS, Linux, Windows, displayless hosts (SSH, servers) and the phone-emulation browser. Chrome for Testing and the Nexus Chrome extension are **not** removed: CfT is a selectable engine (D9). The user's own Chrome (`browser: "user"`, attach with approval) is a different feature and stays. |
| D4 | One browser identity: the CEF engine *is* "Nexus Browser". Same tools, same profile location, same API routes and events; the engine is an implementation detail behind them. |
| D5 | The TUI user's browser window is a small **Rune window** that reuses the pane's code (user took the recommendation, 2026-12-07). |
| D6 | **Point and comment moves out of the extension** into the viewer, with a picker injected through CDP (user took the recommendation, 2026-12-07). |
| D7 | **The engine is part of the Nexus install**, built and released from its own repository, `nottherealsanta/nexus-browser-engine`, the same way as `firecrawl-local-builds`. No separate consent download (user, 2026-12-07). |
| D8 | **No "Show browser" command in the TUI**: the window just opens when it is needed (user, 2026-12-07). |
| D9 | **The engine is selectable** (user, 2026-12-08): `browser.engine` is `auto` (default; D3's original precedence CEF → CfT → system), `cef`, `chrome-for-testing`, or `system`. It selects only the agent's Nexus browser. `auto` is unchanged; an explicit engine that is not installed fails with a clear error and never falls back. Rune's live pane stays a CEF capability; other engines keep the screenshot/status path. `NEXUS_BROWSER_ENGINE` remains the CEF candidate. |

## 3. What exists

**Nexus today** (`nexus-core/nexus/browser*.py`, `docs/tools.md` 222–450, `docs/api.md` 197–212):

- `browser_install.py` downloads pinned Chrome for Testing 158 into `$NEXUS10_HOME/browser/chromium/<ver>/` after
  consent (`nexus browser init` or Settings), and makes an ad-hoc-signed `Nexus Browser.app` copy on macOS.
  The profile is `$NEXUS10_HOME/browser/profile/`.
- `browser_launcher.py` launches it with `--remote-debugging-port=0`, reads `DevToolsActivePort`, opens minimized
  (or `--headless=new` with no display), and closes it through CDP `Browser.close`.
- `browser.py` runs browser-use 1.0.2 through `uvx` over MCP stdio, one process per browser, with `BU_CDP_URL`
  pointing at it. Core's own small CDP client (`browser_cdp.py`) uses `Target.getTargets/createTarget/closeTarget/
  activateTarget/attachToTarget` and `Page.captureScreenshot`. **Tab ids in the API are CDP target ids.**
- Phone emulation uses a second hidden headless browser with a temporary profile (`browser_launcher.py` 77–113).
- The **Nexus extension** (`docs/tools.md` 328–450) adds the overlay bar, show/hide, take/hand back control, idle
  detection and **point and comment**: element or region pins, text or held-Space voice comments, sent to the
  session as ordered text and chip parts. It talks to Core over `/api/browser/ext/connect` with a per-launch
  loopback token.
- Clients: Rune `browser_pane.rs` (screenshot, show/hide, front, take/hand back, close), TUI Resources modal
  (screenshot preview, `x` close, `f` front), NSH (frozen) the same.
- Install model to copy: `install.sh` downloads `firecrawl-local` pinned at 0.1.1 from
  `nottherealsanta/firecrawl-local-builds` releases and verifies it (`docs/development.md` 280–292,
  `docs/tools.md` 764ff). `NEXUS_FIRECRAWL_BASE` overrides the source; `nexus firecrawl init` is the build
  fallback.

**opencode-rune** (scout brief 2026-12-07):

- `apps/browser-engine`: separate Rust binary and helpers, in their own `.app`, pinned to `cef`/`cef-dll-sys`
  156.4.0 (CEF 156.0.26, Chromium 156.0.8078.88; Spotify's prebuilt minimal CEF distribution, hash-pinned in
  `scripts/package-release.sh`). Release archives are about 128 / 131 / 142 MB (macOS / Linux / Windows).
- **Every browser is windowless (OSR).** macOS frames are IOSurfaces sent over Mach ports
  (`crates/browser-pane/src/mach_pipe.rs`); Linux uses dmabuf, Windows D3D11 shared textures; BGRA bytes are the
  fallback everywhere. Our Rune pin already has `rune_media::NativeSurface::from_iosurface`
  (`crates/rune-media/src/native_surface/macos.rs:35`).
- Control protocol: line-delimited JSON over a private Unix socket (AF_UNIX on Windows too)
  (`crates/browser-pane/src/protocol.rs`, `transport.rs`, engine mirror in `apps/browser-engine/src/wire.rs`):
  tabs, navigation, resize, input, prompts, downloads, permissions, popups, find, CDP calls, frames.
- **CDP is internal only:** `--remote-debugging-pipe` inside the engine; external debugging switches are stripped
  (`cef_runtime.rs` 188–209). Extensions are an MV3 shim over that pipe, not Chrome's own extension system.
- Lifecycle: lazy start, 15 s reconnect grace, exits after 60 s with no tabs; locked profile falls back to a
  temporary one.
- No windowed mode exists.

## 4. Design

```mermaid
flowchart LR
  Core -->|spawn, profile, tokens| Engine[nexus-browser-engine - CEF, all tabs OSR]
  BU[browser-use] -->|CDP ws + token| GW[CDP gateway in engine]
  CoreCDP[Core browser_cdp] -->|CDP ws + token| GW
  GW --> Engine
  Engine -->|GPU frames, input back| Pane[Rune desktop pane]
  Engine -->|GPU frames, input back| Win[Rune browser window, TUI users]
  Core -->|screenshots via CDP| Remote[Rune web / phone / remote, TUI preview]
```

### 4.1 The engine (`nottherealsanta/nexus-browser-engine`)

A new repository, ported from `apps/browser-engine`, with the matching engine-side protocol types. It is a
separate repository because CEF is large, builds slowly and releases on its own schedule, the same reasons
`firecrawl-local-builds` is separate. CEF never enters the Nexus, Rune or TUI build.

- Keep: CEF runtime setup, helpers, OSR handlers, frame senders for all three platforms (IOSurface/Mach, dmabuf,
  D3D11, BGRA), input, downloads, permissions, dialogs, popups, find, profile lock handling.
- Drop: the MV3 extension shim (§4.5), opencode-specific installer/trust code, the 60 s no-tab exit (Core decides
  lifetime).
- Add:
  - **`--control-socket <path>`**: the JSON protocol, served on a Unix socket under `$NEXUS10_HOME/run/` (mode
    0600). A **viewer** (the Rune pane, or the window from §4.4) authenticates with a per-launch token that Core
    passes it.
  - **CDP gateway**: a WebSocket on `127.0.0.1:<ephemeral>` that requires a per-launch token in the URL path
    (`ws://127.0.0.1:P/devtools/<token>/browser`), brokers to the internal pipe, and implements what CEF's OSR
    browsers lack. Most importantly, `Target.createTarget`, `closeTarget` and `activateTarget` become engine tab
    operations, so new tabs are OSR tabs the viewers can show. It writes the port and token to a 0600 file, so Core
    finds it the way it reads `DevToolsActivePort` today. This is stricter than today's unauthenticated Chrome port.
  - **Tab ids**: the gateway reports CEF's DevTools target ids, so the API keeps "tab id = CDP target id".
  - **Displayless mode**: on hosts with no display (SSH on macOS, Linux servers), the engine runs CEF OSR without
    a window server (Linux: Ozone headless). Tabs render, screenshots and input work, and no viewer can attach.
- Headless by default: with no viewer attached, tabs still render offscreen, so `Page.captureScreenshot` and agent
  input work. This replaces both "headed but minimized" and `--headless=new`.
- Same engine binary for the phone-emulation browser: a second process with a temporary profile.

### 4.2 Core

- `browser_install.py` / `browser_launcher.py`: find the engine where `install.sh` put it
  (`$PREFIX/lib/nexus/browser-engine/<ver>/`); `NEXUS_BROWSER_ENGINE=<path>` points at a local build. `browser.engine`
  picks CEF, Chrome for Testing or a system browser, with `auto` keeping the original precedence (step 8, D9). The
  consented Chrome for Testing download, `Nexus Browser.app` copying and the system-Chrome fallback stay.
  `nexus browser init` stays as the repair/install path (download the pinned release, like `nexus firecrawl init`), and
  `--engine cef|chrome-for-testing` installs one engine with no fallback.
- `browser_launcher.py`: spawn the engine with the persistent profile, control socket and tokens. Read the gateway
  port, set `BU_CDP_URL` to the gateway URL, and keep graceful shutdown (`Browser.close`, then terminate). The
  restart and crash notices stay as they are.
- **Phone emulation**: a second engine process with a temporary profile, as today with Chrome. No viewer ever
  attaches to it.
- **New API for viewers:** `GET /api/browser/viewer` returns the control socket path and a viewer token. Only
  local clients get it (loopback, same machine as Core). Remote clients get `404` and keep screenshots. The token
  dies with the engine.
- **Opening the window (D8):** browser pages start hidden in the background. When the agent shows a page
  (`show_browser()`) or fronts a tab, the host has a display, and no viewer is attached, Core shows it in a viewer.
  A connected local Rune desktop app registers its event stream (`POST /api/browser/client`); Core sends
  `browser.open`, Rune opens and focuses a `Tab::Browser` beside the owning session's tab, and Core never starts
  `nexus-rune --browser-window` beside it. With no Rune app attached (or after it quits) the standalone window is
  the fallback. Creating a tab does not show anything by itself. The existing `show_browser()` /
  `hide_browser()` helpers and `POST /api/browser/show|hide` open and close the viewer as they do the Chrome window
  today. If the user closes the window, it stays closed until the next front or `show_browser()`. No new TUI
  command.
- The existing routes (tabs, front, close, control, screenshot) and `browser.*` events keep their shapes, so the
  TUI, web and phone clients need no protocol change.

### 4.3 Rune desktop pane

- `browser_pane.rs`: when `/api/browser/viewer` answers, connect to the control socket and show the tab's
  `NativeSurface` instead of the screenshot. Send pointer, wheel, key, IME and resize (with backing scale). Use the
  toolbar above the page, in live and screenshot modes: refresh, title/URL with loading, error and agent status,
  open in browser, browser-wide pages-prefer-dark, comment/animation/Send all and a pins dropdown, then
  show/hide/front and close. Refresh, dark preference and commenting need the live viewer. The dark preference
  lives in memory in the viewer and is re-sent on reconnect, as is the display-refresh frame rate (`SetFrameRate`,
  from `FrameEncoded::refresh_hz`, rounded and clamped to 30..=240). The live surface is full-bleed under the strip
  (`surface_unscaled`, top-left anchor); the view resizes only for >0.5 pt or >0.01 scale changes. A narrow strip
  collapses Pause / Send all / Pins (then the window actions) into a ⋯ menu instead of clipping.
- Port from `crates/browser-pane`: `protocol.rs` / `transport.rs` (client side), `mach_pipe.rs`, `dmabuf.rs`,
  `frame.rs`, `surface.rs`, input mapping. Leave out `installer.rs`, `source.rs` and `sidecar.rs` (Core launches
  the engine). Adapt to our Rune pin `e071ec47`; opencode-rune's pin `08c30955` is not in the public Rune history,
  so port by hand.
- **Input ownership:** typing in the live pane is user input. Control is shared (plan 68 D2, which supersedes the
  take/hand-back rule this step first assumed): input goes straight to the page, and Core soft-yields agent actions
  around recent user input.
- On wasm, phone, or a remote Core: the screenshot pane with the same toolbar, live-only controls disabled.
- macOS is the first target. Native Rune on Linux and Windows (needed for the pane and the window there) is its own
  step (§5 step 7).

### 4.4 The browser window for TUI-only users (D5, D8)

CEF browsers are either windowed or OSR from creation, and the engine keeps every tab OSR, so a "normal Chrome
window" does not exist. The window is a **second viewer**: `nexus-rune --browser-window` runs a small Rune window
that contains only the browser view (tab strip, URL/title, the live surface, the control bar and comment tools). It
uses the same code as the pane, so the look and behaviour match by construction. Core starts it (§4.2) and places it
beside the terminal running Nexus where it can (the open placement item from plan 62).

`install.sh` therefore installs the `nexus-rune` binary alongside the TUI on desktop platforms.

### 4.5 Point and comment, overlay and control without the extension (D6)

The engine does not run Chrome's extension system, so the Nexus extension's job moves:

- **Page side:** a content script injected by the engine through CDP into an isolated world
  (`Page.addScriptToEvaluateOnNewDocument` with `worldName`) draws the hover highlight and pins and reports the
  picked element (selector, role, name, text, box, clipped `outerHTML`) through a `Runtime.addBinding` binding.
  The page cannot see or call it. This is the extension's content script ported to plain JS.
- **Viewer side:** the overlay bar (agent working / your turn / Take control / Hand back), comment popovers, Stack,
  Send and voice comments (held Space) become native UI in the Rune viewer, in the pane and the window alike. The
  viewer records voice with Rune's audio input, so the page never gets the mic.
- **Core side:** comments arrive at the existing comment route and become the same ordered message parts as today
  (`docs/tools.md` 366–410). The extension's token-guarded WebSocket is replaced by the viewer's authenticated
  control channel, and Core checks ownership the same way.
- Idle detection (the user's real input in a controlled page) is reported by the viewer, which sees the input
  first.

### 4.6 Building and shipping (D7)

In `nottherealsanta/nexus-browser-engine`:

- `scripts/fetch-cef.sh` downloads the pinned CEF minimal distribution for the target (hash-pinned, as
  opencode-rune's `package-release.sh` does).
- `scripts/build.sh` builds the engine and its helpers and assembles the platform package. On macOS that is
  `Nexus Browser Engine.app`: the CEF framework, helper apps (GPU/renderer/plugin/alerts) and the entitlements from
  opencode-rune's `entitlements.plist` (JIT, unsigned executable memory, disabled library validation, audio input,
  camera). Linux gets a directory, Windows a zip. It strips unused locales and SwiftShader (opencode-rune saves
  about 40 MiB) and signs ad hoc on macOS. Developer ID signing and notarization come with signing Nexus itself.
- GitHub releases carry `nexus-browser-engine-<ver>-<os>-<arch>.tar.gz` per platform and a `SHA256SUMS`.
- Licences: keep opencode-rune's MIT notice in file headers; ship `NOTICE` with CEF's BSD-3-Clause and Chromium's
  notices.

In Nexus:

- `install.sh` (checkout and release installs) downloads the pinned engine release for the platform from the
  engine repo, verifies `SHA256SUMS` and unpacks it under `$PREFIX/lib/nexus/browser-engine/<ver>/`, exactly as it
  does `firecrawl-local`. `NEXUS_BROWSER_ENGINE_BASE` overrides the source (mirror or `file://` for
  `scripts/test-install.sh`). A failed engine download warns and continues (Nexus works without a browser) instead
  of failing the install.
- `--uninstall` removes it.
- `nexus dev browser` builds a local checkout of the engine repo and points Core at it with
  `NEXUS_BROWSER_ENGINE`.

**Why a download at all, and not just a file in the repo:** a CEF build is about 130 MB per platform and takes
hours to build from Chromium source. Even from the prebuilt CEF distribution, building it needs the ~1 GB CEF SDK.
Shipping a built engine in the install is the same trade-off already made for `firecrawl-local`.

## 5. Steps

Each step lands as its own commit (in the repository that owns the change) with its checks, and updates this file.

1. **Spike: engine + browser-use (macOS).** **Done (2026-12-07).** Created the engine repository locally at
   `~/repos/nexus-browser-engine` (commits up to `a284133`; the `nottherealsanta/nexus-browser-engine` GitHub repo is
   created in step 3); ported the engine minimally (OSR tabs, internal pipe, CDP gateway with token,
   `Target.*` mapped to tabs); built `Nexus Browser Engine.app` locally from fetched CEF 156.0.26 (268 MiB app bundle).
   Pointed a scratch Core (`NEXUS10_HOME=/tmp/...`, `NEXUS_BROWSER_ENGINE=...`) at it via `browser_launcher.py`.
   *What browser-use needed that CEF lacked:* `Target.createTarget` / `closeTarget` / `activateTarget` intercepted to
   engine OSR tabs, `data:` main-frame navigation policy enabled, synthetic `windowId: 1` for
   `Browser.getWindowForTarget` and no-op `Browser.setWindowBounds`, and multi-client CDP multiplexing with per-client
   request-ID/sessionId isolation.
   *Measured:* cold start launch → `NexusGatewayPort` ~129 ms median, → first screenshot ~252 ms median.
   *Core results:* `browser_exec` (`new_tab`, `goto_url`, `click_at_xy`, `type_text`, `js`, `cdp`, `capture_screenshot`,
   `new_phone_tab` + `close_phone` on a second temp-profile engine), `browser_screenshot` (9033 B PNG artifact),
   `GET /api/browser/tabs`, `GET /api/browser/tabs/{id}/screenshot` (21147 B JPEG), `DELETE /api/browser/tabs/{id}`
   (204), and clean shutdown (`Browser.close` + terminate, no orphan `opencode-browser-engine` processes) all passed;
   `uv run pytest tests/test_browser.py tests/test_browser_control.py tests/test_browser_install.py` passed (103 tests).
2. **Core integration (complete — verified against rebuilt engine `70abee9`).** Engine discovery
   (`NEXUS_BROWSER_ENGINE`), `browser_launcher.py` (spawn with `--socket` under `$NEXUS10_HOME/run/` and
   `NEXUS_BROWSER_VIEWER_TOKEN`, `NEXUS_BROWSER_MOCK_KEYCHAIN=1`, `NexusEngine.getInfo`/`getViewers`/`viewersChanged`
   tracking, phone engine without viewer), `GET /api/browser/viewer` (loopback-only, 404 when remote/stopped/non-engine,
   token lifetime), and the `nexus-rune --browser-window` opening/hide/show rule (§4.2; guarded by `NEXUS_RUNE_BIN`
   until step 5 adds `--browser-window` to Rune).
   *Accept:* `uv run pytest tests/test_browser.py tests/test_browser_control.py tests/test_browser_install.py` passed
   (106 tests). Real-engine check against `nexus-browser-engine` (`70abee9`): `new_tab` worked, `GET /api/browser/viewer`
   returned `{socket, token, engine_version: "0.1.0"}`, wrong-token socket connection closed immediately, valid viewer
   handshake returned `hello_ok` and raised viewer count to `1` (suppressing window launch), disconnecting returned
   count to `0` and triggered `--browser-window`, and shutdown left no orphan `nexus-browser-engine` processes.
3. **Release and install (complete — verified against published `v0.1.0` release).** `install.sh` downloads pinned
   `ENGINE_VERSION=0.1.0` (`nexus-browser-engine-<ver>-<os>-<arch>.tar.gz` + `SHA256SUMS`, overridable via
   `NEXUS_BROWSER_ENGINE_BASE`), verifies checksums before installing, unpacks atomically under
   `$PREFIX/lib/nexus/browser-engine/<ver>/` (warning on missing release/platform), and removes it on `--uninstall`.
   Core (`browser_install.py` / `browser_launcher.py`) discovers the installed engine by default when
   `NEXUS_BROWSER_ENGINE` is unset, and `nexus browser init` installs the pinned engine (falling back to Chrome for
   Testing only when no engine asset is published for the platform).
   *Accept:* `scripts/test-install.sh`, browser unit tests (108 passed), and `ruff check` passed. Real-release check
   against `nottherealsanta/nexus-browser-engine` `v0.1.0`: `./install.sh` into a scratch `PREFIX` and `NEXUS10_HOME`
   installed `lib/nexus/browser-engine/0.1.0/Nexus Browser Engine.app/Contents/MacOS/nexus-browser-engine`, and a
   scratch Core's first `browser_exec` launched that installed engine (with `NEXUS_BROWSER_ENGINE` unset) and shut down
   cleanly with no orphan processes.
4. **Live Rune pane (macOS) — Done (2026-12-07).** Viewer client in `nexus-rune` (protocol, Mach frames,
   `NativeSurface`, pointer/wheel/key/IME, cursor shape, resize with backing scale, automatic take-control on first
   input, and live-pane status/controls); engine pin bumped to 0.1.2.
   *Accept:* `cargo test` and wasm build pass; real-engine check (0.1.2 arm64) confirmed live counter frames, resize
   (`1440x900` → `1096x700` at `dpr: 2`, `1000x700` → `656x500` at `dpr: 2`), click/type/scroll, agent→user control flip,
   and end-to-end Hand back unblocking a waiting `browser_exec`; remote/404 fallback keeps the screenshot pane working;
   light and dark Rune snapshots checked. Real Japanese/Chinese IME, two displays, sleep/wake, and engine crash/restart
   remain on the real-hardware list below.
   *Accept:* a page scrolls and animates smoothly in the pane, typing works including IME, and resizing follows.
   The agent and user keep alternating control correctly. Web and phone still show screenshots. Checked visually
   with the nexus-ui-parity screenshot flow.
5. **Browser window (macOS) — Done (2026-12-07).** `nexus-rune --browser-window` draws the browser-only
   window (`nexus-rune/src/browser_window.rs`): the Nexus browser's tab strip, selected tab's title/URL, the live
   pane surface, and Take control / Hand back / Close tab. It reuses the step 4 viewer/input code; a quiet empty
   state covers no tabs. Closing the window exits 0. Core selects a new tab in an open window without focus, and
   publishes `browser.front` so `POST /api/browser/tabs/{id}/front` (the TUI's `f`) selects the tab and raises the
   window (`AppHandle::open`); `NEXUS_BROWSER_TAB` picks the tab when Core starts the window. Placement is best
   effort: the top of the right half of the main screen, else the top-right of its work area. `find_rune_binary()`
   now checks `NEXUS_RUNE_BIN`, `$PREFIX/bin/nexus-rune`, then a checkout build, and only accepts a binary whose
   `--browser-window --probe` prints `nexus-rune browser-window` (the old `NEXUS_RUNE_BIN` guard is gone).
   `install.sh` builds/installs `nexus-rune` on macOS in source mode, downloads `nexus-rune-<os>-<arch>` in release
   mode (warning when absent), and `--uninstall` removes it; `scripts/test-install.sh` covers it. The release
   workflow builds it on both macOS runners.
   *Accept:* scratch Core + engine with only the TUI path: `browser_exec` `new_tab` launched
   `nexus-rune --browser-window` (pid observed, window `Nexus Browser` through `CGWindowList`), the engine reported
   `NexusEngine.getViewers {count: 1}`, `front` returned 204, take/hand back flipped the controller, `hide` closed
   the window, `front` reopened a new process, tabs survived both user close and hide, and shutdown left no window or
   engine process. `cargo test`, the wasm build, Core browser tests (111 passed), `ruff`, and
   `scripts/test-install.sh` passed. Rune snapshots (light/dark) checked with the parity flow; OS-level screen
   capture was unavailable (no Screen Recording permission), so the live frames were confirmed through the viewer
   count and the headless layout snapshot. The TUI is unchanged (D8).
   *Follow-up (2026-12-07):* pages start hidden; creating a tab no longer opens a window. A full Rune app
   registers its event stream (`POST /api/browser/client`) and Core sends `browser.open` when a page is shown or
   fronted, so Rune opens and focuses the pane and no standalone window starts. When the app quits the stream
   closes and the next show falls back to `--browser-window`. Core tests cover both paths.
6. **Point and comment without the extension.** **Done (2026-12-07), macOS.** Injected picker (§4.5), viewer overlay
   bar, comment UI with Stack, Send and voice, idle detection, Core comment route over the viewer channel.
   Core: isolated-world picker and `__nexusPick` binding injected before the first document of every engine page
   (new tabs, navigations, gesture popups), local pick/comment routes, `browser.pick` on the global event stream,
   viewer input heartbeat; the existing comment pipeline supplies ownership, root-session and queue semantics. As in
   the extension, element mode pins an element on a click and marks a region on a drag over 6 px. Pins and the hover
   highlight are drawn in the page's closed shadow root; Rune draws only the bar, the popover and invisible press
   targets over the badges. Browser-harness daemons are isolated per Core home and connection generation (a shared
   daemon had attached a new Core to an old engine).
   *Results:* real engine 0.1.3 + scratch Core: in the `--browser-window` two stacked element pins, and in the Rune
   pane an element pin plus a dragged region, were sent; each produced one `origin: browser` user message whose text
   parts are identical to `comment_message()` for the same pins, plus the crop image. Escape closes the popover, then
   pick mode. Real probes: main-world `typeof window.__nexusPick === "undefined"`, closed shadow root, navigation,
   second target and popup. Core browser suites 153 passed, real picker probes 3 passed; Rune `cargo test` and the
   wasm build pass.
   *Open (real-hardware list):* held-Space voice comments with a real microphone; the heartbeat is wired (≤1/s while
   the user holds control) and Core's route is tested, but it was not observed end to end; the event-stream reconnect
   after a real disconnect while the window is open was not exercised.
   *Accept:* the comment behaviours in `docs/tools.md` 366–410 work in the pane and in the window; the message
   parts match the extension's byte for byte for the same pins (Core test); the page cannot see the binding (test
   page check).
7. **Linux and Windows.** Engine builds and releases for linux-x86_64/aarch64 and windows-x86_64; displayless
   mode (Ozone headless) for servers and SSH; native `nexus-rune` builds there with the dmabuf / D3D11 / BGRA
   frame paths, for the pane and the window.
   *Accept:* on a Linux desktop and a Windows machine the agent browses and the window shows live tabs; on a
   headless Linux server and over SSH on macOS, the agent browses and the screenshot pane works.
8. **Selectable browser engine (D9) — Done (2026-12-08).** `browser.engine` (`auto` default, `cef`,
   `chrome-for-testing`, `system`) selects the agent's Nexus browser. A small adapter table in `browser_launcher.py`
   (`BrowserEngine` in `browser_engines.py`) locates each family and records whether it has the live viewer; `auto`
   keeps the original CEF → CfT → system precedence. An explicit missing engine fails with a clear error and no
   fallback. `nexus browser init --engine cef|chrome-for-testing` installs one engine only, `nexus browser status`
   and `GET /api/browser` report the selected engine, the resolved engine and live-viewer availability, and the
   manifest gains a `browser.engine` choice row. The former "retire Chrome for Testing and the extension" step is
   withdrawn: CfT stays a first-class engine, and the extension stays for it. Rune's live pane remains CEF-only;
   other engines keep the screenshot/status path.
   *Accept:* Core browser tests (including the new `test_browser_engines.py`) and `ruff` pass; `auto` behaviour is
   unchanged; each explicit engine resolves only to its own binary; an explicit missing engine errors without
   falling back; `init --engine` installs only the named engine.

Real-hardware checks to keep honest: Retina scaling, two displays, sleep/wake with tabs open, crash and restart of
the engine while a viewer is open, IME (Japanese/Chinese), clipboard, file upload and downloads, permission
prompts (camera, mic, location), popups and `window.open`, video playback, a long session's memory use.

## 6. Parity

| Surface | Rune desktop | TUI | Web / phone / remote |
|---|---|---|---|
| Tab list, close, front | yes | yes (Resources) | yes |
| Viewing a tab | live pane | browser window, opened automatically (live) | screenshot pane |
| Take / hand back control | pane bar | window bar; Resources keeps the API action | pane buttons |
| Point and comment | pane | window | not available (as today) |

There is no new TUI command (D8). The window replaces today's minimized Chrome window, so the TUI's behaviour is
"a browser window appears when the agent browses", as it is today. The Chrome window to Rune window change is
recorded in the porting ledger. With a non-CEF engine selected the window and live pane are not available, so
clients fall back to the screenshot path they already use for web, phone and remote Cores.

## 7. Risks

- **browser-use on CEF** (step 1 go/no-go): CEF's DevTools differs from Chrome's in target creation, browser
  contexts, `Browser.*` window calls and downloads. The gateway can cover some of it; we may need to pin or patch
  browser-use calls.
- **Agent-authored `cdp(...)` calls** can use anything; some will behave differently from Chrome.
- **Popup opener identity:** engine 0.1.3 managed popups do not preserve CDP `openerId` or `window.opener`; pages
  depending on an opener relationship can behave differently from Chrome.
- **Displayless CEF** on Linux servers (Ozone headless) and macOS over SSH is less trodden than Chrome's
  `--headless=new`; step 7 proves it.
- **Native Rune on Linux and Windows** is new work for `nexus-rune` (today macOS and wasm only).
- **Install size:** about 130 MB more per install; CEF updates mean rebuilding and republishing the engine.
- **Signing:** ad hoc is fine locally; Gatekeeper and notarization for other users come with signing Nexus itself.
- **Viewer auth:** the control socket and GPU frame handles are local only; the viewer token and 0600 socket are
  the boundary. They need a review once step 4 lands.
- **Two comment paths** while Chrome for Testing keeps the extension: the Chrome extension and the native overlay
  must produce the same comment messages; step 6's byte-for-byte test guards this.
