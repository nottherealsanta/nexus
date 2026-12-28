# Git control-plane API

Rune's Source Control view is built from these project routes. Every route is a
project route and accepts the optional absolute `worktree` query parameter,
defaulting to the checkout containing the project. The target must be a
registered, non-bare checkout belonging to the project's repository.

All reads never block mutations and never refresh the index on disk: every Git
read runs with `--no-optional-locks`, disables external diff and textconv, passes
literal pathspecs after `--`, and validates every ref or commit id so a value
starting with `-` cannot become an option. Reads run as subprocesses off the
event loop. Existing status, diff and action response fields and shapes are
unchanged; only the fields and routes below were added.

## `GET /api/project/{id}/git`

Existing fields stay: `worktree`, `branch` (the porcelain branch header),
`changes`, `changes_omitted`, `branches`, `branches_omitted`, `push_upstream`.
Added:

| Field | Type | Meaning |
| --- | --- | --- |
| `head` | `{branch, sha, detached}` | Current branch (`null` when detached), full commit id (`null` on an unborn branch), and whether HEAD is detached (no symbolic branch) |
| `upstream` | `string \| null` | Short upstream ref of the current branch, e.g. `origin/main` |
| `ahead`, `behind` | `int \| null` | Commits ahead of / behind the upstream; both `null` when there is no upstream or it cannot be resolved |
| `operation` | `merge \| rebase \| cherry-pick \| revert \| bisect \| null` | In-progress sequencer operation |
| `conflicts` | `[{path, code}]` | Unmerged paths with the two-character porcelain v1 status code (`UU`, `AA`, `DU`, etc.) |
| `stash_count` | `int` | Number of stash entries |

Each change keeps `path`, `status`, `old_path`, `staged`, `unstaged`, `added`,
`removed` and gains:

| Field | Meaning |
| --- | --- |
| `staged_added`, `staged_removed` | Line counts from `git diff --cached --numstat` |
| `unstaged_added`, `unstaged_removed` | Line counts from `git diff --numstat` |

`added` and `removed` remain the staged plus unstaged totals. Binary/untracked
counts are 0.

## History

### `GET /api/project/{id}/git/log?path=&ref=&skip=&limit=`

Returns `{commits, more}`. `path` is an optional literal path; when given, Git
follows renames (`--follow`). `ref` defaults to `HEAD` and is resolved to a
commit (an unborn `HEAD` returns an empty page). `skip` defaults to 0;
`limit` defaults to 100 and is 1–500. `more` is true when further commits exist
after this page.

Each commit is:

```json
{"sha": "<full>", "parents": ["<full>"], "author": "Name", "email": "a@b",
 "time": 1700000000, "subject": "summary", "refs": ["HEAD -> main", "origin/main"]}
```

`time` is Unix seconds. `refs` contains Git's decoration labels split on `, `
(`HEAD -> main`, `tag: v1`, `origin/main`).

### `GET /api/project/{id}/git/commit?sha=`

`sha` is a 7–64 digit hexadecimal commit id. Returns
`{commit, files, clipped}`. `commit` has the log fields above plus `body` (the
message body without its trailing newlines). `files` are
`[{path, old_path, status, added, removed}]`: `status` is Git's name-status code
(`A`, `D`, `M`, `T`, `R100`, `C100`, …), `old_path` is non-null only for
renames/copies, and binary files have 0/0 counts. Merges are compared with their
first parent; a root commit is compared with the empty tree. At most 5000 files
are returned and `clipped` is true when more exist.

### `GET /api/project/{id}/git/commit/diff?sha=&path=`

Returns `{path, diff, clipped}` for one literal path in a commit, using the same
first-parent / empty-tree rule. `diff` is the `-p -M` patch capped at 1 MiB;
`clipped` is true when the patch was longer.

### `GET /api/project/{id}/git/blame?path=`

For a working-tree file, returns
`{path, revision, ranges, commits, clipped}`. `revision` is exactly the
`sha256:<hex>` digest returned by `GET /api/project/{id}/file` for the same
working file, so a client can detect a mismatch. `ranges` is
`[{start, count, sha}]` in file order; `start` is a 1-based line number and
`sha` is `null` for uncommitted lines. `commits` maps each non-null sha to
`{author, time, subject}` (Unix seconds). The porcelain output is capped at
2 MiB; exceeding it sets `clipped` and returns the complete lines parsed so far.

## Stash

### `GET /api/project/{id}/git/stash`

Returns `{entries}` newest first, each
`{index, sha, message, time, branch}`. `index` is the current `stash@{N}`
position (0 newest), `sha` the full stash commit id, `time` Unix seconds, and
`branch` the branch parsed from the stash subject (`On <branch>: …` or
`WIP on <branch>: …`; `null` if absent). `message` is the subject with that
`On <branch>: ` / `WIP on <branch>: ` prefix removed.

Actions `stash_push`, `stash_apply`, `stash_pop` and `stash_drop` (below) act by
content, not by a client-supplied index: Core locates the entry whose full `sha`
matches at execution time. If it is gone, the response is HTTP 409 with code
`stale_stash`. `stash_apply` passes the sha to Git; `stash_pop` and `stash_drop`
resolve the fresh `stash@{N}` index for that sha immediately before running.

## Actions

`POST /api/project/{id}/git/action` requires `Idempotency-Key` and runs under the
runtime's worktree mutation lock. Every action returns `{output, status}` where
`status` is the full `GET /git` response.

### Confirmation rules

Without `confirmed_live`: `stage`, `unstage`, `stage_all`, `unstage_all`,
`resolve`, and `patch` with `op` `stage` or `unstage`.

With `confirmed_live` (an array of working-session ids): `commit`, `fetch`,
`pull`, `push`, `sync`, `switch`, `branch_create`, `create`, `branch_delete`,
`branch_delete_force`, `checkout_remote`, `stash_push`, `stash_apply`,
`stash_pop`, `stash_drop`, `discard`, and `patch` with `op: "discard"`. Core
rechecks working sessions under the lock and returns 409 `worktree_live` with
fresh `working`/`idle` lists if a working session was not confirmed.
`branch_delete_force` additionally requires `force_confirmed: true`.

### Existing actions (unchanged)

`stage`/`unstage` (`paths`, 1–1000 literal paths), `discard` (`paths`, restores
tracked worktree content or deletes regular untracked files without following
symlinks), `commit`, `fetch`, `pull` (`--ff-only`), `push` (never forces; a
single-remote proposal must be confirmed by passing its remote as `value`),
`switch`, `branch_create`, `branch_delete`, `branch_delete_force`.
`branch_create` now also accepts optional `from`.

Destructive actions `discard`, `stash_drop` and `patch` `discard` use the same
keyed, live-session and confirmation rules as `discard` always did.

### Added actions

- `stage_all`: no fields; stages every change including deletions and untracked
  files (`git add -A`). No confirmation.
- `unstage_all`: no fields; resets the index to HEAD without touching the
  working tree (`git reset -q`). No confirmation.
- `sync`: optional `value` (push proposal confirmation, like `push`). Runs
  `pull --ff-only`, then the normal push. A pull failure stops before push and
  the error starts `sync pull failed: …`; a push failure starts
  `sync push failed: …`. Each Git command is logged separately under action
  `sync`. Requires confirmation.
- `commit`: existing `value` message plus optional booleans `amend` and
  `signoff`. With `amend: true` and an empty/whitespace message, the previous
  message is kept (`--amend --no-edit`). Otherwise the message must be 1–65536
  bytes. `signoff: true` adds `--signoff`. Commit is allowed during a merge once
  no unmerged files remain; during rebase, cherry-pick, revert or bisect it is
  refused with an error saying to finish or abort in a terminal. Requires
  confirmation.
- `create`: `value` is the new branch name; optional `from` is a branch, tag or
  commit resolved to its commit id. Creates the local branch without switching.
  Requires confirmation.
- `checkout_remote`: `{branch}` names a remote-tracking branch such as
  `origin/feature`, or an unqualified name that matches exactly one remote's
  ref. Creates the tracking local branch and switches to it; refuses when the
  local branch already exists. Requires confirmation.
- `resolve`: `{path, keep}` where `keep` is `working`, `ours`, `theirs` or
  `delete`. Valid only for an unmerged path; stages the result for that one
  literal path and works during merge/rebase/cherry-pick conflicts. `working`
  keeps the working file and is refused with HTTP 409 code `markers_left` while
  a line starts with seven `<`, `=` or `>` conflict markers. `ours`/`theirs`
  check out stage 2/3 (or stage a deletion when that side is absent); `delete`
  removes the path and stages the deletion. No confirmation.
- `patch`: partial line staging; see below. Only `op: "discard"` needs
  confirmation.

### Partial staging: `patch`

Body:

```json
{"action": "patch", "path": "src/file.ts", "area": "unstaged",
 "op": "stage", "diff_id": "sha256:…", "lines": [17, 18, 23]}
```

- `area` is `unstaged` or `staged`; `op` is `stage`, `unstage` or `discard`.
  `stage` requires `area: "unstaged"` (applies to the index with
  `git apply --cached`), `unstage` requires `area: "staged"` (applies the
  reverse edit to the index with `git apply --cached`), and `discard` requires
  `area: "unstaged"` and changes only the working tree (`git apply` without
  `--cached`).
- `diff_id` must equal the `unstaged_id` or `staged_id` from `GET /git/diff` for
  that path and area. Core regenerates the complete unclipped diff and hashes it
  again; a mismatch is HTTP 409 code `stale_diff`.
- `lines` are 0-based line numbers in that section's complete diff text, counted
  by splitting the text on `\n` (header lines occupy line numbers too). Each
  entry may name only a `+` or `-` content line inside a hunk; headers, hunk
  headers and context lines are rejected with code `invalid_lines`. 1–10000
  integer line numbers are accepted.
- Clients never send patch text. Core builds the patch from the regenerated
  diff. Selecting a line stages/unstages/discards that change; unselected `-`
  lines remain context and unselected `+` lines are omitted, so partial
  selections inside one hunk are exact.
- Handled: files without a trailing newline (`\ No newline at end of file`),
  CRLF line endings, added and deleted files, renamed files (headers are
  rewritten to the path being patched), and paths with spaces or non-ASCII
  characters (Git C-style quoted). Binary diffs are refused with code `binary`
  and mode changes (`old mode`/`new mode`) with code `mode_change`; both are
  checked before lines.
- Before applying, Core runs `git apply --check [--cached] --unidiff-zero
  --whitespace=nowarn`; a failing check changes nothing and returns 400 code
  `patch_check_failed`. The real apply failure is 400 code `patch_failed`.
  `discard` is refused whenever its check run fails and never touches the index.

### Diff ids

`GET /api/project/{id}/git/diff` gains `staged_id` and `unstaged_id`: each is
`"sha256:" + hex` of the complete, unclipped raw diff bytes for that section
(the same bytes the route truncates to 1 MiB for `staged`/`unstaged` text; the
hash always covers the full diff). For an untracked file the unstaged id hashes
Git's synthesized new-file patch.

### Errors

Read and action validation failures are HTTP 400. Conflict responses carry
`code`:

| Status | `code` | When |
| --- | --- | --- |
| 409 | `worktree_live` | Working sessions were not confirmed |
| 409 | `stale_diff` | `patch` `diff_id` does not match the regenerated diff |
| 409 | `stale_stash` | The stash entry with that sha is gone |
| 409 | `markers_left` | `resolve` with `keep: "working"` while conflict markers remain |
| 400 | `binary` | Partial patch attempted on a binary diff |
| 400 | `mode_change` | Partial patch attempted on a mode-changing diff |
| 400 | `invalid_lines` | A requested line is not a `+`/`-` diff line |
| 400 | `patch_check_failed` | `git apply --check` failed; nothing changed |
| 400 | `patch_failed` | `git apply` failed after the check passed |

A rebase in progress refuses mutations with an error saying to finish or abort
it in a terminal; continuing or aborting a rebase is not offered.

## `GET /api/project/{id}/git/output`

Returns `{entries}`: the last 100 Git commands Nexus ran by user action for that
worktree, oldest to newest, kept in memory (lost when Core restarts). Reads are
never recorded. Each entry is
`{time, action, command, exit, duration_ms, output, clipped}`:

- `time`: Unix seconds (float).
- `action`: the user action name (`stage`, `commit`, `sync`, `patch`, `resolve`,
  …). Multi-command actions record one entry per Git command; `sync` records
  separate pull and push entries, and `patch` records its check and apply runs.
- `command`: `git` plus shell-quoted arguments (patch stdin is never included).
- `exit`: Git's exit status (`-1` when the command timed out or could not start).
- `duration_ms`: wall duration in milliseconds.
- `output`: combined stdout and stderr, with URL credentials (the `userinfo@`
  part of `scheme://…`) removed from both stored output and command text.
- `clipped`: true when Git output exceeded the capture limits (16 MiB stdout,
  64 KiB stderr) or when the stored output was cut to 64 KiB.

## Events

Every mutation publishes global `git.changed`. `switch`, `pull`, `discard`,
`sync`, `stash_push`, `stash_apply`, `stash_pop`, `checkout_remote`, `resolve`
and `patch` with `op: "discard"` also publish `files.changed` (all files).
Neither enters a session timeline.


## Rune client

The Rune desktop and web client (not the TUI, phone or NSH) uses the full contract above for its Source Control
panel (`nexus-rune/src/scm.rs`):

- The commit box commits on `⌘↩` only while focused and keeps its draft per worktree until a commit succeeds;
  the menu offers Commit, Amend last commit (fills the last message when empty and warns when `ahead` is 0), Sign
  off (remembered) and Commit all (`stage_all`, then commit, only when nothing is staged and after confirming).
- Sections are **Merge Changes** (from `conflicts`, only when present), **Staged Changes** and **Changes**, with
  counts from `staged_*` / `unstaged_*`, status letters (`U` for untracked), tree/list (remembered), row
  Stage/Unstage/Discard on hover or keyboard focus, and header Stage all / Unstage all / Discard all. Every discard
  asks first, naming the file or the number of files and saying untracked files are deleted.
- Conflict rows open the file and offer Accept current (`ours`), Accept incoming (`theirs`) and Mark resolved
  (`working`, surfacing `markers_left`). During rebase, cherry-pick, revert or bisect a banner names the operation
  and says to finish it in a terminal; refused mutations are disabled.
- Branch/sync controls live in the pane footer. The composer's location line has the branch alone, in the path's
  type, for the session's own checkout. The branch or short detached sha opens
  the picker (Switch, Create branch…, Create from…, Checkout remote branch, worktrees); sync shows `↓N ↑M` and runs
  `sync`; no upstream offers **Publish** through the push proposal; a spinner shows while running and a failure
  shows a short error with **Show output**.
- The Stash menu lists entries with Apply, Pop and Drop (Drop asks) and refreshes on `stale_stash`; the Git output
  dialog shows `/git/output` (command, exit, duration, output, Copy) and `git.changed` refreshes without losing the
  draft, selection, scroll, open menu or picker, dropping replies from a previous worktree.
- Git diff tabs offer Stage, Unstage and Discard per hunk and for clicked changed lines, through `patch`. On
  `stale_diff` the diff reloads and nothing is applied; discarding is refused while the file has unsaved edits.
- A file with complete conflict blocks shows Accept current / incoming / both on each block's first line. They edit
  the buffer only; once it is saved without blocks, Mark resolved stages it.
- The History tab lists commits with lanes (none for one file), the commit's message and files, and opens a file's
  commit diff read-only. Blame shows who last changed the caret's line; it is off by default (Settings › Editor).
- Rune-only commands in the palette: `git.commit_amend`, `git.stage_all`, `git.unstage_all`, `git.sync`,
  `git.stash`, `git.stash_untracked`, `git.output`, `git.checkout_remote`, `git.stage_selection`,
  `git.unstage_selection`, `git.discard_selection`, `git.history`, `git.file_history`, `git.toggle_blame`.
