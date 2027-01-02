# AGENTS.md

This repository is **Nexus Prime** (`main`, Nexus 0.10): one composition of Nexus, rebuilt from the provider wire up.
The clients, shared Rust crates and interface are separate repositories included as submodules
([docs/components.md](docs/components.md)). Read [plans/README.md](plans/README.md) first for outstanding work (one
file per item); [docs/porting-ledger.md](docs/porting-ledger.md) lists deliberate changes from old Nexus.

- **A component is its own repository.** Edit, test, commit and push inside `nexus-tui/`, `nexus-rune/`,
  `nexus-nsh/`, `interface/`, `nexus-vt/`, `nexus-mermaid/`, `nexus-annotate/`, `nexus-recorder-spool/`, `nexus-voice/` or
  `nexus-search/` first, then bump its pin in Prime (`git -C <component> checkout <sha>`, `git add <component>`).
  Never edit a component file only in Prime. Changing a shared crate also means bumping the dependent clients'
  Cargo `rev` in their repositories, then their pins. `nexus components status` checks pins; `nexus components link`
  patches the shared crates to the local checkouts for cross-component work (never commit `.cargo/link.toml`).
- **Prime always pins the latest version of every component.** After a component change, push it to its `origin/main`
  (a pin must point at a pushed commit), then bump the pin in Prime. Before finishing work, check that every
  submodule is at its `origin/main` head (`git -C <component> fetch` and compare).
- **Always merge finished work.** When a change is done and checked, merge it to `main` and push it (components:
  their `origin/main`, then bump the pin); never leave finished work sitting on a branch or worktree. Sub agents
  working in worktrees commit on their branch; the orchestrator merges each one as soon as it is reviewed.
- **Keep worktrees small.** Create a Prime worktree with `scripts/nexus worktree add <branch>` (in `../wt/`), or run
  `scripts/nexus worktree setup <dir>` on one made another way, instead of `git submodule update --init`, which downloads
  465 MB. After merging, run `scripts/nexus worktree clean --idle 0s`: it removes only worktrees that lose nothing. See
  [docs/development.md](docs/development.md#worktrees).
- Old Nexus is reference only: branch `nexus01` (tag `v0.7.2`) at `~/repos/nexus-old`
  (`git worktree add ~/repos/nexus-old nexus01`). Copy deliberately and record behavior changes in the porting
  ledger. Its AGENTS.md and docs do not apply here.
- Keep the context visible: wire events are delivered live; finished diagnostic history is dropped only with a
  `session.compacted` announcement, and clipping is announced. Token deltas are live-only with request partial
  checkpoints; canonical model context is always retained.
- Preserve the request prefix during normal session progress: do not add, remove, reorder or rewrite tool
  definitions or the frozen system prompt as a side effect of a tool call. Declare tools up front and check changing
  eligibility at execution time; Claude caches the prefix and can reject signed thinking if it changes.
- **Rune (`nexus-rune`) is the preferred client; the TUI keeps its current capabilities** (user decision
  2026-12-22, [client rule](plans/complete/25-release/README.md#client-rule-user-2026-12-22)). A new capability lands in Rune
  only: no separate approval, but add a porting ledger row. A change to something the TUI already does (layout,
  styling, wording, pickers, modals, sidebars, shortcuts, interactions) lands in both in the same change
  ([.agents/skills/nexus-ui-parity/SKILL.md](.agents/skills/nexus-ui-parity/SKILL.md); commands and settings are
  checked by `interface/check_manifest.py`). The TUI loses nothing unless the user says so. The clients are separate
  repositories: land both client commits, then bump both pins in one Prime commit. Any other client-specific
  difference needs the user's approval first and a porting ledger row.
- **Follow [DESIGN.md](DESIGN.md) for anything visible**: colours, corners, marks, rows, buttons and wording. Use its
  tokens (`interface/theme.toml`) instead of new values, and change it in the same change as a rule it states.
- **Nexus uses Rune as its client** (user decision 2026-12-05): `nexus web|macos|build|pwa|ios` in `scripts/nexus`
  launch Rune; the frozen `nexus-nsh` (no new features; keep it building) is reachable as
  `nexus nsh web|macos|pwa|ios` for reference. Port NSH features to `nexus-rune`, phone and iOS included. NSH pins
  the interface in `vendor/nexus-interface`; do not bump that pin casually, and leave its screenshot output in its
  own `reports/`.
- The interface (manifest, theme, scenarios, validators) lives in the `interface/` submodule (repository
  `nexus-interface`). Rust clients use the `nexus_interface` crate (`MANIFEST`, `THEME`,
  `scenarios::{get, ALL}`, `dictation_fx`), not an `include_str!` path; Prime's validators still read
  `interface/manifest.toml`, `theme.toml` and `scenarios/`. `check_manifest.py` scans client sources from Prime's
  sibling roots or `NEXUS_CLIENT_ROOTS`.
- **Mobile is a cut-down client.** Its scope list and decision log are in
  [plans/complete/05-mobile-and-design.md](plans/complete/05-mobile-and-design.md#mobile-scope); adding to it needs the
  user's approval.
- One timeline: the timeline a UI shows reflects the agent's context. Everything the model receives is shown in
  order, and the UI shows nothing the model does not have (presenting context well is a core idea).
  The Manager's episodes have ordinary timelines under General, the first entry on Rune's project rail, which also lists the other General agents' conversations and the WhatsApp chats (`docs/manager.md`, `docs/general-agents.md`).
  What it sends or answers also shows in each session it touches, labelled `via Manager`. Do not add a separate
  Manager chat implementation.
  **Exception: external worker children** (`docs/external-workers.md`, D2): an external worker's timeline opens
  with a card saying what context Nexus could not see and what was not applied, then shows everything Nexus
  observes, in order. Nothing else may use this exception.
- Task tools (`nexus-core/crates/nx-tools/`) act on the workspace. Changes to Nexus state (session, workspace, worktree,
  model) belong to the control plane, never a task tool; the model reaches control only through exposed control tools.
- State lives in `~/.nexus` (`$NEXUS10_HOME`) once `nexus migrate` has marked it; before then `~/.nexus` is old
  Nexus's and `~/.nexus10` a pre-release home. Never run `nexus migrate` against the real home from an agent session;
  use a scratch `$NEXUS10_HOME` for tests.
- Update the matching file in `plans/` when a step lands or a decision changes.

Run `nexus check` (`scripts/nexus`) as the one gate; see [docs/development.md](docs/development.md). **Core is Rust** (`nexus-core/crates`, plan 26): run `cargo test --workspace` and the parity scenarios
(`uv run python parity/run.py check --core "$PWD/target/debug/nexus serve"`) in `nexus-core` after changing it. Tokio
tasks started one after another do not run in that order, unlike asyncio's: use one queue where order matters. The Python
Core (`nexus-core/nexus`, `NEXUS_CORE=python`) is the reference until it is removed; do not add features to it. Use
`uv add <pkg>` for Python (`nexus-core/sidecar`), never pip install. NSH web tests, from `nexus-nsh`:
`node scripts/nsh-web.mjs test --target web <file>.test.tsx` (no `--browser`); never `npx nsh`. Visual checks use the
screenshot skills, not ad-hoc Playwright scripts.

[docs/README.md](docs/README.md) indexes the docs; read the matching page before changing an area and update it in
the same change as the code.
