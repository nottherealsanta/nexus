# 67 — CEF browser engine, launched by Core

**Status: planning** (user decisions 2026-12-07). Nothing is implemented. Reference: `references/opencode-rune`
(`apps/browser-engine`, `crates/browser-pane`; MIT, CEF is BSD-3-Clause), clone with
`git clone https://github.com/anomalyco/opencode-rune references/opencode-rune`.

## 1. Goal

Replace Chrome for Testing as the **Nexus browser** on macOS with a CEF engine ported from opencode-rune:

- **Core launches and owns it**, as it owns Chrome today. The agent keeps driving it with `browser_exec` /
  `browser_screenshot` through browser-use over CDP.
- The **macOS Rune app shows live tabs** in its browser pane: real frames shared through IOSurface, with mouse,
  keyboard, scroll and IME passed through. Today the pane shows a screenshot refreshed every 2 s.
- A **TUI-only user can still see the browser**, click in it, take control and **point and comment**, through a
  browser window Core opens on request (§4.4).
- Web, PWA and phone clients, and remote Cores, keep today's screenshot pane.

`nexus` with no arguments still launches the TUI (user, 2026-12-07).

## 2. Decisions

| # | Decision |
|---|---|
| D1 | Core starts the CEF engine; it is not owned by the Rune app (user, 2026-12-07). |
| D2 | The TUI stays the default client for now (user, 2026-12-07). |
| D3 | macOS first. Linux, Windows, displayless macOS (SSH) and the user's own Chrome (`browser: "chrome"`) keep today's paths until a later step says otherwise. |
| D4 | One browser identity: the CEF engine *is* "Nexus Browser". Same tools, same profile location, same API routes and events; the engine is an implementation detail behind them. |

Open decisions for the user are in §8.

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

**opencode-rune** (scout brief 2026-12-07):

- `apps/browser-engine`: separate Rust binary and helpers, in their own `.app`, pinned to `cef`/`cef-dll-sys`
  156.4.0 (CEF 156.0.26, Chromium 156.0.8078.88; Spotify's prebuilt minimal CEF distribution, hash-pinned in
  `scripts/package-release.sh`). Release archive is about 128 MB on macOS.
- **Every browser is windowless (OSR).** macOS frames are IOSurfaces sent over Mach ports
  (`crates/browser-pane/src/mach_pipe.rs`), with a BGRA fallback. Our Rune pin already has
  `rune_media::NativeSurface::from_iosurface` (`crates/rune-media/src/native_surface/macos.rs:35`).
- Control protocol: line-delimited JSON over a private Unix socket (`crates/browser-pane/src/protocol.rs`,
  `transport.rs`, engine mirror in `apps/browser-engine/src/wire.rs`): tabs, navigation, resize, input, prompts,
  downloads, permissions, popups, find, CDP calls, frames.
- **CDP is internal only:** `--remote-debugging-pipe` inside the engine; external debugging switches are stripped
  (`cef_runtime.rs` 188–209). Extensions are an MV3 shim over that pipe, not Chrome's own extension system.
- Lifecycle: lazy start, 15 s reconnect grace, exits after 60 s with no tabs; locked profile falls back to a
  temporary one.
- No windowed mode exists.

## 4. Design

```mermaid
flowchart LR
  Core -->|spawn, profile, token| Engine[Nexus Browser Engine.app - CEF, all tabs OSR]
  BU[browser-use] -->|CDP ws + token| GW[CDP gateway in engine]
  CoreCDP[Core browser_cdp] -->|CDP ws + token| GW
  GW --> Engine
  Engine -->|frames: IOSurface over Mach; input back| Mac[Rune macOS pane]
  Engine -->|frames + input| Win[Rune browser window, for TUI users]
  Core -->|screenshots via CDP| Remote[Rune web / phone / TUI preview]
```

### 4.1 The engine (`nexus-browser-engine/`)

A new Rust crate at the repo root, ported from `apps/browser-engine`. It has its own `Cargo.toml` and lockfile,
like opencode-rune's, so CEF never enters the Rune or TUI build.

- Keep: CEF runtime setup, helpers, OSR handlers, IOSurface/Mach frame sender, input, downloads, permissions,
  dialogs, popups, find, profile lock handling.
- Drop: the MV3 extension shim (§4.5), opencode-specific installer/trust code (§4.6), the 60 s no-tab exit (Core
  decides lifetime).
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
- Headless by default: with no viewer attached, tabs still render offscreen, so `Page.captureScreenshot` and agent
  input work. This replaces both "headed but minimized" and `--headless=new`.

### 4.2 Core

- `browser_install.py`: download a **Nexus-published engine archive** (built by us from the pinned CEF, SHA-256
  pinned in the repo, about 130 MB) into `$NEXUS10_HOME/browser/engine/<engine-ver>/`, after the same consent as
  today. Dev builds can point `NEXUS_BROWSER_ENGINE=<path to .app>` at a local build. Chrome for Testing stays
  installable for the non-macOS paths (D3).
- `browser_launcher.py`: on macOS with a display, spawn the engine with the persistent profile, control socket and
  tokens. Read the gateway port, set `BU_CDP_URL` to the gateway URL, and keep graceful shutdown (`Browser.close`,
  then terminate). The restart and crash notices stay as they are.
- **Phone emulation**: a second engine process with a temporary profile, as today with Chrome. No viewer ever
  attaches to it.
- **New API for viewers:** `GET /api/browser/viewer` returns the control socket path and a viewer token. Only
  local clients get it (the request comes over loopback and Core and the client share a machine); remote clients
  get `404` and keep screenshots. The token dies with the engine.
- `POST /api/browser/show` (TUI's "show browser", Rune's show button) opens the browser window from §4.4 when no
  local viewer is attached. `hide` closes it.
- The existing routes (tabs, front, close, control, screenshot) and `browser.*` events keep their shapes, so the
  TUI, web and phone clients need no protocol change.

### 4.3 Rune macOS pane

- `browser_pane.rs`: when `/api/browser/viewer` answers, connect to the control socket and show the tab's
  `NativeSurface` instead of the screenshot. Send pointer, wheel, key, IME and resize (with backing scale). Use the
  pane's existing controls: front, take/hand back, close.
- Port from `crates/browser-pane`: `protocol.rs` / `transport.rs` (client side), `mach_pipe.rs`, `frame.rs`,
  `surface.rs`, input mapping. Leave out `installer.rs`, `source.rs` and `sidecar.rs` (Core launches the engine).
  Adapt to our Rune pin `e071ec47`; opencode-rune's pin `08c30955` is not in the public Rune history, so port by
  hand.
- **Input ownership:** typing in the live pane is user input. It follows today's control rules: on an agent-owned
  tab, the first input asks for or takes control (`POST .../control take`) the way the extension's **Take control**
  does now. Hand back works the same.
- On wasm, phone, or a remote Core: the screenshot pane is unchanged.

### 4.4 The browser window for TUI-only users

CEF browsers are either windowed or OSR from creation; the engine keeps every tab OSR, so a "normal Chrome window"
does not exist. The window is a **second viewer**:

- **Recommended:** `nexus-rune --browser-window` runs a small Rune window that contains only the browser view
  (tab strip, URL/title, the live surface, control and comment buttons). It uses the same code as the pane, so the
  look and behaviour match by construction. Core starts it for `POST /api/browser/show` when no viewer is attached,
  and places it beside the terminal running Nexus where it can (today's open placement item).
- Alternative: a minimal native NSWindow inside the engine process that shows the IOSurface in a CALayer. It
  avoids needing the Rune binary but duplicates UI and comment code.

The TUI gets a **Show browser** action (Resources modal and the command palette), which calls the existing show
route. The window is closed with the window's close button or **Hide browser**.

### 4.5 Point and comment, overlay and control without the extension

The engine does not run Chrome's extension system, so the Nexus extension's job moves:

- **Page side:** a content script injected by the engine through CDP into an isolated world
  (`Page.addScriptToEvaluateOnNewDocument` with `worldName`) draws the hover highlight and pins and reports the
  picked element (selector, role, name, text, box, clipped `outerHTML`) through a `Runtime.addBinding` binding.
  The page cannot see or call it. This is the extension's content script ported to plain JS.
- **Viewer side:** the overlay bar (agent working / your turn / Take control / Hand back), comment popovers, Stack,
  Send, voice comments (held Space; the viewer records with Rune's audio input, so the page never gets the mic) live
  in the Rune viewer as native UI, in the pane and the browser window alike.
- **Core side:** comments arrive at the existing comment route and become the same ordered message parts as today
  (`docs/tools.md` 366–410). The extension's token-guarded WebSocket is replaced by the viewer's authenticated
  control channel, and Core checks ownership the same way.
- The Chrome extension stays for the Chrome for Testing path (D3) until that path is retired.

### 4.6 Building and shipping the engine

- `nexus-browser-engine/scripts/fetch-cef.sh` downloads the pinned CEF minimal distribution (hash-pinned, as
  opencode-rune's `package-release.sh` does) into `~/.cache/nexus/cef/<ver>/`.
- `scripts/build-app.sh` builds the engine and helper binaries and assembles `Nexus Browser Engine.app` (CEF
  framework, helper apps for GPU/renderer/plugin/alerts, entitlements from opencode-rune's `entitlements.plist`:
  JIT, unsigned executable memory, disabled library validation, audio input, camera). It strips unused locales and
  SwiftShader (opencode-rune saves about 40 MiB) and signs ad hoc. Developer ID signing and notarization are a
  later step, once Nexus itself is signed.
- `scripts/publish.sh` uploads the archive as a Nexus GitHub release asset and writes the pinned SHA-256 into
  `nexus-core/nexus/browser_install.py`. It runs by hand (CI is deferred).
- `nexus browser init` installs the published archive; `nexus dev browser` builds and points Core at the local one.
- Licences: keep opencode-rune's MIT notice in file headers and add `nexus-browser-engine/NOTICE` with CEF's
  BSD-3-Clause and Chromium's notices.

## 5. Steps

Each step lands as its own commit with its checks, and updates this file.

1. **Spike: engine + browser-use.** Port the engine minimally (OSR tabs, internal pipe, CDP gateway with token,
   `Target.*` mapped to tabs). Build it locally from fetched CEF. Point a scratch Core
   (`NEXUS10_HOME=/tmp/...`) at it.
   *Accept:* browser-use 1.0.2 runs `new_tab`, `goto_url`, `click_at_xy`, `type_text`, `js`, `cdp`,
   `capture_screenshot` and `new_phone_tab` against it; `nexus-core` browser tests pass with the engine as Nexus
   Browser. Record what browser-use needed that CEF lacked, the cold start time and the archive size here.
   **Go/no-go point:** if browser-use cannot work through the gateway, stop and bring options to the user.
2. **Core integration.** `browser_install.py` (engine archive, consent, `NEXUS_BROWSER_ENGINE`),
   `browser_launcher.py` (spawn, tokens, gateway URL, shutdown, crash notice), the phone engine, and
   `GET /api/browser/viewer`. Chrome for Testing stays for D3 paths.
   *Accept:* `uv run pytest tests/test_browser.py tests/test_browser_control.py tests/test_browser_install.py`
   pass, plus new tests for the viewer route (loopback only, token lifetime) and the gateway token (refused without).
3. **Live Rune pane.** Viewer client in `nexus-rune` (protocol, Mach frames, `NativeSurface`, input, IME, resize,
   HiDPI), and the control rules in §4.3.
   *Accept:* on macOS, a page scrolls and animates smoothly in the pane, typing works including IME, and resizing
   follows. The agent and user keep alternating control correctly. Web and phone still show screenshots. The
   check is visual, through the nexus-ui-parity screenshot flow.
4. **Browser window + TUI "Show browser".** `nexus-rune --browser-window`; Core opens and closes it from
   `show`/`hide`; TUI action and palette entry; manifest rows (`interface/manifest.toml`, `check_manifest.py`).
   *Accept:* with only the TUI running, **Show browser** opens a live window and the user can click, type and take
   control; closing the window does not close tabs.
5. **Point and comment without the extension.** Injected picker (§4.5), viewer comment UI with Stack, Send and
   voice, Core comment route over the viewer channel.
   *Accept:* the comment behaviours in `docs/tools.md` 366–410 work in the pane and in the window; the message parts
   match today's byte for byte for the same pins (Core test); the page cannot see the binding (test page check).
6. **Packaging and release.** `fetch-cef.sh`, `build-app.sh`, `publish.sh`, NOTICE, first published archive,
   pinned hash.
   *Accept:* on a clean scratch home, `nexus browser init` downloads, verifies and installs the engine, and the
   first `browser_exec` launches it.
7. **Switch the default and clean up.** The engine becomes Nexus Browser on macOS. Update `docs/tools.md`,
   `docs/api.md`, `docs/porting-ledger.md` (screenshot → live pane, extension → native overlay, the TUI browser
   window), `plans/README.md`. Keep the Chrome path for D3.
   *Accept:* `nexus check` passes; the real-hardware checks below are done or listed as open.

Real-hardware checks to keep honest: Retina scaling, two displays, sleep/wake with tabs open, crash and restart of
the engine while the pane is open, IME (Japanese/Chinese), clipboard, file upload and downloads, permission
prompts (camera, mic, location), popups and `window.open`, video playback, a long session's memory use.

## 6. Parity

| Surface | macOS Rune | TUI | Web / phone / remote |
|---|---|---|---|
| Tab list, close, front | yes | yes (Resources) | yes |
| Viewing a tab | live pane | **Show browser** window (live) | screenshot pane |
| Take / hand back control | pane bar | window bar; Resources keeps the API action | pane buttons |
| Point and comment | pane | window | not available (as today) |

The TUI gets the same capabilities through the window. The TUI-specific **Show browser** entry needs the user's
approval and a [porting ledger](../docs/porting-ledger.md) row (§8).

## 7. Risks

- **browser-use on CEF** (step 1 go/no-go): CEF's DevTools differs from Chrome's in target creation, browser
  contexts, `Browser.*` window calls and downloads. The gateway can cover some of it; we may need to pin or patch
  browser-use calls.
- **Agent-authored `cdp(...)` calls** can use anything; some will behave differently from Chrome.
- **Binary size and updates:** about 130 MB per CEF version; CEF updates mean rebuilding and republishing.
- **Signing:** ad hoc is fine locally; Gatekeeper and notarization for other users come with signing Nexus itself.
- **Viewer auth:** the control socket and Mach frames are local only; the viewer token and 0600 socket are the
  boundary. They need a review once step 3 lands.
- **Extension behaviour drift** while two paths exist (D3): the Chrome extension and the native overlay must produce
  the same comment messages; step 5's byte-for-byte test guards this.

## 8. Open questions for the user

1. **TUI browser window:** a small Rune window (recommended: same UI and comment code as the pane) or a minimal
   native window inside the engine?
2. **Point and comment:** move it out of the extension into the viewer, with an injected picker (recommended), or try
   to run the extension through an MV3 shim as opencode-rune does?
3. **Distribution:** publish our own engine archive (about 130 MB, a GitHub release asset, downloaded on the same
   consent as today), as recommended?
4. **Scope of D3:** keep Chrome for Testing for Linux/Windows/SSH-only macOS for now, or plan CEF there too?
5. Approve the TUI's **Show browser** action and window as the TUI's way of seeing the browser (a ledger row)?
