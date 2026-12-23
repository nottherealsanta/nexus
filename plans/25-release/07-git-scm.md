# 07 — Source Control like VS Code (Rune + Core; TUI unchanged)

**Status:** Core half landed (Git API in `git_ops.py`, `git_history.py`, `git_patch.py`,
`/git/*` routes, `docs/git.md`). The Source Control UI lands in **Rune only**; the TUI
keeps its current Git capabilities and is unchanged (client rule, 2026-12-22).
**After:** 06 (reuses diff tab and gutter markers).

## Today

Status list, diff tabs, stage/unstage, commit, fetch/pull/push, branch create/switch/delete, discard
(`manifest.toml:3061–3163`; Core `git_ops.py`, `/git/action`). The Core half now adds the full Git
contract in [docs/git.md](../../docs/git.md): head/upstream/ahead/behind/operation/conflicts/stash count,
staged and unstaged line counts, log/commit/commit diff (rename-following, first-parent merges),
blame tied to the file revision, stash list and sha-addressed stash actions, `stage_all`/`unstage_all`/
`sync`/`create from`/`checkout_remote`, amend/signoff commit, partial line staging/discarding with
stale-diff checks, conflict `resolve`, and the in-memory Git output log. All existing routes, fields,
actions and response shapes are unchanged; every addition is Rune-only on the client side and the
TUI is unchanged.

## Change

1. **Source Control panel** (left sidebar view next to Files): commit message box at the top (`⌘Enter` commits,
   amend toggle, sign-off setting), **Staged Changes** and **Changes** sections with counts, per-file `+`/`−`/discard
   buttons on hover, tree/list toggle, "Stage all" / "Unstage all". Untracked shown with `U`, conflicts in their own
   **Merge Changes** section.
2. **Hunk and line staging** from the diff tab (stage/unstage/revert selected lines or hunk). Core: `git apply
   --cached` of a generated patch in `git_ops.py`, validated like existing actions.
3. **Status bar:** branch name (click → branch picker: switch, create from…, checkout remote, worktree), sync button
   with `↓N ↑M` (pull then push), spinner while running; errors open the Git output. (Core routes are
   in [docs/git.md](../../docs/git.md); Rune UI to do.)
4. **History:** a Git log view for the repo and per file (`File History` from Files/editor), graph lanes in Rune,
   compact list in the TUI; click a commit → its multi-file diff (06).
5. **Blame:** inline current-line blame (author, relative time, summary) as a muted annotation, toggle command; hover
   shows the full commit.
6. **Stash:** stash (incl. untracked), list, apply, pop, drop.
7. **Conflicts:** a conflict file shows "Accept current / incoming / both" lenses above each block and a "Mark
   resolved" action (staging it); no 3-way merge editor this release.
8. **Git output:** a log of the git commands Nexus ran, for errors.
9. Works per selected root (project checkout or session worktree), as the Files tree does today.

Core additions have tests (`nexus-core`), docs are in the new indexed `docs/git.md` and `docs/api.md`.

**Done when:** Rune screenshots of the panel, hunk staging, branch picker, history graph, blame and conflict
lenses (no TUI changes); manifest check green.
