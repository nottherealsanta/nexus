# 96 · Turn changes: a diff of what this agent changed in this turn

State: **planning only, deferred by the user (2026-12-28)**. Nothing here has landed. Do not start without the user's
go-ahead.

## Why

The reply's footer lists recorded checks (`cargo check failed · cargo test failed · +9 · code changed since`) and its
details popover prints every command. The user finds it messy, and it misleads: runs in the wrong folder, corrected
seconds later, stay red. The user does not want pass or fail results there (step 0).

What the user wants instead: one item, for example `3 files changed`, that opens a diff of **exactly what that turn
changed**. If it cannot be exact, it must not pretend to be.

## The hard part: who made a change

Several agents often work in one folder on one branch. Measured read-only on 2026-12-28 in the user's database: of 275
recorded root turns, **50 (18%) overlapped another session's turn in the same folder**. This counts whole turns, not
commands, and misses the user's own editing.

**Git cannot answer it.** Git stores content, not which process wrote a file. The author field exists only on commits
and names whoever committed, not who edited. Comparing two snapshots says *what* changed between them, never *who*.

What Nexus knows for each way of changing a file:

| Change made by | What is known | Attribution |
| --- | --- | --- |
| `edit`, `write`, `patch` | Nexus writes the file itself: path, content before and after | Certain |
| A foreground `bash` command (`sed -i`, a formatter, a script) | When it started and ended, and the folder's state at both | Certain only if nothing else could write there meanwhile |
| A background job | The same, but over minutes or hours, possibly several turns | Usually uncertain |
| `git pull`, `checkout`, `merge` in a command | The command and the moved HEAD | The agent caused it, but did not write the content |
| Another Nexus session | Its own edits and command windows, as above | Known, so it can be subtracted |
| The user's editor, or a program outside Nexus | Nothing, except saves made in Rune | Invisible; can only make a result uncertain |

## Options considered

1. **Snapshot at turn start and end.** Simple, catches everything; wrong whenever another session overlaps. Turns are long.
2. **Edit tools only.** Never wrong, but leaves out shell edits without saying so.
3. **Snapshot around each command, combined with the edit records (recommended).** Shrinks the window in which two agents
   can be confused from a whole turn to one command, and Nexus knows when windows overlap, so it can say "not sure".
4. **Ask the operating system which process wrote.** The only direct answer in a shared folder. On macOS it needs
   Endpoint Security (a root process with an Apple-granted entitlement); `fs_usage` needs root. FSEvents does not name
   the process. Injecting a library into child processes fails for protected system programs. Linux has more choices
   (`fanotify`, `strace`, overlay mounts), but the user's machine is a Mac. Not now.
5. **One worktree per agent.** The only complete answer without OS help: nobody else writes there, so a snapshot
   *is* the agent's work. Costs disk, build caches and a merge. Nexus already has worktrees; offer it, do not force it.

## Recommended design

### Record

- **Edit tools:** store path and before/after content ids at the write.
- **Commands** (`bash`, `code`, background jobs): snapshot before and after. The difference is the *candidate* set.
  Skip the second snapshot when a cheap status fingerprint (`checks.rs::fingerprint`) did not change.
- **Snapshots:** Git trees built with a private index and object folder, so the user's index, refs, stash and
  repository are never touched:
  `GIT_INDEX_FILE=<copy> GIT_OBJECT_DIRECTORY=<nexus home> GIT_ALTERNATE_OBJECT_DIRECTORIES=<repo>/objects git add -A && git write-tree`.
  Tried on this repository, `nexus-rune` and `nexus-tui` with clean trees: 0.01 to 0.09 s, no objects written, status
  unchanged. Not measured: a dirty tree, many untracked files, or a busy machine.
- **Submodules** get their own snapshot each; a parent tree only records the submodule's commit.
- **Sub agents:** record under their own session, then roll up into the root's turn, worktrees included and labelled.

### Attribute

For every changed file in a command's candidate set:

1. Another session's edit tool wrote it in this window and the content matches: remove it, it is theirs.
2. No other writer Nexus knows of was active in that folder during the window: **this agent**.
3. Another session's command overlapped, or Rune saved the file: **shared**. Never guess from the command text.

When HEAD moved because of a pull, checkout or merge, list what arrived as `from Git`, apart from the agent's edits.

A turn's result is these records in order, not end minus start, so another agent's work between two commands never enters.
If two agents changed one file, show only this agent's steps; if they cannot be separated, mark the file shared.

**Remaining gap:** a program outside Nexus that writes during a command looks like the agent. The view must not claim
proof: say "changed during this turn", not "written by".

### Show

- Footer: `3 files changed`; `3 files changed · 1 shared` when unsure; nothing when nothing changed or there is no record.
- A click opens the existing diff view with a turn scope: the agent's files first, then **Shared with another session**
  (naming it) and **From Git**. It shows the saved contents, so later edits do not alter it.
- A new view is Rune only (client rule). No phone surface without the user's approval.
- Checks leave the footer and details (step 0). If they are wanted, they belong in this view, one line each.

### Keep and protect

- Saved content can include secrets in untracked files (`.env` not ignored). Store it only on this machine with user-only
  permissions, never in the user's repository, and never send it to a model.
- Skip untracked files over a size limit and say so in the view. Ignored files and folders without Git are not covered
  by commands; edit tools still are.
- Remove records with their session and after a retention period; put a cap on total size.
- A failed or slow snapshot never delays or fails a command: record "not known" and show no count.

## Steps

0. **Remove checks from the footer and Turn details** in Rune and the TUI; Core keeps recording them. Can land on its own.
   Prepared but not merged, on the local branch `footer-no-checks` of each client: Rune `016882f` (worktree
   `../nexus-rune-no-checks`), TUI `d11076c` (worktree `../nexus-tui-no-checks`). The TUI's full suite passed. Rune's
   library tests had one failure, a scroll test that also fails intermittently on `origin/main`; its integration tests have
   not been run to the end. When it lands, update `docs/api.md`, `docs/tools.md`, the porting ledger's checks row and
   [25 daily use, section 5](25-release/25-daily-use-improvements.md), and bump both pins together.
1. **Measure, no UI.** From existing data: how often do *commands* (not turns) of different sessions overlap in one folder, and
   how much of the changes come from edit tools versus commands? Time snapshots on a dirty tree under load.
   **Gate:** if overlapping commands leave more than about 5% of changed files shared, prefer option 5 and stop here.
2. **Record edit tools and commands** in Core, off by default.
3. **Attribute**, with the test cases below.
4. **Serve** `GET /api/session/{id}/turn/{turn_id}/changes` and a file count on the turn summary.
5. **Show** in Rune: footer item, turn-scoped diff, scenario and screenshots. Turn it on after some days of daily use.

## Tests that decide whether it is right

- `sed -i` in bash, alone in the folder: listed as this agent's.
- Agent A runs a command while agent B uses `edit` on another file: B's file is not in A's turn.
- Both run shell commands at once: files are shared, never silently given to one.
- Both edit the same file in turn: each turn shows only its own step.
- The user saves a file in Rune during a command: shared.
- A formatter touches 200 files; a command commits its own edits; a `git pull` brings in others' work.
- A background job that ends two turns later; a Core restart in the middle of a command.
- An edit in a submodule; a sub agent in another worktree; a file changed and then restored (not listed).
- The user's index, stash, refs and `git status` are identical before and after.

## Open decisions for the user

1. Is **shared** acceptable, or should the item be hidden whenever a turn is uncertain? (Proposed: show it.)
2. How long to keep saved contents? (Proposed: 30 days.)
3. Should Nexus suggest a worktree when a second agent starts in the same folder? (Proposed: a suggestion, never automatic.)

Related: [77 Task continuity and evidence](77-task-continuity.md), [78 Interaction quality](78-interaction-quality.md),
[25 daily use, section 5](25-release/25-daily-use-improvements.md).
