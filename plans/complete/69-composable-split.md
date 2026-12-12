# 69 — Composable Nexus (Nexus Prime)

**Status: done, merged to `main`** (user request 2026-12-08; fast-forwarded to `bf7ed519` the same day after a green
`nexus check`); the remaining items below are open. Reference: [docs/components.md](../../docs/components.md),
[docs/porting-ledger.md](../../docs/porting-ledger.md).

## 1. Decision

The user asked (2026-12-08): "separate out a lot of the elements of nexus, like how we have Firecrawl separate — the
search container, the TUI, the Rune front end — make it composable, and have Nexus Prime be one version of this
composable; do it in a branch." They added: "even the browsers: CEF, always paired with Rune, or a separate browser
like Chrome for Testing — the idea is composability."

So:

- Every element that can live on its own is extracted, **with its history**, into a public repository under
  `github.com/nottherealsanta`, and included in Nexus Prime at its old path as a **git submodule**.
- **Nexus Prime** is one composition of those components. It is not the only possible one; a variant chooses the
  components it needs ([components.md](../../docs/components.md#composing-another-variant)).
- Rust components depend on each other through **Cargo git revisions**, never relative paths, so each builds
  standalone and Prime builds the pinned versions.
- Firecrawl (`firecrawl-local` binary) and the CEF browser engine stay external installs; the browser engine also
  becomes **selectable** (`browser.engine`), keeping Chrome for Testing as a first-class alternative.

## 2. What landed

Extracted repositories (each keeps its history and tags independently; Prime pins the shown revision):

| Path in Prime | Repository | Tag / pin |
| --- | --- | --- |
| `nexus-vt/` | [nexus-vt](https://github.com/nottherealsanta/nexus-vt) | v0.1.0 `86e71f4` |
| `nexus-mermaid/` | [nexus-mermaid](https://github.com/nottherealsanta/nexus-mermaid) | v0.1.0 `8ef5d2d` |
| `nexus-annotate/` | [nexus-annotate](https://github.com/nottherealsanta/nexus-annotate) | v0.1.0 `3a0d727` |
| `nexus-recorder-spool/` | [nexus-recorder-spool](https://github.com/nottherealsanta/nexus-recorder-spool) | v0.1.0 `17c5dd6` |
| `nexus-search/` | [nexus-search](https://github.com/nottherealsanta/nexus-search) | v0.1.0 `9e3027e` |
| `interface/` | [nexus-interface](https://github.com/nottherealsanta/nexus-interface) | v0.1.0 + 2 (`09c109c`; adds `browser.engine` and `scenarios::ALL`) |
| `nexus-tui/` | [nexus-tui](https://github.com/nottherealsanta/nexus-tui) | v0.1.2 `1cb3df5` |
| `nexus-rune/` | [nexus-rune](https://github.com/nottherealsanta/nexus-rune) | v0.1.1 `b064d93` (interface `09c109c`, `browser.engine` wired) |
| `nexus-nsh/` | [nexus-nsh](https://github.com/nottherealsanta/nexus-nsh) | v0.1.1 `e3bfcc5` (frozen) |

Already external before this plan: [firecrawl-local-builds](https://github.com/nottherealsanta/firecrawl-local-builds)
(a located binary, pinned 0.1.1) and [nexus-browser-engine](https://github.com/nottherealsanta/nexus-browser-engine)
(CEF, installed by `install.sh`, pinned 0.1.3). Staying in Prime: `nexus-core`, `eval`, `scripts`, `docs`, `plans`,
`references`. (`nexus-browser/`, a README only, was folded into [docs/tools.md](../../docs/tools.md#browser-tools) and
removed on 2026-12-08; the `nexus-gpui` spike was deleted the same day.)

Mechanics that landed with the split:

- **Submodule composition.** `.gitmodules` lists the nine components. `scripts/nexus` initialises empty submodules
  before launching, `install.sh` runs `git submodule update --init --recursive` for source installs, and CI checks
  out with `submodules: recursive`. `check_md_links.py` includes submodule files (`git ls-files
  --recurse-submodules`).
- **Cargo git pins.** Clients and shared crates use `{ git = "https://github.com/nottherealsanta/…", rev = "…" }`.
  `nexus components status` prints each component's pinned and checked-out revision and dirty state, and warns when
  a client's `Cargo.toml` `rev` differs from Prime's submodule pin. `nexus components link` writes the gitignored
  `.cargo/link.toml` (included by `.cargo/config.toml`) with `[patch]` entries pointing at the submodules;
  `unlink` removes it and lists `Cargo.lock` files to restore. `.cargo/link.toml` is gitignored.
- **Interface crate.** `nexus-interface` is also a Rust crate (`nexus_interface`) exposing `MANIFEST`, `THEME`,
  `scenarios::{get, ALL}` and `dictation_fx`; the clients no longer `include_str!` into `../interface` or
  `../nexus-interface` paths. The Python validators and `NEXUS_CLIENT_ROOTS` let `check_manifest.py` scan client
  roots in Prime or standalone.
- **Copied data checked in `nexus check`.** Core's `nexus/search/settings.yml` must equal
  `nexus-search/searxng/settings.yml`, and `nexus-mermaid/tests/mermaid.json` must equal
  `interface/scenarios/mermaid.json`. `nexus check` also prints component-pin warnings (including NSH's vendored
  interface).
- **Releases.** `release-please-config.json` no longer bumps `nexus-tui/Cargo.toml`, `nexus-tui/Cargo.lock` or
  `nexus-nsh/nsh.json`; Core and Prime version together, components independently (`v0.1.x`).
- **Browser engine selection** (plan 67 D9, 2026-12-08). `[browser] engine` is `auto` (CEF → Chrome for Testing →
  system), `cef`, `chrome-for-testing` or `system`; an explicit missing engine errors with no fallback; Rune's live
  pane is CEF-only; `nexus browser init --engine`; `nexus browser status` and `GET /api/browser` report the selected
  and resolved engine and live-viewer availability; the manifest gained a `browser.engine` row. The former plan 67
  step 8 (retire Chrome for Testing and the extension) is withdrawn: CfT stays selectable.

## 3. Outstanding

- **Rune on Linux.** `nexus-rune/src/app.rs` uses the macOS-only `browser_window` code unconditionally, so the
  component's CI runs on macOS only (`.github/workflows/ci.yml` in `nexus-rune`). Branch on target OS and build the
  pane/window there; the engine's Linux dmabuf path is plan 67 step 7.
- **CI `nsh` job is still disabled** in Prime (`.github/workflows/ci.yml`: `if: false`) because the pinned NSH build
  is slow and unproven on a runner. Decide whether the now-standalone NSH CI (in its own repository) is enough, or
  re-enable a Prime job that only checks it builds.
- **`rune_build_web` still clones `references/rune`.** `scripts/nexus` clones and checks out Rune's `web-build.sh`
  from `e071ec47` itself instead of using the client repo's scripts. Move the wasm build into `nexus-rune` (or a
  script there) so Rune builds standalone and the launcher keeps only the host/serve step.
- **Flaky Rune test on CI runners.** `pulling_the_phone_session_list_refreshes_the_snapshot`
  (`nexus-rune/tests/headless_smoke.rs`) captures at a fixed time and failed once on the macOS runner (passed on
  re-run). Make it wait for the condition, as was done for `files_smoke` in v0.1.1.
- **NSH's frozen interface pin.** NSH pins `vendor/nexus-interface` at `7facaf9` (v0.1.0) while Prime pins
  `09c109c`. Intentional for the frozen client; `nexus components status` prints it as a note, not a warning.
- **Port in-flight branches.** `composable-split` is merged (2026-12-08); at merge time every other local branch was
  already in `main` (`rune-comment-bar` had landed; `release/0.18-prep` was deleted at the user's request). Any later
  branch cut from a pre-split `main` with work under component directories ports with
  `git format-patch --relative=<dir> <base>..<branch>` and `git am` in the component repository; a multi-component
  commit must be split. An existing pre-split checkout must move its ignored build output (`target/`, `dist/`,
  `node_modules/`) out of the component directories before `git submodule update --init` can clone into them.
- **Crates.io versus git pins.** The shared crates are `publish = false` and consumed by git rev. Publishing
  `nexus-vt`, `nexus-mermaid`, `nexus-annotate`, `nexus-recorder-spool` and `nexus-interface` to crates.io would make
  first builds offline-friendly and versioned, at the cost of release management and the privacy/ownership questions
  of the Rune-derived code. Decide before inverting the direction.
- **Prime's Cargo build folder docs** still describe one repository's crates; components now share the same
  `~/.cargo/build/nexus`, which is unchanged in behaviour but worth a sentence when the docs are next edited.

## 4. Verification

- `python3 scripts/check_md_links.py`: 88 files, all relative links resolve (before this documentation change).
- `nexus components status`: every pinned revision equals its checkout; warnings for Rune's and NSH's interface
  pins.
- `cmp nexus-core/nexus/search/settings.yml nexus-search/searxng/settings.yml` and the Mermaid fixture comparison:
  equal.
- The extraction commits, submodule composition, launcher/installer/CI changes and the browser-engine change are in
  git history from `c6ffc4c7` to `3d8b386b` on `composable-split`.
