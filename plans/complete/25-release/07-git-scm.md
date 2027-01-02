# 07 — Source Control like VS Code (Rune + Core; TUI unchanged)

**Status:** Core half landed (Git API in `git_ops.py`, `git_history.py`, `git_patch.py`,
`/git/*` routes, `docs/git.md`). The Source Control panel, branch/sync controls, stash and Git output landed in
**Rune only** (`nexus-rune/src/scm.rs`, `git_actions.rs`); the TUI keeps its current Git capabilities and is
unchanged (client rule, 2026-12-22). Line and hunk staging (`diff_stage.rs`), conflict buttons in the editor
(`editor/conflicts.rs`), the History tab (`git_history.rs`) and line blame (`editor/blame.rs`) are done too.
**After:** 06 (reuses diff tab and gutter markers).

## Today

Status list, diff tabs, stage/unstage, commit, fetch/pull/push, branch create/switch/delete, discard
(`manifest.toml:3061–3163`; Core `git_ops.py`, `/git/action`). The Core half now adds the full Git
contract in [docs/git.md](../../../docs/git.md): head/upstream/ahead/behind/operation/conflicts/stash count,
staged and unstaged line counts, log/commit/commit diff (rename-following, first-parent merges),
blame tied to the file revision, stash list and sha-addressed stash actions, `stage_all`/`unstage_all`/
`sync`/`create from`/`checkout_remote`, amend/signoff commit, partial line staging/discarding with
stale-diff checks, conflict `resolve`, and the in-memory Git output log. All existing routes, fields,
actions and response shapes are unchanged; every addition is Rune-only on the client side and the
TUI is unchanged.

## Change

1. **Source Control panel** (left sidebar view next to Files) — **done in Rune**: commit message box at the top
   (`⌘Enter` commits only while focused), Commit menu (Amend last commit with last message + upstream warning, Sign
   off remembered, Commit all after saying so), **Merge Changes**, **Staged Changes** and **Changes** with counts,
   per-file stage/unstage/discard on hover or keyboard focus, header Stage all / Unstage all / Discard all, tree/list
   toggle remembered. Untracked shown with `U`, discards ask and name the file or count (untracked are deleted).
2. **Hunk and line staging** from the diff tab (stage/unstage/revert selected lines or hunk). Core: `git apply
   --cached` of a generated patch in `git_ops.py`, validated like existing actions.
3. **Status bar** — **done in Rune**: branch name or short detached sha opens the branch picker (switch, create
   branch…, create from…, checkout remote, worktree), in the pane footer and the composer's location line; sync
   button with `↓N ↑M` (or Publish through the push proposal), spinner while running; a short error offers Show
   output.
4. **History:** a Git log view for the repo and per file (`File History` from Files/editor), graph lanes in Rune,
   compact list in the TUI; click a commit → its multi-file diff (06).
5. **Blame:** inline current-line blame (author, relative time, summary) as a muted annotation, toggle command; hover
   shows the full commit.
6. **Stash** — **done in Rune**: stash, stash including untracked, list, apply, pop, drop (asks); `stale_stash`
   refreshes.
7. **Conflicts:** **done in Rune**: Merge Changes rows open the file, Accept current / Accept incoming / Mark
   resolved (`markers_left` reported), and rebase/cherry-pick/revert/bisect banners disable refused actions. The editor
   shows accept buttons on each block's first line; no 3-way merge editor this release.
8. **Git output** — **done in Rune**: a dialog listing `/git/output` entries with command, exit code, duration,
   output and Copy.
9. Works per selected root (project checkout or session worktree), as the Files tree does today.

Core additions have tests (`nexus-core`), docs are in the new indexed `docs/git.md` and `docs/api.md`.

**Done when:** Rune screenshots of the panel, hunk staging, branch picker, history graph, blame and conflict
lenses (no TUI changes); manifest check green.

**Check by hand in 09 (no automated test yet):** a file's history and its paging past 100 commits; history reloading after
a commit and restoring after a restart; blame's label while scrolling; staging, unstaging and discarding single lines
end to end in a real repository; Mark resolved from the editor. The graph draws at most 8 lanes.
