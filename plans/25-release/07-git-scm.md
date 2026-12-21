# 07 — Source Control like VS Code (Rune + TUI + Core)

**Status:** Not started. **After:** 06 (reuses diff tab and gutter markers).

## Today

Status list, diff tabs, stage/unstage, commit, fetch/pull/push, branch create/switch/delete, discard
(`manifest.toml:3061–3163`; Core `git_ops.py`, `/git/action`). Missing: hunk staging, history, blame, stash,
conflicts, ahead/behind.

## Change

1. **Source Control panel** (left sidebar view next to Files): commit message box at the top (`⌘Enter` commits,
   amend toggle, sign-off setting), **Staged Changes** and **Changes** sections with counts, per-file `+`/`−`/discard
   buttons on hover, tree/list toggle, "Stage all" / "Unstage all". Untracked shown with `U`, conflicts in their own
   **Merge Changes** section.
2. **Hunk and line staging** from the diff tab (stage/unstage/revert selected lines or hunk). Core: `git apply
   --cached` of a generated patch in `git_ops.py`, validated like existing actions.
3. **Status bar:** branch name (click → branch picker: switch, create from…, checkout remote, worktree), sync button
   with `↓N ↑M` (pull then push), spinner while running; errors open the Git output.
4. **History:** a Git log view for the repo and per file (`File History` from Files/editor), graph lanes in Rune,
   compact list in the TUI; click a commit → its multi-file diff (06).
5. **Blame:** inline current-line blame (author, relative time, summary) as a muted annotation, toggle command; hover
   shows the full commit.
6. **Stash:** stash (incl. untracked), list, apply, pop, drop.
7. **Conflicts:** a conflict file shows "Accept current / incoming / both" lenses above each block and a "Mark
   resolved" action (staging it); no 3-way merge editor this release.
8. **Git output:** a log of the git commands Nexus ran, for errors.
9. Works per selected root (project checkout or session worktree), as the Files tree does today.

Core additions get tests (`nexus-core`), docs go in `docs/files.md` or a new `docs/git.md` (indexed).

**Done when:** paired screenshots of the panel, hunk staging, branch picker, history graph, blame, conflict lenses;
Core tests for hunk apply, stash, log, blame, conflict detection; manifest check green.
