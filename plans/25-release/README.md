# 25 — Release 0.25.0: Nexus as an IDE (editor, quick open, any-file viewing, diffs, Git)

Created 2026-12-21 from the user's request:

> make the code editor good and make the nexus app more like an IDE so we can open files, see diffs, open any files
> (not only in workspace — with cmd+p, cmd+shift+p is for settings), open images, videos from any folder. Improve
> file link selection (if within workspace: folders open in the left sidebar, if not it should open the system's), and
> other IDE-like aspects; better git version control (more like VS Code).

Each numbered file is one task an agent can take on its own. This README says **what order they go in and which can
run at the same time**. Update the status table when a step lands. Which client a UI step lands in follows the client
rule below; mobile is out of scope ([05](../05-mobile-and-design.md#mobile-scope)) unless the user adds it.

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

`AGENTS.md`, the parity skill and `docs/components.md` still state the old rule (every UI change in both). Update them
before the first Rune-only step lands.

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

- `⌘P` (TUI `ctrl+p`) becomes **Quick Open** (files); `⌘⇧P` (TUI `ctrl+shift+p` / fallback) becomes the **command
  palette**, which already holds commands and settings. Markdown preview moves to `⌘K V` (VS Code) and stays in the
  palette.
- "Any file" means any path on **the machine Core runs on**, reached through a new Core API that only serves
  **loopback / desktop-owner clients** (same rule as `files.open_system`). Remote and phone clients keep workspace-only
  access.
- Link routing: workspace file → tab; workspace folder → reveal in left Files sidebar; outside-workspace **file** →
  Nexus tab (viewer/editor through the new API); outside-workspace **folder** → system file manager (Finder `open`).
- Editor LSP (completion, go-to-definition, a Problems panel) is not in this release; it stays a follow-up in 08. Agents
  do get code lookups from language servers, through the `code` kernel only (user, 2026-12-22): step 16.

## Open questions for the user

1. ~~Does 24's release ship first as 0.24.0, with this as 0.25.0?~~ Yes: `v0.24.0` shipped 2026-12-21.
2. Outside-workspace files: editable and savable, or read-only? (Assumed **editable**, with the same stale-save guard,
   and a header showing the absolute path.)
3. Is `⌘K V` acceptable for Markdown preview?

## Steps

| # | File | What | Depends on | State |
| --- | --- | --- | --- | --- |
| 00 | [00-baseline.md](00-baseline.md) | Green `nexus check`; capture "before" paired screenshots of editor, Files, Git | 24 released | Not started |
| 01 | [01-core-any-path.md](01-core-any-path.md) | Core: read/list/raw/write any absolute path for trusted clients; fuzzy file search; recent files | 00 | Not started |
| 02 | [02-quick-open.md](02-quick-open.md) | `⌘P` Quick Open (workspace fuzzy, absolute/`~` paths, recent); `⌘⇧P` command palette; rebind Markdown preview | 01 | Not started |
| 03 | [03-media-any-folder.md](03-media-any-folder.md) | Images, video, audio, PDF from any folder; image zoom/pan; TUI video via system app | 01 | Not started |
| 04 | [04-link-routing.md](04-link-routing.md) | Timeline file/folder link routing (sidebar vs. system), absolute paths, `:line:col` | 01 | Not started |
| 05 | [05-editor-quality.md](05-editor-quality.md) | Make the editor good: go to line, find in files, multi-cursor, bracket/indent, tab management, status bar | 00 | Not started |
| 06 | [06-diff-viewer.md](06-diff-viewer.md) | Side-by-side/inline diff, word-level, gutter change markers, open tool-edit diffs as tabs, compare files | 00 | Not started |
| 07 | [07-git-scm.md](07-git-scm.md) | VS Code-like Source Control: staged/changes sections, hunk staging, commit box, sync, history, blame, stash, conflicts | 06 | Not started |
| 08 | [08-ide-chrome.md](08-ide-chrome.md) | Explorer actions, breadcrumbs, split editors, reopen closed tab; LSP follow-up written up, not built | 05 | Not started |
| 09 | [09-integration.md](09-integration.md) | Merge, pins, both suites, `nexus check`, paired screenshots, docs | 01–08, 14–17 | Not started |
| 10 | [10-release.md](10-release.md) | Release 0.25.0 | 09 | Not started |
| 11 | [11-demo-video.md](11-demo-video.md) | 3–5 min narrated demo video replacing the 0.24 promo: Tidewatch web app, multiple sessions, sub agents, live speech to text, model-switch warning, browser, terminal, Manager, auto-archiving; "Nexus is built with Nexus" with Nexus web in the built-in browser | — (moved from 24/09, 2026-12-22) | Done 2026-12-23: approved by the user, in the README; homepage embed and YouTube wait for the user |
| 12 | [12-carried-checks.md](12-carried-checks.md) | iOS real-device run and macOS AutoFill banner check, left open in 0.24 | — (moved from 24/05, 24/11) | Not started; needs the user's hardware |
| 13 | [13-double-launch-fix.md](13-double-launch-fix.md) | Core: sub agents launched twice when another tool call comes first in the same message | — | Fixed 2026-12-22; live check after a Core restart open |
| 15 | [15-ripgrep-setting.md](15-ripgrep-setting.md) | Settings > Tools: ripgrep status and install command; Core finds `rg` outside its `PATH` | — | Not started |
| 16 | [16-lsp-kernel.md](16-lsp-kernel.md) | Agents look up definitions, references and types through language servers run by Core, from the `code` kernel only | 15 | Not started |
| 17 | [17-quote-selection.md](17-quote-selection.md) | Rune only: select timeline text, then a button at its top right or `⌘⇧.` adds it to the composer as a `>` quote | — | Planned; not started |
| 18 | [18-rune-visual-polish.md](18-rune-visual-polish.md) | Rune visual review: web/macOS and the existing phone screens | — | Proposal only; review before implementation |

## Waves

```mermaid
flowchart LR
  A[Wave A: 00 baseline + 01 Core any-path] --> B[Wave B: 02 quick open, 03 media, 04 links, 05 editor, 06 diffs]
  B --> C[Wave C: 07 Git SCM, 08 IDE chrome]
  C --> D[Wave D: 09 integration, 10 release]
```

- **Wave A:** 00, then 01 (Core only). 05 and 06 do not need 01 and may start in Wave A.
- **Wave B (parallel, own worktrees):** 02, 03, 04 (all use 01's API; 02 owns `manifest.toml` key changes, 04 owns
  `markdown_links.rs`), 05 (owns `editor.rs` / TUI editor), 06 (owns diff rendering).
- **Wave C:** 07 after 06 (reuses the diff view and gutter markers); 08 after 05 (same editor/tab files).
- **Wave D:** 09, then 10.
- **Before 09:** 14 (TUI only; shares `manifest.toml` with 02 and 05–08, so merge one at a time).
- **Any time:** 11 (started, paused; it records the app as it is now, and its README swap waits for the user's approval of
  the final cut), 12 (with the user), 13 (live check after a Core restart).
- **Alongside A–C, before 09:** 15, then 16 (its client, 16.1, needs nothing and can start at once). Both are planned
  only: the user has not approved implementation yet (2026-12-22).
  17 (Rune only) needs nothing and can start at once.
- Shared files: `interface/manifest.toml` gets edits from 02, 05, 06, 07, 08, 15, 16, 17 — each step adds its own block;
  rebase before merging, and the orchestrator merges one at a time.
