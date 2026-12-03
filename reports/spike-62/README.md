# Spike 62.1 — browser-use 1.0.2 driving a Nexus-launched Chrome for Testing

**Verdict: GO, but not by browser-use's own launch.** Core must launch Chrome for Testing itself and
point browser-use at it over CDP (`BU_CDP_URL` / `Browser(cdp_url=...)`). browser-use 1.0.2 cannot pass
`--load-extension` or arbitrary flags, and its own launch always opens a window (and steals focus on
macOS), so the plan's extension + headed-minimised requirements cannot be met through its launch options.

Tested on macOS 27.0, arm64, 2026-12-03. All spike artifacts were under `/tmp/nexus-spike-62/`; this
spike added only this report (copied scripts/extension/logs), and did not modify any existing tracked
file.

## Results

| # | Question | Result | Evidence |
| - | --- | --- | --- |
| 1 | Download a pinned Chrome for Testing from the official JSON endpoints | **Yes** | `last-known-good-versions-with-downloads.json` (2026-12-02T22:15:43Z) pins Stable **158.0.8127.107**. URL scheme: `https://storage.googleapis.com/chrome-for-testing-public/<version>/<platform>/chrome-<platform>.zip`; mac-arm64: `…/158.0.8127.107/mac-arm64/chrome-mac-arm64.zip`, **200,359,156 bytes (191 MiB; 380 MB extracted)**. `Google Chrome for Testing 158.0.8127.107` ran. |
| 2 | browser-use 1.0.2 can take executable, persistent profile and extra args (`--load-extension`) | **Partial: executable + `user_data_dir` yes; extra args/extension no** | `Browser.__init__` accepts `headless`, `user_data_dir`, `executable_path`, `cdp_url`; it **rejects** `args`, `ignore_default_args`, `channel`, `enable_default_extensions` as removed 0.x options. Local launch is hard-coded in `browser/browser.py` → `browser/local.py:chrome_args()`: `--user-data-dir=… --remote-debugging-port=0 --no-first-run --no-default-browser-check --allow-pre-commit-input --disable-background-timer-throttling --disable-renderer-backgrounding --disable-backgrounding-occluded-windows --use-mock-keychain about:blank`, with no extension flag. Observed process args matched exactly. Persistent profile worked: localStorage `persisted-42` survived two separate browser-use launches with the same `user_data_dir`. |
| 3 | MV3 test extension loads in CfT and reaches loopback | **Yes** | MV3 content script sets `data-nexus-spike="content-loaded"` and draws a div; service worker fetches `http://127.0.0.1:8791/ping`. `--load-extension=<dir>` **alone is enough** in CfT 158 (`--disable-extensions-except` not required); the extension service worker target appeared and the Python server logged repeated `GET /ping 200`. Works headed and `--headless=new`. In browser-use's own launch the extension was absent (`attr: null`, no `/bg.js` service worker). |
| 4 | Headed but minimised; does it steal focus; can CDP minimise/restore | **Yes, with a custom launch recipe** | Direct binary launch **steals focus** (`ghostty` → `Google Chrome for Testing`). `--no-startup-window` does **not** steal focus, but then the first window must be created by CDP. `Target.createTarget(..., background=True)` creates the window **without** stealing focus; `Browser.getWindowForTarget` + `Browser.setWindowBounds {windowState:"minimized"}` works and leaves the previous app frontmost. Restore (`windowState:"normal"`) + `Target.activateTarget` brings Chrome to the front (the intended "Show browser"). `open -g` was **inconsistent** across repeated runs; `--window-position=-10000,-10000` was ignored; `--silent-launch` creates no page. |
| 5 | browser-use acts on the expected tab; pin to a CDP target id | **Yes** | browser-use's current tab is the browser-harness daemon's attached session. `switch_tab(targetId)` sends `meta set_session` and pins it. With two tabs (`?tab=a`, `?tab=b`), `switch_tab(a)` + `js("document.title='DRIVEN-A'")` changed only A; B's title and `data-driven` stayed untouched. `click_at_xy` is a separate issue: CDP input is dropped while the window is background/minimised unless `Emulation.setFocusEmulationEnabled(enabled=True)` is set on the tab; after that, `click_at_xy` and `type_text` worked in a **minimised** window. |
| 6 | Two browsers at once (one launched, one attached by CDP URL) in one Python process | **Yes if calls are serialised; no if truly concurrent** | Two `CLIMCPServer` instances (one `own_browser=True` with `executable_path`, one with `Browser(cdp_url=…)`) each drove their own browser sequentially: A read `?browser=launched`, B read `?browser=standin2`, A again read `?browser=launched`. With A sleeping inside `_execute` while B ran, A's later `js('location.href')` returned **B's URL** — browser-harness stores the daemon name in the process-global `helpers.NAME`, so overlapping calls cross-talk. Recommended: one browser-use MCP process per browser. |
| 7 | Fallback: launch CfT yourself (`--remote-debugging-port=0`, read `DevToolsActivePort`) and connect browser-use via `cdp_url` | **Yes** | Both browsers launched by `launch_cft.py`, attached with `Browser(cdp_url=…)`. Extension content script + loopback fetch were present in both (`content-loaded`, `pong from loopback`). Tab pinning, minimise/restore, focus emulation and two-connection routing all worked as in 3–6. |

### Q1 checksums

The JSON endpoints and the bucket do **not** publish a sidecar checksum (`*.sha256`, `SHA256SUMS` → 404).
The GCS JSON object metadata is public and gives `size`, `md5Hash` and `crc32c`:

```
https://storage.googleapis.com/storage/v1/b/chrome-for-testing-public/o/158.0.8127.107%2Fmac-arm64%2Fchrome-mac-arm64.zip
size=200359156  md5Hash=qBWn+ShLwhaUwds+5Z7CuA==  crc32c=m5fi3g==
```

Locally computed SHA-256 (for the same download):
`e4d6b2ed13ff288fc7500bb6e7398a20c173e74457f8514c0fb930811952f300` (md5 `a815a7f9284bc21694c1db3ee59ec2b8`).
Nexus should pin the version URL and record the sha256 it accepts, or verify the GCS `md5Hash`/`size`.

## Recommended approach

**Core launches Chromium, browser-use attaches over CDP.** Do not use
`Browser('chromium', executable_path=…, user_data_dir=…)` for the Nexus browser.

Launch flags (headed, no focus steal, extension loaded):

```text
--user-data-dir=$NEXUS10_HOME/browser/profile
--remote-debugging-port=0
--no-first-run --no-default-browser-check
--no-startup-window
--load-extension=$NEXUS10_HOME/browser/extension
--disable-extensions-except=$NEXUS10_HOME/browser/extension   # optional; scopes extension loading
--disable-background-timer-throttling
--disable-renderer-backgrounding
--disable-backgrounding-occluded-windows
--use-mock-keychain                                            # fresh profile; avoids a Keychain prompt
# displayless hosts: --headless=new --window-size=1440,900 (the extension still loads)
```

Then:

1. Read `<profile>/DevToolsActivePort` → browser WebSocket URL.
2. Create the first page with `Target.createTarget {url, background: true}`. With
   `--no-startup-window` this creates the window without activating the app.
3. Minimise with `Browser.getWindowForTarget` + `Browser.setWindowBounds {windowState: "minimized"}`.
4. Start the existing browser-use launcher with `BU_CDP_URL=http://127.0.0.1:<port>` and
   `--cli-mcp` (the same `uvx --from 'browser-use[cli]==1.0.2' python nexus/browser_launch.py --cli-mcp`
   command Nexus already uses). `browser_launch.py` needs no new monkeypatch for this path; the
   `BU_CDP_URL` is read by browser-use/browser-harness.
5. For "Show browser": `Browser.setWindowBounds {windowState: "normal"}` + `Target.activateTarget`
   (this intentionally focuses Chrome). Window placement beside Nexus is a follow-up (not tested).
6. For agent input while minimised/backgrounded: send
   `Emulation.setFocusEmulationEnabled {enabled: true}` on each page session Core wants the agent to
   drive. Without it, `click_at_xy`, key events and `type_text` are silently dropped when Chrome is
   not the frontmost app (even with a normal window); JS evaluation still works. Core can set this on
   its own CDP connection for every page target (e.g. `Target.setAutoAttach` + attached sessions), or
   wrap browser-use's `new_tab`/`switch_tab`. It must be re-applied after each new/attached session.
7. For two browsers (Nexus Chromium + the user's Chrome), run **one browser-use MCP process per
   browser**, each with its own `BU_CDP_URL` and profile. This avoids the process-global routing race.
   One process with two `CLIMCPServer` instances is possible only with a shared execution lock and
   per-call re-routing; concurrent calls are unsafe (proved above).

## Exact versions

| Component | Version |
| --- | --- |
| Chrome for Testing | **158.0.8127.107** (Stable channel, CfT JSON timestamp 2026-12-02T22:15:43Z) |
| browser-use | **1.0.2** (`uvx --from 'browser-use[cli]==1.0.2'`) |
| browser-harness | **0.1.13** (pulled by browser-use) |
| uv | 0.13.9 |
| macOS | 27.0, arm64 |
| Python used for the spike | 3.12 (uv venv) |

## Pitfalls and limitations

- **browser-use's launch is not configurable enough.** `Browser(args=…)`,
  `ignore_default_args=…`, `channel=…`, `enable_default_extensions=…` raise "removed 0.x option".
  `chrome_args()` is fixed, so `--load-extension` and `--no-startup-window` cannot be added through
  the public API (`--use-mock-keychain` is already in its fixed list). A wrapper script passed as `executable_path` could inject
  flags, but that is an unsupported shim and also does not solve the initial `about:blank` window.
- **Focus on macOS.** A normal headed launch steals focus. `open -g`/`open -j` were unreliable in
  repeated runs (sometimes background, sometimes frontmost). `--no-startup-window` + background
  `Target.createTarget` is reliable. The Mac's screen locked part-way through the spike; late focus
  re-checks were therefore unreliable and are not used as evidence. The focus results above are from
  the early, unlocked runs.
- **Input needs focus emulation.** `Emulation.setFocusEmulationEnabled` is required for real
  clicks/keys in a background/minimised window. This is a per-session setting, so new tabs need it
  again. Agent code that only uses `js()` works without it; real interaction does not.
- **`new_tab` race.** Two immediate `new_tab(url)` calls can reuse the same blank tab because
  `current_tab()` still reports `about:blank` before navigation commits. Use `switch_tab` with an
  explicit target id, or wait for the first navigation, if this matters.
- **Tab title marker.** browser-use/browser-harness prepends `🐴 ` to the agent tab's title unless
  `BH_TAB_MARKER=0` is set when the daemon starts. Set it for the Nexus browser so titles stay the
  page's own.
- **One profile, one process.** Chrome enforces a singleton for `--user-data-dir`; the persistent
  Nexus profile can only be held by one Nexus Chromium.
- **CDP routing is process-global.** Two browser-use connections in one process share
  `helpers.NAME`; overlapping calls route to whichever daemon was selected last. Serialise calls or
  use separate processes.
- **Checksums are not in the CfT JSON.** Use the GCS object metadata (`md5Hash`, `crc32c`, `size`) or
  pin a locally recorded SHA-256.
- **Not tested / unverified:** the user's real Chrome (by boundary), branded Chrome's
  `--load-extension` behaviour (plan says it is ignored; CfT honours it), window placement beside the
  Nexus window, multi-display/Space behaviour, Windows/Linux, long-running focus/occlusion behaviour,
  and any macOS accessibility/permission prompt beyond System Events (which worked here).

## Scripts used

Copied from `/tmp/nexus-spike-62/` (they still contain `/tmp/nexus-spike-62` paths; adjust the
`CFT`/`APP`/`EXT` constants to rerun):

- `scripts/launch_cft.py` — own launch: `--no-startup-window`, background first tab, optional
  minimise, prints `{pid, port, ws, front_before, front_after}`.
- `scripts/cdp.py` — tiny CDP client and `DevToolsActivePort` helper.
- `scripts/focus_test.py` — direct vs `open -g` vs `--no-startup-window` vs `--silent-launch`,
  minimise/restore and frontmost measurements.
- `scripts/focus_mitigation2.py`, `scripts/focus_mitigation3.py` — AppleScript/`open -g`/CDP
  `createTarget(background=True)` mitigation experiments.
- `scripts/bu_launch_test.py` — browser-use own launch with `executable_path` + `user_data_dir`,
  extension absence, focus steal, observed process flags.
- `scripts/bu_profile_test.py` — persistent profile across two launches (`localStorage`).
- `scripts/bu_cdp_test.py` — `BU_CDP_URL` attach, two tabs, `switch_tab` pinning, JS isolation.
- `scripts/bu_click_test.py` — click behaviour before/after focus emulation.
- `scripts/bu_focus_emu_test.py` — `Emulation.setFocusEmulationEnabled` + click/type in a minimised
  window through browser-use.
- `scripts/bu_two_test.py` — one launched + one CDP-attached browser in one process, sequential and
  overlapping routing.
- `scripts/bu_two_cdp_test.py` — both browsers launched by Core and attached via `cdp_url`, extension
  in both, sequential and overlapping routing.
- `extension/` — MV3 test extension; `logs/` — raw run output.

## Cleanup

All Chrome for Testing instances, browser-harness daemons, the loopback HTTP server and temporary
profiles were stopped after the spike. The user's real Chrome and its profile were never touched.
