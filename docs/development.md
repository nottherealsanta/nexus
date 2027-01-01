# Development

## Repo layout

```
plans/            remaining work; docs/porting-ledger.md records porting decisions
AGENTS.md         instructions for agents; points to docs/
docs/             this documentation (docs/components.md describes the composition)
nexus-core/       Core: everything that is not a UI (lives in Prime). crates/ is the Rust Core, sidecar/ the parts that stay
                  Python, parity/ the comparison with the Python Core in nexus/, which stays until the Rust one is trusted
nexus-tui/        Rust Ratatui client (submodule; its README has build, run and test steps)
nexus-rune/       Rust client on Rune: web, macOS and iOS, plus the phone layout (submodule; plans/64)
nexus-vt/         shared headless libghostty-vt terminal emulator (submodule; plans/66)
nexus-nsh/        frozen NSH web/macOS/iOS client, kept building for reference (submodule; TSX; its README has build and test steps)
nexus-mermaid/    shared Rust Mermaid rendering (submodule; text rows, Ondine SVG, PNG raster)
nexus-annotate/   shared Rust image markup (submodule; stroke geometry, live tiles, flattening)
nexus-recorder-spool/  shared durable recorder spool (submodule)
nexus-search/     local SearXNG deployment; Core vendors its settings.yml (submodule)
interface/        shared manifest, theme, scenarios, validators and the nexus_interface crate (submodule)
scripts/nexus     development launcher (tui, web, build, restart, checks, components)
```

Nexus Prime composes these paths as git submodules; each one is its own repository and the only files Prime owns
are Core, `scripts/`, `docs/`, `plans/` and `eval/`. [components.md](components.md) has the full
table, the pin update workflow and how to assemble a different variant. Clone with `--recurse-submodules`;
`scripts/nexus` and `install.sh` initialise empty submodules. A shared crate is consumed by Cargo git revision, not a
path, so standalone builds and Prime's build agree; `nexus components link` patches them to the local checkouts while
working across components, and `nexus components status` reports pins and dirty checkouts. Track a component change in
its repository first, then bump the gitlink in one Prime commit.

The clients speak only the HTTP API ([api.md](api.md)). They never read SQLite,
provider credentials or Nexus state files; only the local bootstrap discovers and
starts the daemon. Both build from the interface (the `nexus_interface` crate in Rust, `interface/manifest.toml` and
`interface/theme.toml` for the generators); check edits with `python3 interface/check_manifest.py` and
`python3 interface/check_theme.py`. NSH's Void palette is `nexus-nsh/theme-void.toml`, merged
over the shared file by `nexus-nsh/scripts/gen.py`; check it with
`python3 interface/check_theme.py --overlay nexus-nsh/theme-void.toml`. These checks require Python
3.11 or newer; `nexus check` uses Core's uv-managed Python. The TUI reads only the shared file.
`python3 scripts/check_md_links.py` checks that every relative link in tracked Markdown points at a tracked file;
it includes submodule files, and `nexus check` and CI run it, including on documentation-only changes.

NSH uses bundled theme-tinted SVG control icons on web and native targets. The
system UI font (SF Pro on Apple platforms, `system-ui` on web) carries all
interface text and prose; Monaspace Argon is kept for code, diffs, paths,
commands and tabular badges. Type roles come from `src/ui/kit.tsx` (13 px
desktop base, 15 px phone prose). The shared reading column uses 16 px outer
gutters, and its card and text insets share the same edge.

The NSH terminal target is retired; `nexus tui` runs the maintained Rust client.
The former target and its review captures are preserved in the Git tag
`archive/nsh-terminal-backend`. On a machine without Chrome, web tests need
`--browser <path>`, for example Playwright's `chrome-headless-shell`.

The TUI and `nexus-mermaid` need Rust 1.97 or newer: the client enables the shared crate's
`raster` feature and Ondine's compiler requires 1.97. NSH's native crate uses the same features on
every target, including web. The `nexus-mermaid` default feature set alone still builds on 1.85.

NSH generation (`npm run gen`, also run by builds and tests) uses Core's uv-managed Python,
not the system `python3`, because its TOML parser requires Python 3.11 or newer.

NSH web commands (`npm run build`, `npm test`, `nexus dev web`) locate zstd's
WebAssembly archiver through `nexus-nsh/scripts/nsh-web.mjs`: explicit `AR`
settings take precedence, followed by `llvm-ar` on PATH, the active Rust
compiler's toolchain, and the active rustup toolchain (even if another `rustc` is on PATH).
If missing, install `rustup component add llvm-tools` or
set `AR_wasm32_unknown_unknown` to a WebAssembly-capable archiver. macOS's
system `ar` cannot replace it.

Run one NSH web test file through the same wrapper, from `nexus-nsh`:
`node scripts/nsh-web.mjs test --target web <file>.test.tsx` (or `npm test -- <file>.test.tsx`,
which also regenerates `gen/`). It normally finds an installed Chrome and the archiver.
If successive tests fail at launch with “the browser is gone” on macOS, use Playwright's
Chromium **headless shell** instead of full Chrome: run `npx playwright install chromium --only-shell`,
then `npm test -- --browser /path/to/chrome-headless-shell`. Use the executable inside the
installation directory printed by Playwright. `nsh` is the binary in `~/.local/bin`: never run
`npx nsh`, which installs an unrelated npm package of that name.

The shared Mermaid crate accepts `unicode-width` 0.2 patch releases: the dedicated
Ratatui client retains its 0.2.0 lock, while NSH 0.4 requires 0.2.2 or newer.
An exact shared 0.2.0 pin prevents the NSH native host from resolving dependencies.

Core tests run with `HOME` and `$NEXUS10_HOME` pointed at temporary directories (`tests/conftest.py`), and a test that
resolves the real home fails. They also run a loop-stall watchdog (plan 50, rule R1): any asyncio callback or task step
that runs 100 ms or more without yielding fails its test. `NEXUS_TEST_STALL_MS=250` raises the limit (0 turns it off),
`NEXUS_TEST_STALL_REPORT=1` never fails and prints every stall at the end, and `@pytest.mark.blocks_loop("reason")`
marks a test that blocks on purpose. Garbage-collection time inside a step is reported but not counted: a full
collection scans the whole test process's heap, so its pause depends on where in the run a step lands. A stall
report includes the stack sampled while the step was blocked. Under xdist the limit scales with the worker count
(x1.5 at 2 workers, x2.5 from 4; an explicit `NEXUS_TEST_STALL_MS` wins), and a stall must also have used real CPU
(40% of the limit) or run past 5x the serial limit, because a worker starved by its siblings only shows a longer wall
time; serial runs (`-n0`) keep the plain 100 ms wall limit. Tests run in parallel must not share global paths or
ports: use `tmp_path`, `monkeypatch`, and port 0. `@pytest.mark.slow("reason")` marks a test that is run but takes
seconds; slow tests are scheduled first so the run does not end waiting on one. Tests of `interactive_usage` shorten
`claude_usage.QUIET_PERIOD` and `STARTUP_DELAY` (production values stay 2 s). Wait for conditions with `tests/waiting.py` `until(...)` (a generous ceiling,
returns at once), never a fixed short poll.

Inside `nexus-core/` (a uv project: `pyproject.toml`, `uv.lock`, `.python-version`):

```
nexus/
  llmhub/            types, sse, responses, chat, claude, providers, catalog, hub
  llmhub/auth/       store, device, api_key, codex, copilot, grok, opencode, claude, errors
  mock/              dev-only scripted provider (NEXUS10_DEV)
  tools/             base, read, grep, glob, bash, edit, patch, write, web_search, web_fetch, firecrawl, ask, code
  mcp/               MCP client, global manager, project MCP files (.mcp.json, .agents/mcp.json)
  skills/            skill files, /learn install, the skill tool
  voice/             speech-to-text and text-to-speech
  workspace.py       control tools: expose, session-directory moves, worktree specs
  worktrees.py       Git worktree list/create/delete through argument arrays
  git_ops.py         unexposed Git status and action primitives for registered worktrees
  questions.py       the ask contract: schema, bounds, validation, result text
  permissions.py     permission rules (config and agent frontmatter)
  shell_syntax.py    shell control-syntax detection for glob permission rules
  snapshot.py        serializable session configuration and instruction-file records
  agents.py          agent files: parse, load (builtin, global, project)
  builtin_agents/    orchestrate, build, quick, scout (.md) + NOTICE
  extensions.py      user tools loaded beside the built-in tools
  hooks.py           command hooks from config.toml
  loop.py            the agent loop
  codec.py           JSON encoding of messages and events
  config.py          TOML config, schema, revision-checked patches and MCP import
  paths.py           home(): $NEXUS10_HOME or ~/.nexus (marker-checked)
  migrate.py         `nexus migrate`: old ~/.nexus aside, ~/.nexus10 in
  export.py          read-only session/tree exports: Markdown and JSON
  store.py           SQLite: projects, sessions, messages, turn lifecycle, mutation journal, durable event log (~/.nexus/nexus.db)
  bus.py             in-process event bus; persists before publishing, bounded per subscriber
  eventlog.py        log generation, cursors, session filtering, atomic replay-to-live stream
  manager/           the Manager: service, turn, context, tools, stage, view, retrieval, state, topics, prompt (docs/manager.md)
  payloads.py         shared request components, compressed wire bodies and expiry markers
  live.py             request-scoped streaming partial checkpoints (never model context)
  db_maintenance.py   backup-first offline compaction and verified atomic replacement
  retention.py       bounded event/lifecycle retention and the retention floor
  autoarchive.py     scheduled archive of whole session trees idle past the configured threshold
  automations/       scheduled, condition-gated agent runs: files, schedule, condition, store, service, tool (docs/automations.md)
  retry.py           bounded, visible provider-request retry policy
  recovery.py        startup reconciliation of turns a crash left unfinished
  continuation.py    explicit manual continuation and provider-valid context reconciliation
  inputs.py          pending steer and queue messages
  oneshot.py         tool-free requests: handoff summaries, titles, /btw
  counting.py        context-window estimates beside measured provider usage
  images.py          prompt image validation
  files.py           project file browse, search and editor writes
  artifacts.py       stored media from tool results
  net.py             public-internet-only GET for web_fetch
  firecrawl.py       process and client of the local Firecrawl behind the firecrawl tool
  searchservice.py   status and start of the local SearXNG behind web_search (Apple container or Docker)
  search/            packaged SearXNG settings.yml, copied into the Nexus home on first start
  provider_usage.py  every connected provider's usage; plan windows where reported
  doctor.py          `nexus doctor` and the release check
  kernels.py         daemon-owned persistent Monty kernels
  bash_jobs.py       daemon-owned background bash jobs
  runtime.py         projects, sessions, turns, approvals, questions, workspace controls, interrupts
  server.py          the HTTP API (Starlette) — docs/api.md
  daemon.py          serve, start, stop, discovery via daemon.json — docs/daemon.md
  inspector/         index.html: the session inspector page — docs/inspector.md
  client.py          HTTP client for the API, used by the CLI
  entry.py           the `nexus` console script: plain `nexus` (or `nexus tui [flags]`) execs the installed
                     nexus-tui before the CLI is imported (stdlib only, so the launch costs ~10 ms, not ~60)
  cli.py             every other command; local: login | logout | status | models | migrate | serve | daemon | config | doctor | update | voice | agent
                     daemon clients: project | session | workspace | run | chat
tests/               offline tests (test_server.py drives the API with a scripted provider)
```

State lives in `~/.nexus` (`$NEXUS10_HOME`), once it is migrated (below). Use a scratch `$NEXUS10_HOME` for tests and experiments.

## Building from source

Install Git, uv, Rust 1.97 or newer, Node 22 or newer, npm and the matching NSH
CLI. On Linux, install a C toolchain, `pkg-config` and ALSA development headers
(`build-essential pkg-config libasound2-dev` on Debian/Ubuntu;
`gcc pkgconf-pkg-config alsa-lib-devel` on Fedora). The source installer checks
these prerequisites before installing anything. Monty starts through
`/usr/bin/env -i`; Linux systems must provide `/usr/bin/env`.

Release installs use the prebuilt TUI and need the ALSA runtime library on Linux,
not its development headers. The full Linux x86_64/aarch64 platform matrix remains
unverified on this macOS host.

## libghostty-vt (`nexus-vt`)

`nexus-vt` wraps libghostty-vt `vt-1.0.2`. Its `build.rs` resolves the static
library in this order:

1. `GHOSTTY_VT_LIB=/path/to/libghostty-vt.a`: an offline override. The file is
   linked as-is (a differently named file is staged as `libghostty-vt.a`).
2. The machine cache `~/.cache/nexus/ghostty-vt/<key>/libghostty-vt.a` (or
   `$XDG_CACHE_HOME/nexus/ghostty-vt`; `GHOSTTY_VT_CACHE_DIR` overrides the
   root). Keys are `vt-1.0.2-<rust-target>`.
3. macOS and iOS: download the pinned official
   `ghostty-vt-1.0.2.xcframework.zip`, verify its SHA-256, extract the target
   slice and cache it. No Zig.
4. `wasm32-unknown-unknown` and Linux: download the Nexus-built prebuilt from
   the pinned prerelease `nexus-vt-prebuilt-1.0.2` and verify its SHA-256. The
   archive names are `libghostty-vt-1.0.2-<rust-target>.a`.
5. Fallback: download the pinned source and dependency tarballs, verify their
   SHA-256, download Zig 0.17 into the same cache (never a global install) and
   build `-Demit-lib-vt` for the target. This is how maintainers produce the
   step 4 archives with `nexus-vt/scripts/build-prebuilts.sh`; `--upload`
   publishes or replaces the release assets with `gh`.

Cold macOS/iOS builds need network unless `GHOSTTY_VT_LIB` is set. Zig is only
the fallback when a prebuilt is unavailable. The Zig cache lives under
`~/.cache/nexus/ghostty-vt/zig-aarch64-macos-0.17.0` (and `zig-pkg-cache`);
removing the cache directory forces a fresh resolve. The official XCFramework is
15 MB; the extracted macOS archive is 26 MB, the wasm archive 6.9 MB and each
Linux archive about 21 MB. `nexus check` runs `nexus-vt`'s tests, clippy and
`cargo fmt --check` beside the TUI and the other Rust crates.

## Worktrees

`nexus worktree` (`scripts/worktree.py`) keeps Prime's Git worktrees small. Measured on 2027-01-01, one build, test and
clippy round of Core in a new worktree takes 2 GB of disk instead of 8.1, and 55 s instead of 92.

- `nexus worktree add <branch>` creates `../wt/<branch>` (`--base`, `--path`) and sets it up. `nexus worktree setup
  [DIR]` does the same for one made with `git worktree add` or the `worktree` tool. Any `nexus` build, check or client
  command also runs setup when a component is missing.
- **Components** borrow Git objects from the main checkout (`--reference`): 1.5 MB instead of 465 MB. Do not delete
  `.git/modules` in the main checkout while worktrees exist.
- **Core's third-party crates** start as copy-on-write clones of the ones the main checkout compiled, so they use no
  space until they change. This is skipped while the main checkout is building and on filesystems without such clones.
- **Python environments** (the sidecar and the Python Core) are installed from uv's cache, so `nexus check` works in a
  new worktree.
- **Core builds lean** (`nexus-core/.cargo/lean.toml`): no incremental caches and no line tables in backtraces. A rebuild
  after an edit to `nx-runtime` takes 13 s instead of 3. This applies however the worktree was made, and in CI. The main
  checkout builds incrementally: `scripts/nexus` writes the gitignored `nexus-core/.cargo/local.toml` there. Copy that
  file into a worktree for a long editing session, or set `CARGO_PROFILE_DEV_DEBUG=line-tables-only` for one backtrace.
- `nexus worktree list` shows every linked worktree of Prime and the components, and why each is kept. `nexus worktree
  clean` removes the finished ones and their merged branch: nothing changed, untracked or ignored (other than build
  output), HEAD on `origin/main`, no component commit or stash that exists only there, no process working in it, and
  unused for 24 hours (`--idle`). `--dry-run` previews.

Core's build folder (`nexus-core/target/build`) is not in the shared folder below, so Core builds never wait for another
worktree. `nexus sweep` covers it too: it trims the main checkout's to 12 GB (`--core-max-size`), and removes a
worktree's when nothing was built there for 24 hours (`--core-idle`). Built binaries stay.

## Shared Rust build folder

The repo-root `.cargo/config.toml` sets Cargo's `build.build-dir` to
`{cargo-cache-home}/build/nexus` (`~/.cargo/build/nexus` by default). Every checkout and
worktree of this repository, and every crate in it except Core (TUI, Mermaid, annotation and
the Rust that NSH builds), puts its intermediate artifacts there, so a new worktree reuses
what the others already compiled instead of starting cold. Final binaries stay in each
crate's own `target/`, so worktrees never overwrite each other's `nexus-tui`.

- Builds in two worktrees at the same time wait for each other on Cargo's lock.
- Every worktree gives the workspace crates their own hash, so abandoned worktrees leave units behind
  (tens of GB). `nexus sweep` (`scripts/cargo-build-sweep.py`) removes the least recently built units of
  everything under `~/.cargo/build` until it fits a cap (`--max-size`, default 40G; `--dry-run` to preview).
  It never removes units built in the last 2 hours (`--min-age`) and skips a profile folder while Cargo holds
  its build lock. `cargo sweep` cannot do this: it looks for a project's `target/`.
- `nexus sweep install` runs it every 6 hours from a launchd agent
  (`~/Library/LaunchAgents/build.nexus.cargo-build-sweep.plist`, log `~/Library/Logs/nexus-cargo-build-sweep.log`);
  `nexus sweep uninstall` removes it. Cargo recompiles whatever was removed.
- To start over, `rm -rf ~/.cargo/build/nexus` (the next build in each worktree recompiles).
- Old `target/` folders from before this setting still hold their own intermediate files;
  `cargo clean` in a crate frees them.
- `CARGO_BUILD_BUILD_DIR` in the environment overrides the setting.

For *other* projects, Core does the same per repository: see
[daemon.md](daemon.md#shared-rust-build-folder-for-session-workspaces). This repository's own
`build-dir` setting wins there, so its builds keep using `~/.cargo/build/nexus`.

## Vendored crates

`nexus-tui/vendor/ratatui-code-editor/` is [ratatui-code-editor](https://github.com/vipmax/ratatui-code-editor)
0.0.6 (MIT, credited in `nexus-tui/NOTICE`). It supplies the code editor's rope,
Tree-sitter highlighting, selections, folds, marks and diff views. Nexus owns the
key map, theme, find bar and clipboard; the changes are listed in its
`Cargo.toml`. It renders with ratatui 0.29 (the crate itself targets
`ratatui-core` 0.1) and has no crossterm or arboard dependency, so keys and
OSC 52 are Nexus's. Languages are features: `lang-rust`, `lang-python`,
`lang-javascript`, `lang-typescript`, `lang-go`, `lang-c`, `lang-html`,
`lang-css`, `lang-yaml`, `lang-json`, `lang-toml`, `lang-shell` and
`lang-markdown` are on by default. Measure the release binary before adding
another grammar.

The crate has its own tests; run them with its manifest so they do not share the
TUI's target directory:

```sh
cd nexus-tui
cargo test --manifest-path vendor/ratatui-code-editor/Cargo.toml
cargo run --release --example editor_demo -- README.md
```

### Migrating to `~/.nexus`

Before 0.10.0, 0.10 builds kept state in `~/.nexus10` and old Nexus owned `~/.nexus`. A home is
Nexus 0.10's when it holds the `.nexus10-home` marker file. Until `~/.nexus` has one, Core,
the TUI, the NSH host and the launcher refuse to use it (and a pre-release `~/.nexus10` is not
used silently either); each says to run `nexus migrate`. That command:

1. Stops if a daemon is running from either directory (its `daemon.json` pid is alive).
2. Prints what it will do and asks, or proceeds with `--yes`; with no terminal it refuses without `--yes`.
3. Renames old Nexus's `~/.nexus` to `~/.nexus.old-<YYYYmmdd-HHMMSS>` (never deleted) and
   `~/.nexus10` to `~/.nexus`. Both are renames in `$HOME`, so nothing is copied.

The marker is written into `~/.nexus10` before the rename, so a crash never leaves a 0.10 home that
looks like old Nexus: either run `nexus migrate` again, or it is done. If the second rename fails,
old Nexus is put back. A machine with neither directory gets a fresh marked `~/.nexus` on first
use. A `$NEXUS10_HOME` elsewhere is used as given, with no marker.

## Shortcuts

In the TUI composer, Ctrl or Alt plus Left/Right moves by word; adding Shift
selects. Cmd plus Left/Right moves to the line edge, with Shift selecting;
Home/End and Shift+Home/End also work. Cmd shortcuts require a terminal that
forwards Super-modified arrow keys to applications.

The TUI wraps interactive redraws in synchronized-update sequences so supporting
terminals show each completed frame instead of intermediate cursor movements.
Terminals without support ignore the sequences and draw normally.

The image capability query is skipped for `TERM=dumb`, `linux`, `vt100` and
`ansi`, avoiding a one-second wait for terminals that cannot answer it. Other
terminal types retain automatic image protocol and font-size detection.

Rune scales its whole interface like browser page zoom: Cmd+= (or Cmd++) zooms in, Cmd+- out and Cmd+0 back to 100%, in the browser-like steps 50%, 67%, 75%, 80%, 90%, 100%, 110%, 125%, 150%, 175% and 200%. The level persists in Rune's client preferences (`rune-prefs.json` on native, browser local storage on web); the TUI has no equivalent because the terminal owns its font size.

In the TUI timeline, drag over visible text to select it; releasing the mouse
copies the selected screen cells via OSC 52. Selection is limited to the
visible timeline, includes its displayed formatting and line breaks, and does
not auto-scroll. The terminal must allow OSC 52 clipboard writes. A normal
click still activates timeline controls; scrolling cancels an in-progress drag.

`scripts/nexus` is a development launcher for the whole repo. Install it once:

```sh
ln -sfn ~/repos/nexus/scripts/nexus ~/.local/bin/nexus
```

Then, from any directory:

| Command | Does |
| --- | --- |
| `nexus` / `nexus tui` | Launch the TUI (starts the repo's Core, built first when its sources are newer); runs the release binary (`--debug` for a debug build; debug redraws are about 10x slower). When no source of the build (the TUI crate, its path dependencies, the shared interface files) is newer than the binary it is exec'd directly, which skips `cargo run`'s ~300 ms check; otherwise cargo rebuilds first (`NEXUS_LAUNCHER_CARGO=1` always uses cargo). The TUI opens the directory you launched from as a project—selecting it when it is already registered—and shows its new-session screen (`NEXUS_TUI_LAUNCH_DIR`, set by the launcher) |
| `nexus build` | Fetch every component and move its checkout to its latest `origin/main` (on `main`), then a release Core build with its Python sidecar, release TUI build (`--debug` for a debug build), Rune web (wasm) build. A component with uncommitted changes to tracked files, or commits not on `origin/main`, is left as it is with a warning; moving past Prime's pin is reported so you can commit the bump. `--no-update` builds the checkouts as they are. It does not build the macOS app (`nexus macos` does, when stale) |
| `nexus web` | Repo launcher for the Rune client: build the wasm if needed, start Core, serve it on 4820 and open it (`--no-open`, `--port N`). The installed CLI still serves its packaged NSH bundle, described below. |
| `nexus pwa` | Rune phone PWA: build the Rune bundle if stale, add the manifest/service worker/icons, start Core, serve it on 4830, configure `tailscale serve --bg --https=8443`, and print the `https://<node>.ts.net:8443` URL. `--no-tailscale` serves `http://127.0.0.1:4830` only. `nexus pwa stop` removes the Tailscale HTTPS configuration. See [Phone PWA](#phone-pwa-experimental) |
| `nexus dev web` | Start Core, build Rune's development wasm and serve it on 4820. Rune watches the client crate, rebuilds on edits and reloads the entire browser page after a successful build; transient UI state may be lost. The first build can take a while; a build failure leaves the previous page running until another edit succeeds. Use `--no-open` or `--port N`; Ctrl-C stops the watcher and host, not Core. The separate `nexus-rune/dist-dev/` does not replace the release bundle. Changes outside the client crate (such as `interface/`) require restarting the watcher. |
| `nexus dev macos` | Start Core and Rune's guarded macOS hot-patching loop. Install Dioxus CLI 0.7.10 with `cargo install dioxus-cli --version 0.7.10 --locked` (or point `RUNE_DX` at it). The first build can take several minutes. Eligible Rust function-body edits patch the open window; structural changes and shared `interface/` edits rebuild and restart it, potentially losing transient state. Ctrl-C stops the watcher and app, not Core. `--port N` selects Rune's patch server port (default 18744). |
| `nexus nsh dev web` | The frozen NSH development host and API proxy; `--no-open`, `--port N`, `--dev-port N` (defaults 4820 and 8790). The development host may also be reachable on the local network. |
| `nexus macos` | Build (if stale) and run the Rune client in a macOS window; both it and the web client start Core. The built binary is wrapped in `nexus-rune/target/release/Nexus.app` (assembled on launch, not committed) so the Dock, Cmd-Tab and Finder show the brand icon from `interface/brand/nexus.icns`; `NEXUS_RUNE_BUNDLE_ID` overrides the bundle identifier (`dev.nexus10.rune`). |
| `nexus rune web` / `nexus rune macos` / `nexus rune pwa` | Aliases for the Rune commands above ([plan 64](../plans/complete/64-rune-client.md)). Needs rustup (Rune pins Rust 1.99.1) and, for web, the matching `wasm-bindgen-cli`, installed on first use. |
| `nexus ios` | Build the Rune iOS app with Rune's `scripts/ios-app`: `--target sim|device|both` (default sim), `--release`, `--core ADDRESS` and `--no-install`. On a simulator with a runtime installed it installs and launches; otherwise it prints how to install one. A device bundle is unsigned unless `NEXUS_IOS_SIGN` names a signing identity; with `NEXUS_IOS_PROFILE` (a development `.mobileprovision` covering `NEXUS_RUNE_BUNDLE_ID` and the phone) its entitlements are signed in, and the signed bundle is installed and launched on the connected iPhone (`NEXUS_IOS_DEVICE` picks one). The Info.plist gets the UIScene manifest (`NexusSceneDelegate`, `nexus-rune/src/ios_scene.rs`), without which iOS 27 stops the app at launch. |
| `nexus nsh web|macos|pwa|ios` | The frozen NSH client, reachable explicitly for reference (`nexus nsh build` builds the TUI and NSH web app). |
| `nexus restart` | Stop and start the Core daemon |
| `nexus stop` | Stop the Core daemon |
| `nexus status` | Core daemon and provider status |
| `nexus ps` | Core daemon status only |
| `nexus logs` | Follow `$NEXUS10_HOME/logs/daemon.log` |
| `nexus test` | Core, TUI and shared Mermaid test suites |
| `nexus check` | Tests, lints, shared Mermaid checks, shared theme/manifest checks, vendored-copy comparisons (`settings.yml`, the Mermaid fixture), component-pin warnings, Markdown links, NSH checks |
| `nexus fmt` | `cargo fmt` for the TUI and Mermaid crates, and regenerate the shared NSH files |
| `nexus components [status\|link\|unlink]` | Component pins and dirty state; `link`/`unlink` build the shared crates from the local submodule checkouts ([components.md](components.md#nexus-components-status-link-and-unlink)) |
| `nexus doctor` | Versions and paths, then Core's `nexus doctor` rows |
| `nexus update` | Updates an installed Nexus. A release install runs the latest release's `install.sh`, pinned to that tag and verified against its `SHA256SUMS` (the installer then verifies every asset); a checkout install fast-forwards its upstream branch and runs the checkout's `./install.sh --source`. It refuses a dirty checkout (untracked files included), local commits, a detached HEAD, a missing upstream and an install it cannot classify, and never discards changes. A checkout is rebuilt even if already up to date, so an earlier pull or failed build can be installed. Either path restarts a running Core daemon and interrupts active turns. The installer uses `$PREFIX` (default `~/.local`); set it to the original prefix for a custom installation. `--check` and `--json` report only; `--yes` skips the confirmation for automation |
| `./install.sh` | In a checkout, builds and installs `nexus` with its Python sidecar (`share/nexus/sidecar`, whose environment uv makes), `nexus-tui` and the NSH bundle under `$PREFIX` (default `~/.local`), and downloads `firecrawl-local` from its own release (below); `--release [vX.Y.Z]` installs a GitHub release instead; `--uninstall` removes them and never touches `$NEXUS10_HOME`. Without a checkout (`curl -LsSf https://github.com/nottherealsanta/nexus/releases/latest/download/install.sh \| sh`) it installs the latest release: it downloads the Core and TUI binaries for this platform, the sidecar and the web bundle if the release has one, checks each against the release's `SHA256SUMS`, then installs. Downloads retry (curl retries GitHub's `5xx`/timeout answers, then the script retries the whole file) because the release asset edge sometimes answers `504`; a released asset stays checksummed, so a retried download is either verified or refused. Either way, a Core daemon that is running is then restarted with the new `nexus` (a stopped one stays stopped), so it never keeps serving the old code. It is POSIX `sh`; Alpine/musl is refused. `NEXUS_RELEASE_BASE` points it at a mirror or a `file://` directory, which is how `scripts/test-install.sh` (run by `nexus test`, `nexus check` and CI, with a stub `curl` that answers `504` twice) exercises it offline. On Linux it warns when `libasound.so.2` is missing, since the TUI links it |
| `nexus core <args>` | Core CLI explicitly |

The installer runs uv quietly instead of listing every package, while retaining errors. Its completion message suggests
`nexus voice init` for the optional speech-to-text and text-to-speech runtime and both models.
Both install paths download `firecrawl-local` for the `firecrawl` tool: `install.sh` fetches the pinned **0.1.1**
`firecrawl-local-<os>-<arch>` and `SHA256SUMS` from the public
[nottherealsanta/firecrawl-local-builds](https://github.com/nottherealsanta/firecrawl-local-builds) release and verifies the
checksum before installing it in `$PREFIX/bin`. A missing release, platform asset or download warns and installs Nexus
without the tool; a mismatch stops the install. `NEXUS_FIRECRAWL_BASE` overrides the download base (a mirror, or
`file://` for tests). `nexus firecrawl init` remains the cargo fallback for a release with no binary ([tools.md](tools.md#firecrawl)).

Both install paths also download the pinned **0.1.3** `nexus-browser-engine-<os>-<arch>.tar.gz` and `SHA256SUMS`
from [nottherealsanta/nexus-browser-engine](https://github.com/nottherealsanta/nexus-browser-engine), verify the
checksum, and unpack it atomically under `$PREFIX/lib/nexus/browser-engine/<ver>/` (`--uninstall` removes it).
`NEXUS_BROWSER_ENGINE_BASE` overrides the download base (`file://` in `scripts/test-install.sh`). A missing release or
platform warns and falls back to Chrome if available; a checksum mismatch stops the install. `nexus browser init`
installs the same pinned engine release (falling back to Chrome for Testing only on platforms without an engine asset).
longer attaches the binary or its notice to a Nexus release. The separate public build repository is the source.
`scripts/test-install.sh` covers an external download, ignoring a legacy Nexus asset, a missing release (warn and continue)
and a checksum mismatch (stop) offline.

On macOS both install paths also install **`nexus-rune`** in `$PREFIX/bin`, the small browser window Core opens for
TUI-only users (plan 67 §4.4): a checkout builds `nexus-rune` in release mode, and a release downloads
`nexus-rune-<os>-<arch>` when it is listed in the release's `SHA256SUMS` (a missing asset warns and leaves the TUI
without a browser window). `--uninstall` removes it. Core looks for `NEXUS_RUNE_BIN`, then `$PREFIX/bin/nexus-rune`,
then a checkout's `nexus-rune/target/{release,debug}/nexus-rune`, and only launches one whose
`--browser-window --probe` prints `nexus-rune browser-window`.

For a release with `nexus-web.tar.gz`, the installer puts the NSH web client and its same-origin host in
`$PREFIX/share/nexus/web`. Install Node.js 22 or newer (https://nodejs.org/ or nvm), then:

```sh
nexus web --open
```

This starts Core if needed and serves http://127.0.0.1:4820 in the foreground; Ctrl-C stops the host, not Core. `--port N` changes the port; `--allow-host NAME` is repeatable. Node is sought on PATH and in common nvm, Volta, fnm and Homebrew locations. For a custom install prefix, set `PREFIX` when running the command; alternatively `NEXUS_WEB_DIR` names the bundle directory itself. A checkout's repo launcher retains its own build-and-open behavior; the installed command serves the installed bundle.

The release archive still packages NSH, so an installed `nexus web` serves that bundle; the repo launcher
(`scripts/nexus`) now builds and serves Rune. Packaging a Rune wasm bundle in the installer is separate work.

For an SSH tunnel, on the remote machine run `nexus web --port 4820`, and locally run `ssh -L 4820:127.0.0.1:4820 user@remote`, then open http://localhost:4820. If the local port differs, for example `ssh -L 14820:127.0.0.1:4820 user@remote`, start the remote host with `nexus web --port 4820 --allow-host localhost:14820` and open http://localhost:14820. Only allow trusted host names: the host check protects against DNS rebinding. `NEXUS_NSH_ALLOW_HOSTS` also accepts comma-separated host headers.

The release build pins NSH revision `3f8ecd8b3c55ad6274c6babbf7ee55c4cd4ae359`, matching the native crate and CLI. The web build needs the `wasm32-unknown-unknown` Rust target (`rustup target add wasm32-unknown-unknown`). If the default compiler lacks it, the web wrapper uses rustup's compiler when its target is installed; an explicit `RUSTC` is left alone.
The release build pins the same NSH revision used in local validation;
it type-checks the app, runs the host tests, and packages the built client and host together. The full browser suite
is not a release gate.

## Phone PWA

Settings → Tools → **Phone app (PWA)** (`pwa.enabled`, off by default) lets Core own the phone host. Turn it on and
Core builds the bundle when stale, starts the static host on loopback, configures `tailscale serve --https=8443`,
and reports the `https://<node>.ts.net:8443` address in Settings and the services API. Turning it off stops the host
and removes the Tailscale serve entry Core made. Core retries a crashed host a few times before reporting `failed`,
and a release install without the Rune bundle fails with a message that says how to build it.

`nexus pwa` builds the Rune wasm bundle into `nexus-rune/dist-pwa/`, posts Nexus's PWA files into it with
`nexus-rune/scripts/pwa-assets.mjs`, and serves it on `127.0.0.1:4830`. It also runs
`tailscale serve --bg --https=8443 http://127.0.0.1:4830`, detects this node's `Self.DNSName` through
`tailscale status --json`, and prints `https://<node>.ts.net:8443`; open that address in the iPhone's Safari and
**Add to Home Screen**. The host stays loopback-only and keeps injecting the daemon token server-side.
`nexus pwa stop` removes the Tailscale HTTPS configuration. The launcher path for the Tailscale CLI is
`/Applications/Tailscale.app/Contents/MacOS/Tailscale`; set `NEXUS_TAILSCALE` to another path, `NEXUS_PWA_PORT` to
change 4830, or use `--no-tailscale` for a local-only check. When Core is already serving the PWA (the setting is
on), `nexus pwa` prints Core's URL instead of starting a second host on 4830. `nexus pwa build` builds only the
bundle; Core runs that in the background when it finds it stale. `nexus nsh pwa` serves the frozen NSH PWA instead.

The manifest, 192/512/maskable icons, `apple-touch-icon`, iOS standalone meta tags and `sw.js` reuse NSH's PWA content
(`interface/brand`, the shared theme colours). `sw.js` is at scope `/` and precaches Rune's complete shell (`index`,
`app.js`, `app_bg.wasm`, fonts, snippets and icons) under a cache name derived from those files' bytes. Fetches for
the shell are cache-first, so an installed app starts without waiting for the network; a new build changes the worker
and installs a whole new cache, so a page never mixes two builds. It never intercepts or caches `/api/*` (the SSE
event stream). It also owns Web Push: a `push` handler shows the notification and `notificationclick` focuses an
existing window (or opens one) at
`/?session=<id>`. The page sets `window.__NEXUS_PWA__`, and Settings → Notifications enables, tests and disables the
subscription through Core's `/api/push/vapid`, `/api/push/subscriptions` and `/api/push/test` (the same endpoints and
payloads NSH uses). `scripts/pwa-assets.test.mjs` checks the manifest, the push handlers and the marker.
Core sends pushes for approvals, questions, root-session finishes and `automation.notified` (both a run's `notify`
and Nexus failure notices). Automation pushes use the notification title or automation name, the message as body,
and the run session for the click link when available. Manager proactive speech does not generate separate pushes.
Core suppresses ordinary phone pushes while a desktop client has reported user input via `/api/presence` in the
last 180 seconds; phone-only activity does not suppress them, and test pushes always send. Clients throttle input
reports to at most one per 30 seconds. Presence is in memory and is not tied to a session.

### Android tablet APK

`nexus android` builds `nexus-rune/target/android/nexus-rune-arm64-v8a.apk`, a client only: it runs no Core and
shows the **desktop** layout (a window under 600 px wide would get the phone layout). `--install` adds it to the
connected `adb` device; otherwise copy the file to the tablet and open it (Android asks to allow the install).
Turn on Tailscale on the tablet and enter Core's address once, for example `http://<mac>.<tailnet>.ts.net:4747`.
The connection is plain HTTP inside the tailnet; `https://` addresses are not supported.

It needs `brew install openjdk kotlin`, and an Android SDK (`ANDROID_HOME`, default `~/Library/Android/sdk`) with
`platform-tools`, `platforms;android-35`, `build-tools;35.0.0` and an NDK (`ndk;27.2.12479018`). Rune's `rune`
CLI is installed into `~/.cache/nexus/rune-cli/` on first use. The APK is signed with Rune's local debug key, so an
APK built on another machine will not install over it. Android has no microphone, audio playback or recording yet
(they report unavailable, as on iOS), and nothing has been verified on a physical tablet.

The phone Settings page has a **Core connection** row and the first-run **Connect** screen (also `nexus ios` on a
device with no bundled/saved address): a `nexus pair` link or an address is checked with `GET /api/info`, then saved
and used for every request. On iOS the saved address is `Documents/nexus-core.json`; the PWA stores it in
`localStorage` and prefixes `/api/*` and the audio socket with it. On iOS the phone also uses
`UIImpactFeedbackGenerator`/`UINotificationFeedbackGenerator`/`UISelectionFeedbackGenerator` for taps and the system's
preferred content-size category for Dynamic Type; the PWA uses `navigator.vibrate`.

**Trust model:** anyone on the tailnet who reaches that URL gets the same full Core API access the host grants, exactly
as the `nexus-ios-device` device workflow does. Tailscale is the only access control; there is no separate token prompt.
The static host compresses the shell with Brotli (gzip when a client does not offer Brotli), caching each compressed
variant for the life of the process: the release wasm falls from about 17.0 MB raw to 4.1 MB over the wire, and the
JS and Inter faces compress to roughly 13% and 43% of their raw size. Rune's web build uses `opt-level=z` for size;
`wasm-opt` was measured larger after compression, so the build does not run it.

Remove the serve configuration with `nexus pwa stop` when done. `nexus web` on 4820 serves the same Rune client; the
phone layout is chosen by the layout rule (below), so it appears at a phone width or on a coarse-pointer landscape
phone.

What degrades on the phone PWA, compared with the native iOS app: Web Push instead of native notifications (only when
installed to the Home Screen; Core sends it, not the page), a text share from the read-only Files viewer instead of
sharing the file itself, no app icon badge outside the Badging API, and no native audio session handling for voice.
The phone client's other native-only paths are absent or no-ops, so there is no app-lifecycle background execution
or native file picker; haptics use `navigator.vibrate` where the browser has it. See [plans/complete/63-pwa-experiment.md](../plans/complete/63-pwa-experiment.md) for the full list.

Anything not listed is passed to the Core CLI, so `nexus login codex`,
`nexus chat`, `nexus session list` and similar commands work unchanged. The
launcher honours `NEXUS10_HOME`; it refuses an unmigrated `~/.nexus`.

Tuning (all optional, read at daemon start):

| Variable | Default | Meaning |
| --- | --- | --- |
| `NEXUS_RETRY_MAX_ATTEMPTS` | 3 | Total provider attempts per step, including the first |
| `NEXUS_RETRY_BASE_DELAY` | 1.0 | Base backoff seconds |
| `NEXUS_RETRY_MAX_WAIT` | 30.0 | Longest single backoff |
| `NEXUS_RETRY_MAX_ELAPSED` | 60.0 | Retry budget per step |
| `NEXUS10_EVENT_RETENTION_DAYS` | 14 | Whole-event prefix age |
| `NEXUS10_EVENT_RETENTION_BYTES` | 268435456 | Whole-event retained payload budget (256 MiB) |
| `NEXUS10_WIRE_SUCCESS_RETENTION_SECONDS` | 3600 | Wire payload lifetime after a successful terminal turn |
| `NEXUS10_WIRE_FAILURE_RETENTION_SECONDS` | 86400 | Wire payload lifetime after a failed/interrupted turn |
| `NEXUS10_WIRE_PAYLOAD_BYTES` | 268435456 | Soft retained wire payload budget (256 MiB) |
| `NEXUS10_WIRE_DEBUG_RETENTION_DAYS` | 0 | Explicit longer wire lifetime for debugging (0 = off) |
| `NEXUS10_RETENTION_INTERVAL_SECONDS` | 60 | Periodic maintenance cadence (capped at 60s; terminal/pressure passes wake sooner) |
| `NEXUS10_RETENTION_BATCH_SIZE` | 2000 | Rows per bounded maintenance batch |
| `NEXUS10_RETENTION_EVENT_BATCHES` | 4 | Event batches attempted per pass |
| `NEXUS10_RETENTION_CATCHUP_DELAY_SECONDS` | 0.05 | Yield between catch-up passes |
| `NEXUS10_RETENTION_ANNOUNCE_SECONDS` | 60 | Minimum interval between `log.retention` announcements |
| `NEXUS10_TURN_RETENTION_DAYS` | 30 | Terminal turn lifecycle age |
| `NEXUS10_KEEP_TURNS` | 200 | Recent turns kept per session |
| `NEXUS10_MUTATION_RETENTION_DAYS` | 7 | Idempotency-key lifetime after resolution |

## Terminal program status

The interactive TUI reports active sessions to supporting terminals using
[OSC 7501](https://www.superlogical.com/rex/docs/build/program-status). Running
sessions report `working`; pending approvals and questions report `blocked`
with the corresponding kind. A live turn summary reports `done`, `error`, or
`idle` for a completed, failed, or interrupted turn. Session titles are included;
messages are generic and do not contain prompts or tool arguments. Each session
uses its own `nexus/<session-id>` record. Unrecognized OSC sequences can be
ignored by the terminal, and the existing notification setting is independent.

The TUI clears its transient records on exit, suspension, external-editor
handoff, or loss of connection; completed and failed records survive normal
exit. After reconnect, the TUI rebuilds active records from the snapshot but
does not reconstruct past outcomes, which the snapshot does not include. It
also removes records for deleted or archived sessions. Reports are best effort;
terminal support has not been verified in a live terminal.

## Trying the built apps (`nexus check-apps`)

Builds the pinned Rune web app, the TUI and Core's environment, then drives them against a scratch Core (its own
`NEXUS10_HOME`, free ports, a scripted model): web at 1440 and 600 in Chrome, the phone at 390 in WebKit, and the
terminal client. One line per case; a failure exits nonzero. Screenshots and logs are in `reports/check-apps/<time>/`,
with the screen's text beside each failed web case. It is not part of `nexus check`; a run takes about two minutes
after the build. The code is in `scripts/check-apps/`.

The Core is the Rust one, with its model scripted by `scripts/check-apps/rust_core.py`; `NEXUS_CORE=python` checks the Python
Core and `NEXUS_CHECK_CORE` names another binary. `NEXUS_CHECK_APPS_ROOT` takes the built apps from another checkout.

`--web`, `--phone` and `--tui` pick surfaces, `--browser chromium|webkit` overrides the engine, `--no-build` uses the
last builds and `--keep` keeps the scratch folder. It uses `nexus-nsh`'s Playwright (`npm ci` there). The Rune web app
needs WebAssembly JSPI, which that Playwright's WebKit (26.0) lacks, so the phone cases need a newer one:

```sh
npm install --prefix ~/.cache/check-apps playwright@1.66.1
node ~/.cache/check-apps/node_modules/playwright/cli.js install webkit
export NEXUS_CHECK_PLAYWRIGHT=~/.cache/check-apps/node_modules/playwright
```

## Visual review of the TUI

The Sessions sidebar's scope control shows its current project/all-projects
scope on hover; clicking it switches scope. Project names in Sessions and Files
retain their original casing. The Sessions filter matches titles immediately and, after 150 ms
for queries of at least two characters, adds Core message matches within the selected scope, with a
snippet on the metadata line when the title does not match. In the TUI, click the filter or press `/`
while the Sessions list has focus.

`nexus-tui --dump-frame` renders the real shell against a real Core with no TTY.
Besides text frames it can press keys through the app's own key handling and
write colour SVGs:

```sh
nexus-tui --dark --dump-frame 120x36 --out DIR --name palette --svg \
  --keys "ctrl+k Refactor enter ctrl+p"
```

`--keys` takes space-separated tokens: key names in the manifest syntax
(`ctrl+p`, `alt+2`, `ctrl+,`, `esc`, `enter`, `down`, `space`, `f1`) or text typed
character by character (`/mo`). A frame is drawn before each token, so scrolling
and other keys that need the last layout work, and Core's replies are applied between tokens.
A seeded Core has no pending approval, so the waiting card and alert shots come from
fixtures: `I8_SHOTS=DIR cargo test --test alerts -- --ignored shots` writes their SVGs.
`--svg` writes `<name>.svg` beside `<name>.txt` (truecolor unless `--256`/`--16`).
After the keys, `--dump-frame` waits (up to 10 s) until a session opened by them has
loaded its history, so a capture never shows `Loading session…`, at any size.

In the TUI, terminal images (Mermaid diagrams, attachment previews) are laid out over the
rows the timeline reserved and clipped to the visible ones: a diagram cut by the top of the
viewport shows its lower part and never draws outside its rows. The sticky user band and
toasts are painted over it; toasts start below the sticky band (NSH does the same through
`stickyShown`). A diagram's transparent PNG is flattened onto the theme canvas colour before
display, so it follows the dark and light themes.

`nexus-tui/tools/shots.sh <root> <out>` runs a standard set (session at three
sizes in dark and light, palette, settings, files, new session, detail high,
delete confirmation, slash completion) against two seeded, isolated Cores and
converts the SVGs to PNG with headless Chromium, with no node. The seeded
session ends with a two-file `patch` edit (CJK comment, a long line), so detail
high shows a split diff at 200 columns and a unified one at 120 and below. The seed
also gives the right sidebar its content: `nexus-demo` is a Git repo with uncommitted
changes (modified, untracked and deleted files, so GIT lists them and the diff view
has rows); the session has a `usage` event (CONTEXT shows the meter and the share of
the window); and its `session` tool call launched a sub agent (the `↳` count).
The composer's `╱` meter and `48.2K · 5%` show because the seed writes a placeholder
codex sign-in (the Core lists only connected providers' models, and the window comes
from that list) and ends the seeded turn on an assistant reply (otherwise the composer
shows `continue`). It always stops
the Cores. `NEXUS_CMD` picks the Core CLI (default `uv run nexus`; for example
`NEXUS_CMD=/tmp/nexus10-venv/bin/nexus`), `CHROME` the browser (default the
Playwright headless shell). `NEXUS_PORT` is the seeded Core's port (default 4799)
and `NEXUS_PORT_EMPTY` the empty Core's (default 4798); set both when those ports
are held by another daemon, for example
`NEXUS_PORT=5298 NEXUS_PORT_EMPTY=5297 tools/shots.sh ROOT OUT`. The ports must
differ. The Cores it starts keep their homes under `ROOT` and are stopped on exit. The node harness in `nexus-tui/tools/webterm`
(xterm.js, mouse and hover shots) remains for what keys cannot reach.

## The Rust Core

`nexus-core/crates/` is Core ([its README](../nexus-core/crates/README.md) has the map and the rules for porting). What
stays Python runs in processes of its own from `nexus-core/sidecar/`: the `code` kernel, user tools and the voice models.

```sh
cd nexus-core
cargo test --workspace                                  # about two minutes from nothing, seconds after a change
cargo clippy --workspace --all-targets -- -D warnings
uv sync --project sidecar                               # the sidecar's environment; add --extra voice for voice (see below)
cargo build -p nexus
uv run python parity/run.py check --core "$PWD/target/debug/nexus serve"   # 49 scenarios recorded from the Python Core
uv run python parity/bench.py --db ~/.nexus/nexus.db --core python --core "$PWD/target/release/nexus serve"
```

Parity normalizes machine-local values (container runtime, installed tools' paths and versions, default memory and voice
model, file-system directory sizes, hashes over scratch paths) on both the golden and the answer; see
[`parity/README.md`](../nexus-core/parity/README.md#normalization-harnesspy).

The launcher syncs the sidecar too. After `nexus voice init` it adds the voice extra, also when the binary is already current,
and it never removes an installed one: every home shares this environment. A plain `uv sync` does remove it.

The launcher builds `target/release/nexus` when a source is newer. `NEXUS_CORE=python nexus restart` goes back to the Python
Core on the same home and database, and `nexus restart` returns. `parity/bench.py` works on a copy of the database: it
times both Cores and lists where their answers differ, by path and never by value. A build folder grows with every rebuild;
`rm -rf nexus-core/target` when it does.

In development only (`NEXUS10_DEV=1`): `NEXUS_DEV_PROVIDER_BASE` sends every provider's requests to one URL, and while the
file `NEXUS_DEV_DISK_LOW` names exists, the disk reads as low.

## Commands of the Python Core

Run uv from `nexus-core/`. Use uv only: `uv add <pkg>`, never `pip install`.
Python is pinned in `.python-version` (>= 3.13).

```sh
cd nexus-core
uv sync                        # venv, deps and the dev group (pytest, pytest-asyncio, ruff)
uv run pytest -q               # the offline suite, in parallel (pytest-xdist, `-n 8` from addopts)
uv run pytest -q -n0           # serially in one process (debugging, pdb, `-s`, a single test)
uv run pytest -q -n 12         # another worker count
uv run pytest -q -o addopts="" -p no:xdist   # without the xdist plugin at all
uv run pytest -q tests/test_tools.py -k name   # one area
uv run ruff check nexus tests  # lint; line length 140
uv run nexus status            # which providers are connected
uv run nexus login codex       # or: login codex --device
uv run nexus models --refresh
uv run nexus chat --wire       # see every request and SSE event
uv run nexus run "prompt" --model grok/grok-4.7 --yes --workspace .
```

CLI flags for `chat` and `run`: `--model provider/model`, `--effort`,
`--session ID`, `-c/--continue`, `--workspace` (default `.`), `--wire`,
`--wire-file F.jsonl`, `--yes`, `--disable bash,write` (empty string clears switches). Model, effort and `--yes` (permission `allow`)
are saved on the session. After changing core code, run `nexus daemon stop` so the
next command starts a daemon with the new code. With
`--wire` the CLI prints the redacted request and every SSE event; `--wire-file`
appends the same wire events as JSONL. `/context` in `chat` prints the next
request body; `/exit` and `/quit` leave.

`nexus session continue ID` resumes from a session's stored context without
adding a user message. It subscribes to the session's event stream before
posting, renders the turn (including questions and approvals), and accepts
`--wire` and `--wire-file`. `/continue` does the same inside `chat`. See
[api.md](api.md#manual-continuation).

## Tests

`tests/` needs no external network or credentials. Catalog lookups can read test caches, but the default
fixture disables downloads from models.dev. `pytest-asyncio` runs in `auto` mode (`asyncio_mode = "auto"`),
so async tests need no marker. Use synchronous fixtures for blocking setup such as Git commands and SQLite
initialization so the loop watchdog measures the async code under test.

| File | Covers |
| --- | --- |
| `test_responses.py` | Responses dialect: request body, replay rules, event parsing |
| `test_chat.py` | Chat dialect: request body, reasoning fields, event parsing |
| `test_catalog.py` | models.dev filtering and `ModelInfo` |
| `test_tools.py` | read, bash, edit, patch, write |
| `test_ask.py` | ask contract and validation, pending/reply API, cancellation, snapshots, nested code questions |
| `test_store_version.py` | schema version gate: new, current, earlier, unreadable, empty and newer files; a backup per replacement; a failed build or swap leaves the old database in place |
| `test_eventlog.py` | durable ids and generations, cursors and resync errors, replay/live boundary and paging, filtering and tombstones, overflow, persistence failure, HTTP framing via raw ASGI |
| `test_recovery.py` | crash windows (accepted turn, interrupted stream, saved/started/finished/inserted tools, mixed batches, waits, code/kernels/jobs), parent/child and archive recovery, recovery interrupted at every step, repeated startup, durable replay, no provider/tool calls, isolated subprocess restart |
| `test_continuation.py` | manual continuation: exact first request with no synthetic user message, provider failure/interrupt/recovery, completed and unknown tools, new tool calls, settings and directory, busy/archived/empty/unknown errors, parent/child independence, provenance and crash-during-continuation recovery, reconciliation idempotency, CLI slash/standalone and subscription ordering |
| `test_mutations.py` | keyed acceptance/replay, duplicate requests, crash-before-journal unknown outcomes, deleted targets and revision preconditions |
| `test_retry.py` | pre-stream retry policy, attempt records, backoff cancellation, frozen requests and no tool replay |
| `test_client_snapshot.py` | consistent snapshots, reconnect cursors, overflow/resync, rotated local tokens and CLI tree isolation |
| `test_retention.py` | event age/byte limits, wire payload compression/dedup/expiry, bounded deletion, resumable migration, floor/head persistence, replay pins, protected lifecycle evidence and export boundaries |
| `test_auto_archive.py` | strict one-hour default, live config and `0` switch, tree-wide activity, running/waiting/queued/job skips, idempotent transition, scheduler start/stop, maintenance wiring and invalid config fallback |
| `test_loop.py` | The loop with a scripted provider |

Loop tests use a small scripted provider that replays one reply per request.
`test_catalog.py` also covers `split_ref`. The table is a selection, from the
test names and file headers, not the whole suite: other files cover agents,
skills, MCP, hooks, voice, files, images, search and the HTTP API
(`test_server.py`). Those tests were not read in full for this page.

## Style

* Module docstrings state the contract and cite the PLAN.md step.
* Types are frozen dataclasses with `slots`.
* Everything is bounded (sizes, counts, timeouts); clipping is announced.
* Errors never contain credentials.
* Layering: `llmhub` does not import `tools`, `loop` or `cli`. Adapters take header
  sources and never read credentials. Task tools never change Nexus state.

## Docs travel with code

A behavior or design change updates the matching page in `docs/` in the same
change. A step that lands or a decision that changes also updates PLAN.md (and
a ledger row for deliberate changes from old Nexus). Write the contract and the
reason, briefly, in the present tense; say "not verified" where it is not. A
new module gets a mention in the doc for its area and in the layout above. Index
new pages in [README.md](README.md).

## Benchmarks

`nexus-core/parity/bench.py` drives a Core over HTTP on a copy of any database (see [The Rust Core](#the-rust-core)). A large
synthetic one comes from the Python Core: `uv run python -m nexus.bench.fixture --help`. `nexus bench` pointed at the
Python Core's own event loop and is gone from the Rust command. `nexus perf` shows a running Core's figures
([api.md](api.md#performance)).

For long-history changes, measure full `/api/session/{id}/context` and unpaged `/api/session/{id}/message` separately
on fresh scratch Cores. Compare both the response bytes and peak process memory. The browsing benchmark uses paged
`/message` requests; it does not measure unpaged history or a deep `before` seek.

For session lists, measure `GET /api/session?archived=include` twice on each fresh Core. The first request fills the
list snapshot cache, skipping prompt and tool-definition fields during decoding. The second uses cached snapshots.
Both encode sessions individually into one response buffer; a big integer requires re-encoding the whole list with
Python-compatible formatting. Compare response hashes as well as latency, server CPU and sampled peak RSS.

## Offline database compaction

`nexus db compact` is a read-only dry run. `nexus db compact --apply` requires the
daemon and all cooperating database users to be stopped. `--path /scratch/nexus.db`
selects a copied database for verification. Never test on the real home.

Apply acquires an exclusive database lock, backs up through SQLite's backup API
to `nexus.db.bak-<date>-<suffix>`, adopts lifecycle state, compacts finished
sessions and deduplicates retained requests. Protected sessions remain intact.
It runs `VACUUM INTO nexus.db.new` with incremental auto-vacuum, checks integrity,
log generation and session/message/snapshot/turn/request/tool/usage row counts,
then replaces the file atomically. The backup is kept. Free disk must cover the
backup plus the rebuilt file. A pre-existing `.new` file is refused; inspect it
before retrying. Failure leaves the backup available for explicit restoration.

The 2026-11-04 scratch-copy check reduced 178,216,960 bytes to 2,367,488 bytes,
removing 44,105 diagnostic events while preserving canonical counts and log
generation; `integrity_check` passed. The live database was not compacted.
