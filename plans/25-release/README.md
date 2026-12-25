# 25 — Release 0.25.0: Nexus as an IDE and Rune UI/UX

Created 2026-12-21 from the user's request:

> make the code editor good and make the nexus app more like an IDE so we can open files, see diffs, open any files
> (not only in workspace — with cmd+p, cmd+shift+p is for settings), open images, videos from any folder. Improve
> file link selection (if within workspace: folders open in the left sidebar, if not it should open the system's), and
> other IDE-like aspects; better git version control (more like VS Code).

**Work is paused (2026-12-25). Start with the [handoff](handoff-2026-12-25.md):** where every branch is, what is red and the
next steps in order.
Start with the [inventory](#steps) for status and the [execution order](#execution-order) for parallel assignments,
handoffs and release gates. Each numbered file holds the detailed scope and acceptance checks. Update the table when
a step lands. Phone work in 18–19 covers existing screens and flows only ([mobile scope](../05-mobile-and-design.md#mobile-scope)).

## Client rule (user, 2026-12-22)

**Rune is the preferred client. The TUI keeps its current capabilities.** Expect the two to differ a lot from now on.

- **New capability:** Rune only. It needs no separate approval for leaving the TUI out; add a porting ledger row.
- **Change to something the TUI already does:** lands in both, in the same change, with paired screenshots
  ([parity skill](../../.agents/skills/nexus-ui-parity/SKILL.md)).
- **The TUI loses nothing** unless the user says so (as in 14).

Steps 02–08 and 15 were written before this rule and still name both clients. The rule wins. Before one of them starts,
split its work into "new" (Rune only) and "changes what the TUI does today" (both), and correct its file. In
particular, the TUI keeps its current keys where a new key only opens something it does not have (02: `ctrl+p` stays
the command palette).

`AGENTS.md`, the parity skill and `docs/components.md` state this rule since 2026-12-23.

## State at creation (scout, 2026-12-21)

- **Editor:** Rune `nexus-rune/src/editor.rs` (`CodeEditor`, highlighting by extension l.162–170, revisioned `PUT` save
  l.478–486, dirty close guard l.518–528, buffer diff l.545+). TUI: editable highlighted tabs, undo/redo, find/replace,
  stale-save protection (`nexus-tui/README.md:489–536`); separate read-only `file_view.rs`.
- **Opening files:** only through the Files tree and timeline links, rooted at the project or session worktree
  (`nexus-rune/src/panes.rs:300–323`). No quick-open. `⌘P` = `palette.open` (`interface/manifest.toml:1427–1433`);
  `⌘⇧P` = `editor.preview` Markdown toggle (`manifest.toml:3023–3031`). Core has an unused
  `GET /api/project/{id}/files/search` (`nexus-core/nexus/server.py:2354–2364`).
- **Media:** Rune shows images and plays `mp4/m4v/mov/webm` in-app via `/file/raw`; the TUI shows images, video gets
  an info card + "open in system app". Workspace-only.
- **Links:** Rune `markdown_links.rs:89–130, 278–300` opens workspace files as tabs, reveals workspace folders in the
  Files sidebar, rejects out-of-root targets with a notice. TUI `app.rs:6166–6185` rejects `..` escapes.
  `files.open_system` / `files.open_location` exist (loopback-only, `server.py:2320–2332`, `files.py:154–175`).
- **Core file API:** `files.py:74–91` rejects absolute paths, `..` and symlinks; text reads capped at 1 MiB.
- **Git:** status, diff tabs (incl. untracked), stage/unstage, commit, fetch/pull/push, branch create/switch/delete,
  discard (`manifest.toml:3061–3163`; Core `/git`, `/git/diff`, `/git/live`, `/git/action`, `git_ops.py`). No hunk
  staging, history, blame, stash, conflict view or ahead/behind sync.
- Prior work: `plans/complete/64-rune-client.md:572–600`, `plans/complete/60-edit-line-ranges.md:66–90`,
  `docs/stream-events.md:334–344`. There is no `docs/files.md`; step 01 creates it.

## Decisions taken in this plan (change them here if the user disagrees)

- Rune: `⌘P` becomes **Quick Open** (files); `⌘⇧P` becomes the **command palette** (commands and settings).
  Markdown preview is `⌘⇧V` in Rune (user, 2026-12-23). TUI keys stay: `ctrl+p` palette, `ctrl+shift+p` preview.
- "Any file" means any path on **the machine Core runs on**, reached through a new Core API that only serves
  **loopback / desktop-owner clients** (same rule as `files.open_system`). Remote and phone clients keep workspace-only
  access.
- Link routing: workspace file → tab; workspace folder → reveal in left Files sidebar; outside-workspace **file** →
  Nexus tab (viewer/editor through the new API); outside-workspace **folder** → system file manager (Finder `open`).
- Editor LSP (completion, go-to-definition, a Problems panel) is not in this release; it stays a follow-up in 08. Agents
  do get code lookups from language servers, through the `code` kernel only (user, 2026-12-22): step 16.

## Open questions for the user

1. ~~Does 24's release ship first as 0.24.0, with this as 0.25.0?~~ Yes: `v0.24.0` shipped 2026-12-21.
2. ~~Outside-workspace files: editable and savable, or read-only?~~ Editable (user, 2026-12-23), with the same
   stale-save guard and a header showing the absolute path.
3. ~~Is `⌘K V` acceptable for Markdown preview?~~ No: `⌘⇧V` (user, 2026-12-23).

## Steps

| # | File | What | Depends on | State |
| --- | --- | --- | --- | --- |
| 00 | [00-baseline.md](00-baseline.md) | Green `nexus check`; capture "before" paired screenshots of editor, Files, Git | 24 released | Done 2026-12-23 |
| 01 | [01-core-any-path.md](01-core-any-path.md) | Core: read/list/raw/write any absolute path for trusted clients; fuzzy file search; recent files | 00 | Done 2026-12-23 |
| 02 | [02-quick-open.md](02-quick-open.md) | `⌘P` Quick Open (workspace fuzzy, absolute/`~` paths, recent); `⌘⇧P` command palette; rebind Markdown preview | 01 | Done 2026-12-23 (Rune only; TUI unchanged) |
| 03 | [03-media-any-folder.md](03-media-any-folder.md) | Images, video, audio, PDF from any folder; image zoom/pan; TUI video via system app | 01 | Done 2026-12-23 (Rune only; TUI unchanged) |
| 04 | [04-link-routing.md](04-link-routing.md) | Timeline file/folder link routing (sidebar vs. system), absolute paths, `:line:col` | 01 | Done 2026-12-23 (Rune only; TUI unchanged) |
| 05 | [05-editor-quality.md](05-editor-quality.md) | Editor: fix Live Markdown block layout and source line numbers; find in files, multi-cursor, bracket/indent, tabs, status bar, highlighting | 00 for remaining work | Done 2026-12-23 (Rune); optional sticky scroll left out |
| 06 | [06-diff-viewer.md](06-diff-viewer.md) | Side-by-side/inline diff, word-level, gutter markers, tool-edit tabs, compare files | 00; 01/02 for compare | Done 2026-12-23 (Rune) |
| 07 | [07-git-scm.md](07-git-scm.md) | VS Code-like Source Control: staged/changes sections, hunk staging, commit box, sync, history, blame, stash, conflicts | 06 | Done 2026-12-23, Rune only ([git.md](../../docs/git.md)); by-hand checks listed in 07 for step 09 |
| 08 | [08-ide-chrome.md](08-ide-chrome.md) | Explorer actions, breadcrumbs, split editors, folder roots; editor LSP design only | 05; 01 for external roots | Done 2026-12-23, Rune only: explorer, breadcrumbs, group focus and zen. Editor LSP design is the user's |
| 09 | [09-integration.md](09-integration.md) | Pins, suites, `nexus check`, screenshots, Rune journey checks, docs | 01–08, 14–23 | Paused 2026-12-25. Built apps checked live, three defects fixed; combined check passed in two parts before the last Core merges, suite red after them. Final pass open: [handoff](handoff-2026-12-25.md) |
| 10 | [10-release.md](10-release.md) | Release 0.25.0 | 09 | Not started. The user agreed to publish with the device checks listed as not verified, once the check passes and 16 is settled |
| 12 | [12-carried-checks.md](12-carried-checks.md) | iOS real-device run and macOS AutoFill banner check, left open in 0.24 | — (moved from 24/05, 24/11) | Not started; needs the user's hardware |
| 13 | [13-double-launch-fix.md](13-double-launch-fix.md) | Core: sub agents launched twice when another tool call comes first in the same message | — | Done; checked live 2026-12-25 |
| 14 | [14-tui-remove-manager.md](14-tui-remove-manager.md) | Remove TUI Manager controls, calls and cards; keep Settings, dictation and timeline labels | — | Done 2026-12-23; user-approved TUI exception |
| 15 | [15-ripgrep-setting.md](15-ripgrep-setting.md) | Core finds `rg` outside `PATH`; Settings shows status and install command | — | Done 2026-12-23 |
| 16 | [16-lsp-kernel.md](16-lsp-kernel.md) | Agent language-server lookups through the `code` kernel only | 15 for shared lookup and Settings | Paused 2026-12-25: 16.0–16.4 done; complete test found wrong Python answers, nearly all fixed on `25/lsp-fixes`. Stays off by default. 16.5 needs the user's keys |
| 17 | [17-quote-selection.md](17-quote-selection.md) | Rune only: select timeline text, then a button at its top right or `⌘⇧.` adds it to the composer as a `>` quote | — | Done 2026-12-23 |
| 18 | [18-rune-visual-polish.md](18-rune-visual-polish.md) | Rune UI: visual hierarchy, controls and motion on web, macOS and existing phone screens | 21 | Desktop and phone designs approved by the user and landed 2026-12-24 (Rune `d8c8d78`); the desktop changes are Rune only (approved TUI exception). Real-window and device checks open for 09 |
| 19 | [19-rune-ux.md](19-rune-ux.md) | Rune UX: draft isolation, approvals, navigation and recovery on desktop and phone | 21 | In progress 2026-12-24: draft isolation, failed decisions, dictation stop, phone failure messages and desktop interaction checks landed; phone checks after 18 and device journeys open |
| 20 | [20-stop-manual-compaction.md](20-stop-manual-compaction.md) | User-triggered compaction only: `Esc` or **Stop** in the context timeline, then **Remove** the stopped entry | 00 | Done 2026-12-23 |
| 21 | [21-rune-framework.md](21-rune-framework.md) | Upgrade the Rune framework to the latest verified upstream `dev` revision; isolate migration effects before the redesign | 00 | Done 2026-12-23 at `2dbc911b` (772 of 940 commits): the newer `e03219e4` crashes in debug builds after a runtime rewrite of the same day. Take the rest after 0.25. Device checks remain for 09 |
| 22 | [22-core-stalls-tui-cpu.md](22-core-stalls-tui-cpu.md) | Core: deletion, topic write and `read` off the event loop; TUI: fewer redraws after 14, CPU measured before and after | — (TUI part: 14) | Done 2026-12-23; follow-up 22.11 (second interrupt during turn cleanup) fixed 2026-12-24 |
| 23 | [23-multiple-accounts.md](23-multiple-accounts.md) | Several accounts per provider: a second Claude account appears as "Claude 2" (Core, Rune; labels in the TUI) | 16.4 for client files | Clients pinned on `25/final`, not pushed; live check with two accounts open (may ship as not verified) |
| 24 | [24-phone-feel-speed-look.md](24-phone-feel-speed-look.md) | Phone: native feel, start-up speed and a less boxy look | 18, 19 | Paused 2026-12-25, about half built: feel and fast opening done and liked by the user on the iPhone; design A, smoothness and loading are WIP branches. Required for 0.25 |
| 25 | [25-daily-use-improvements.md](25-daily-use-improvements.md) | Six approved improvements: real-app check, full disk, Core pauses, "Needs me", proof with "done", fast lists | — | Paused 2026-12-25: Core parts of 2, 3, 5 and 6 on `25/final`, 4 WIP, 1 and all client parts not started |

## Execution order

**Wave 2 gate (2026-12-23, Prime `f7475e6e`, Rune `3a33be5`):** every `nexus check` step passed, but not in one run: other
builds loaded the machine. Core ran clean at the normal event-loop stall limit once, and with
`NEXUS_TEST_STALL_MS=8000` in the gate run; `wake_elsewhere_keeps_the_blinking_dark_blue_dot_grid` failed there once
under load, then passed in a full Rune run and three times alone. The steps after Rune ran separately.

**Wave 3 gate (2026-12-23):** the Core code was already on `main` with a clean run (3,613 passed); its two reruns here each hit
one timing problem (a disk stall; `test_cancelling_provider_kills_worker_and_cli_child`, then 6 of 6 alone). Every other
step ran separately and passed, except four `git_smoke` tests that discarded a staged file, which Core refuses; they now
discard an unstaged one, and that file passes (24). 09 still needs one uninterrupted `nexus check`.

**Started 2026-12-23** on the user's go: 02–04, 15, 16 and 21. Rune UI and UX are part of 0.25.
**09 waits for 01–08 and 14–23** (through 16.5). **10 waits for 09.** Only 12–13 are tracked separately.

### Before dispatch

1. Confirm the two [open decisions](#open-questions-for-the-user) before committing to 01 writes or 02 shortcuts.
   Native picker grants in 05 do not answer the Core access question.
2. Reconcile the [client rule](#client-rule-user-2026-12-22) with the repo guidance before Rune-only work lands.
   Record the client split in each affected brief before assigning it. Keep NSH frozen and mobile scope unchanged.
3. Ask separately for implementation approval for 15 and 16. Agree on models and run counts before 16.5;
   no live provider calls or spend without approval. If a required item stays blocked, bring the scope decision
   back to the user rather than silently dropping it from 09.
4. **00 first:** record the green gate, pins and paired baseline screenshots on current `main`. This baseline
   includes the landed part of 05. Do not redo it or treat it as evidence for the remaining work.

### Parallel work after 00

Read each row left to right. Rows can run concurrently; start the next task as soon as its own inputs are ready.
There is no need to wait for every row to finish a phase. Solid arrows show the main sequence; dotted arrows
show dependencies for part of a task, not a reason to delay starting it.

```mermaid
flowchart LR
  B[00 Baseline] --> F[01 File API]
  F --> Q[02 Quick Open] & M[03 Media] & L[04 Links]
  B --> E[05 Editor] --> C[08 IDE chrome]
  F -. folder roots .-> C
  B --> D[06 Diffs] --> G[07 Git]
  Q -. compare .-> D
  B --> T[14 TUI Manager removal] & R[17 Rune quotes]
  B --> A[15 and 16.1 if approved] --> K[16.2 to 16.5]
  B --> W[21 Rune framework] --> U[18 Rune UI] & X[19 Rune UX]
  B --> P[20 Stop manual compaction]
  Q & M & L & C & G & T & R & K & U & X & P --> I[09 Integration]
  I --> S[10 Release]
```

| Track | First assignment | Next assignment and handoff |
| --- | --- | --- |
| Files | **01** trusted Core API, denial tests and `docs/files.md` | Once 01 lands, run **02** picker, **03** media and **04** routing in parallel. Agree on one file/folder routing contract first. Verify picker and timeline links against the same paths, including media, line targets and denied remote access. |
| Editor | **05** remaining editing, search, tabs, status and highlighting | **08** after 05. Reuse its tab model; external folder roots also need 01. Base the editor LSP design note on 16’s manager design, not a second implementation. |
| Diffs and Git | **06** rendering, gutter and diff tabs | Finish external compare with 01 and the Quick Open entry with 02. **07** follows 06 and reuses its diff and hunk controls. |
| Client changes | **14** TUI Manager removal and **17** Rune desktop quoting can run independently | Keep Manager settings, dictation and timeline labels in 14. Check 17’s selection and shortcut against 04’s link handling and 02’s bindings. Both must land before 09. |
| Agent tools (approval required) | **15** ripgrep discovery and Settings; **16.1** standalone LSP client can proceed alongside it | Land 15 before reusing its lookup and Settings code. Then **16.2** manager → **16.3** kernel → **16.4** Settings/doctor → **16.5** approved comparison and default decision. 16.0 is done; 16.6 can follow the release. |
| Rune framework | **21** capture A on the old pin, migrate only the dependency and required API calls, verify B | One owner for the Rune manifest and lockfile. Rebase parallel Rune work on accepted B before merging; keep unrelated UI edits out of A → B. |
| Rune UI and UX | On B, **18** compares matched desktop, phone and Manager stills while **19** replays interruption, draft and recovery journeys | Review both baselines together. Agree on interaction states before styling them. Use one owner per shared screen, coordinate composer and timeline changes with 17 and 20, and rerun the same cases on C before 09. |
| Manual compaction | **20** cancellation and context preservation tests can run alongside IDE work | Coordinate timeline controls with 17–19 and check `Esc` handling in both clients before 09. |

### Shared files and landing order

- Give parallel assignments separate worktrees. One integrator queues shared edits, rebases and lands one change
  at a time. Split out shared wiring rather than having two branches rewrite the same handlers.
- **02** owns palette/preview/Quick Open bindings; **04** owns link resolution; **03** owns media viewers.
  **05** owns editor/tab state until handoff to **08**; **06** owns diff rendering and coordinates gutter changes
  with 05. Route shared pane, menu and shortcut changes through the integrator.
- Serialize `interface/manifest.toml` changes and run `check_manifest.py` against the combined commands.
  Keep one owner at a time for Core lookup/config, `kernels.py` and `runtime.py`. Land checked components on
  `origin/main` before bumping Prime pins; pin paired clients together. Update each brief, this table and docs as it lands.

### Close the release

1. **09 integration:** verify all required rows on the pinned checkout. Run both client suites, Core tests and
   `scripts/nexus check`; record commit, duration and exit code. Compare against 00, review new surfaces with
   the user, and check docs, keyboard references and porting ledger. Resolve failures before proceeding.
2. **10 release:** only after 09 passes, follow the release checklist for version, changelog, tag, build,
   publication and refreshed feature screenshots. Leave the current homepage video unchanged.

### Outside the 09 gate

- **12** can run with the user’s iPhone and Mac/SMS at any time. Record results here and in the originating 24 plans.
- **13** was verified live on 2026-12-25.
