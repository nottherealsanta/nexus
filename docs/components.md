# Nexus Prime and its components

Nexus Prime is the composition repository: it assembles Nexus from independently versioned components. Each
component lives in its own public repository under
[github.com/nottherealsanta](https://github.com/nottherealsanta) and keeps its history; Prime includes it at its old
path as a git submodule. Prime itself stays small: Core, the launcher scripts and the documentation.
A component is built, tested, tagged and released on its own; Prime records which revision of each one a working
Nexus is made of.

This is the same model as Firecrawl and the CEF browser engine, which were already separate installs. The difference
is that the split now covers the clients and the shared Rust crates too, so "Nexus" is one composition rather than
one source tree. Other compositions are possible ([below](#composing-another-variant)).

## Components

Paths are relative to the Prime checkout. "Submodule" means Prime's gitlink pins a commit; the checkout at that path
is the component's own repository.

| Path | Repository | What it is | How Prime uses it |
| --- | --- | --- | --- |
| `nexus-core/` | in Prime | Python Core (uv): agent loop, providers, tools, sessions, HTTP API | built and run in place; the one authority every client talks to |
| `nexus-tui/` | [nexus-tui](https://github.com/nottherealsanta/nexus-tui) | Rust Ratatui terminal client | submodule; `scripts/nexus` builds and runs it; built from Cargo git pins |
| `nexus-rune/` | [nexus-rune](https://github.com/nottherealsanta/nexus-rune) | Rust client on Rune: web (wasm), macOS, iOS, phone layout and PWA | submodule; `nexus web\|macos\|build\|pwa\|ios` build and launch it |
| `nexus-nsh/` | [nexus-nsh](https://github.com/nottherealsanta/nexus-nsh) | frozen NSH web/macOS/iOS reference client | submodule; `nexus nsh …` runs it; no new features, keep it building |
| `interface/` | [nexus-interface](https://github.com/nottherealsanta/nexus-interface) | command manifest, theme, scenarios, validators and the Rust crate `nexus_interface` | submodule; clients depend on the crate by Cargo git rev; `scripts/nexus` and the validators read the files |
| `nexus-vt/` | [nexus-vt](https://github.com/nottherealsanta/nexus-vt) | headless terminal emulator wrapping libghostty-vt `vt-1.0.2` | submodule; crate dependency of the TUI and Rune |
| `nexus-mermaid/` | [nexus-mermaid](https://github.com/nottherealsanta/nexus-mermaid) | Mermaid rendering: text rows, SVG (Ondine), PNG raster | submodule; crate dependency of the TUI and NSH native |
| `nexus-annotate/` | [nexus-annotate](https://github.com/nottherealsanta/nexus-annotate) | image markup: stroke geometry, live tiles, flattening | submodule; crate dependency of the TUI, Rune and NSH native |
| `nexus-recorder-spool/` | [nexus-recorder-spool](https://github.com/nottherealsanta/nexus-recorder-spool) | durable, bounded recorder spool and recovery planning | submodule; crate dependency of the TUI and Rune |
| `nexus-voice/` | [nexus-voice](https://github.com/nottherealsanta/nexus-voice) | local voice client for the Manager's full-duplex voice modes: VoiceProcessingIO AEC engine, turn detection, barge-in frames, earcons, metrics | submodule; crate dependency of the TUI and Rune |
| `nexus-search/` | [nexus-search](https://github.com/nottherealsanta/nexus-search) | local SearXNG deployment: Compose file and `searxng/settings.yml` | submodule; Core vendors the same `settings.yml` and the container is started from either copy |
| `eval/`, `scripts/`, `docs/`, `plans/`, `references/` | in Prime | evaluation notes, the dev launcher and installer helpers, docs, plans, reference checkouts | used directly by Prime |

Two components are installed rather than checked out, the same way as before:

| Component | Repository | What it is | How Prime uses it |
| --- | --- | --- | --- |
| SearXNG search service | [nexus-search](https://github.com/nottherealsanta/nexus-search) plus the upstream SearXNG image | local search container | Apple `container` or Docker started from `nexus-search/compose.yaml` (Core can start it on request); not a build input |
| firecrawl-local | [firecrawl-local-builds](https://github.com/nottherealsanta/firecrawl-local-builds) | pinned `firecrawl-local` binary | `install.sh` downloads the 0.1.1 release; Core locates it as a binary (`nexus firecrawl init` builds one locally) |
| `nexus-browser-engine` | [nexus-browser-engine](https://github.com/nottherealsanta/nexus-browser-engine) | CEF browser engine (OSR tabs, CDP gateway) | `install.sh` downloads the pinned 0.1.3 release into `$PREFIX/lib/nexus/browser-engine/`; Core launches it as a binary |

## How the composition works

There are three kinds of edge, and only the first one is a build edge:

```mermaid
flowchart LR
  subgraph Prime["Nexus Prime (git checkout)"]
    Core[nexus-core<br/>Python daemon]
    TUI[nexus-tui<br/>submodule]
    Rune[nexus-rune<br/>submodule]
    NSH[nexus-nsh<br/>frozen submodule]
    IF[interface<br/>nexus-interface submodule]
    Crates["nexus-vt, nexus-mermaid,<br/>nexus-annotate, nexus-recorder-spool,<br/>nexus-voice (submodules)"]
  end
  TUI -->|Cargo git rev| Crates
  TUI -->|Cargo git rev| IF
  Rune -->|Cargo git rev| Crates
  Rune -->|Cargo git rev| IF
  NSH -->|nested vendor/nexus-interface| IF
  NSH -->|Cargo git rev| Crates
  TUI -->|HTTP + SSE| Core
  Rune -->|HTTP + SSE| Core
  NSH -->|HTTP + SSE| Core
  Core -->|process, CDP| Engine[nexus-browser-engine]
  Core -->|process| FC[firecrawl-local]
  Core -->|HTTP| Search[SearXNG container]
```

- **Process and HTTP boundaries.** Core runs as the daemon; clients speak only its HTTP API and event stream. The
  browser engine, firecrawl-local and SearXNG are processes Core starts or talks to. These components can be updated
  without rebuilding a client.
- **Cargo git pins.** Rust clients and shared crates are compiled together from source. A client's `Cargo.toml`
  names each shared crate's repository and `rev`; it never uses a path into Prime. Building inside Prime therefore
  uses the same published revisions as building the client standalone. The submodule pin and the `rev` in the
  dependent manifests are two records of the same decision; `nexus components status` warns when they disagree.
  Until the crates are published to crates.io, this is also why a first build needs network access
  ([plan 69](../plans/complete/69-composable-split.md) leaves that decision open).
- **Copied data.** A few files are deliberately duplicated because a wheel or a container cannot read a sibling
  checkout: Core packages `nexus-core/nexus/search/settings.yml` from `nexus-search/searxng/settings.yml`,
  `nexus-mermaid/tests/mermaid.json` mirrors `interface/scenarios/mermaid.json`, and NSH pins its own
  `vendor/nexus-interface` submodule. `nexus check` compares the first two byte for byte and `nexus components
  status` compares NSH's pin with Prime's. The `interface` Rust crate embeds the manifest, theme and scenarios
  (`nexus_interface::{MANIFEST, THEME, scenarios::{get, ALL}}` plus `dictation_fx`), so a client no longer reaches
  into a relative `../../interface` path at compile time.

Committing a checkout inside a submodule changes only that component's repository; Prime shows it as a modified
gitlink until its pin is committed. `git status` in Prime is how a composition change is reviewed, and `nexus
components status` prints the pinned and checked-out revision plus dirty state.

### Browser engines are part of the composition

The agent's Nexus browser is selected by `[browser] engine` in `config.toml` ([config.md](config.md#browser)):

| Value | Uses |
| --- | --- |
| `auto` (default) | the CEF `nexus-browser-engine` when installed, then Chrome for Testing, then a system Chrome/Chromium/Edge |
| `cef` | `nexus-browser-engine` only; gives Rune's live pane and the browser window, and errors if it is missing |
| `chrome-for-testing` | the consented pinned Chrome for Testing download (the Nexus extension is still supported for it) |
| `system` | an installed Chrome/Chromium/Edge; no live pane |

An explicit engine never falls back: if it is not installed the browser tool says which engine is missing and how to
install it (`nexus browser init --engine cef|chrome-for-testing`). `nexus browser status` reports the selected and
resolved engine and whether a live viewer is available; `GET /api/browser` carries the same block. This keeps the
browser side composable too: CEF paired with Rune's viewer, or Chrome for Testing, or a system browser, with the same
tools and API either way. `install.sh` honours `NEXUS_BROWSER_ENGINE_KIND=cef|chrome-for-testing|system` (default
`auto`, which installs the CEF engine as before).

## Changing a component

Each component is its own repository and follows its own review, tests and release tags (`v0.1.x` today). The rule
is: **edit and commit in the component first, then bump Prime's pin.** Never edit a component file only inside
Prime and expect it to survive.

1. Work in the submodule as a normal repository: `cd nexus-rune`, branch, edit, run its tests and linters, commit,
   and push (and tag) there. Standalone builds work because the crate pins resolve from GitHub, not from Prime.
2. Bump Prime's pin: fetch the component, check out the new commit (`git -C nexus-rune checkout <sha>`) and
   `git add nexus-rune`. Commit the gitlink in Prime.
3. If the change touches a shared crate that other components use, bump each dependent client's Cargo `rev` (and its
   lockfile) in the client's own repository first, commit and tag there, then bump the client pin in Prime. Cargo may
   need `cargo update -p nexus-vt` rather than a hand edit of `Cargo.lock`.
4. For a shared-file copy, edit the source of truth in `nexus-search` or `interface`, then update the copy (Core's
   `settings.yml`, the Mermaid fixture) in the consuming repository and commit both; `nexus check` fails while they
   differ.
5. Run `nexus check` and `nexus components status` in Prime.

A change to something both clients already do is special: land it in `nexus-tui` and `nexus-rune`, each with its own
tests and screenshots, then make **one** Prime commit that bumps both pins. Reviewing the pair is easier as one
composition commit even though the code commits are separate. A new capability lands in Rune only, with a porting
ledger row ([AGENTS.md](../AGENTS.md)).

Component versions are independent: `release-please` in Prime only bumps Core and Prime (`CHANGELOG.md`,
`nexus-core` version lines). It no longer touches `nexus-tui/Cargo.toml`, `nexus-tui/Cargo.lock` or
`nexus-nsh/nsh.json`. Tag a component when its own change is releasable; Prime needs no tag per bump.

### `nexus components status`, `link` and `unlink`

```sh
nexus components            # status: path, repo, pinned sha, checked-out sha, dirty/moved/uninitialised
nexus components link       # build the shared crates from the local submodule checkouts
nexus components unlink     # remove the link and list lockfiles to restore
```

`link` writes the gitignored `.cargo/link.toml`, which the tracked `.cargo/config.toml` includes conditionally. It
adds `[patch."https://github.com/nottherealsanta/<repo>"]` entries for the shared crates. Because Prime's Cargo config
applies to every component directory below it, a cross-component edit (say Rune using a new `nexus-vt` API) then
builds without pushing. `unlink` deletes the file and lists any client `Cargo.lock` files that Cargo rewrote while
linked, so they can be restored before committing. Do not commit `link.toml` or a lockfile changed by a linked build.

`scripts/nexus` initialises empty submodules before the commands that build or launch a client, and `install.sh` runs
`git submodule update --init --recursive` for source installs. CI checks out with `submodules: recursive`.

## Porting work from the old monorepo

Branches made before the split contain component files under their old paths (many `rune-*` worktrees exist). Port a
commit series into the component repository without replaying it by hand:

```sh
# in the Prime checkout, for a branch whose work is under nexus-rune/
git format-patch --relative=nexus-rune <base>..<branch> -o /tmp/rune-patches
# in the nexus-rune checkout
git am /tmp/rune-patches/*.patch
```

`--relative` rewrites the paths so the patches apply at the component repository's root. Do the same per directory
(`interface`, `nexus-tui`, …): a commit touching several components must be split, since no component repository has
the others. After the port, push and bump the Prime pin. If a branch was based on an older shared crate, check its
pin against the component's current one and resolve the dependency bump as a separate commit.

## Composing another variant

Prime is one composition, not a required bundle. A component only needs the components it actually runs:

- **Core + TUI only.** Use Prime's `nexus-core/` and the `nexus-tui` repository (or the `nexus-tui/` submodule).
  The TUI fetches its shared crates from their Git revisions, so no other submodule is needed. Start Core with
  `nexus core serve` (or `uv run nexus serve` in `nexus-core`) and point the TUI at it; `nexus` on `PATH` is enough
  for the launcher. Tools that use search, firecrawl or the browser degrade with a clear status when those
  components are absent.
- **Core + Rune.** Same shape: Core plus `nexus-rune`, whose shared crates come from Git pins. The Rune live browser
  pane additionally needs `nexus-browser-engine`; without it Core serves the screenshot path.
- **Lean Prime.** Remove the submodule entries a variant does not use from `.gitmodules`, leave those directories
  out of the checkout, and adjust the `COMPONENTS` list in `scripts/nexus` (it drives auto-init and `nexus
  components status`). `interface/` should stay if `nexus check` or either Rust client is used: the clients compile
  it from the crate, while Prime's validators read `interface/check_manifest.py` and `interface/theme.toml`.
- **Different browser.** `[browser] engine = "chrome-for-testing"` or `"system"` drops the CEF engine without
  touching any client; with CEF selected, Rune's live pane and `--browser-window` are the viewer.

The moving parts of a composition are the gitlinks in Prime and the CLI's component list. A new variant is a new
checkout with a different set of them; no component has to be forked.
