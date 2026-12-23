# Files

Nexus reads, lists, streams and edits files in two scopes:

- **Workspace files** use the project routes (`/api/project/{id}/files...`, `/api/project/{id}/file...`). They take
  paths relative to the project or the named session's directory and never follow symlinks.
- **Host files** use the `/api/fs/...` routes. They take absolute paths on the machine Core runs on, with a leading
  `~` or `~/` expanded by Core. Relative paths are rejected with 400 `path_not_absolute`. Symlinks are followed and the
  resolved `realpath` is what responses show, along with the `requested` path.

## Files sidebar

In Rune and the TUI, folder rows use a right chevron when collapsed and a down chevron when expanded.
The same right chevron after **Worktree** in the new-session context opens its details, not the Worktree toggle.

### Explorer (Rune)

Rune's Files sidebar carries the explorer actions of plan 25/08; the TUI keeps its current Files pane and the new
commands (`files.duplicate`, `copy.file_relative_path`, `files.collapse_all`, `files.open_terminal`,
`files.open_folder`, `files.remove_folder`) are `clients = "rune"`.

- **Inline create and rename:** New file, New folder and Rename open an input row in the tree, never a dialog. Enter
  commits, Esc cancels, and leaving the field commits only when the text changed to a valid name (otherwise it
  cancels). Rename preselects the file stem without its extension (`a.tar.gz` selects `a.tar`). An error stays under
  the row and keeps the typed text. A new file opens in a tab after creation. F2 starts a rename; Enter still opens
  the selected file in the editor. Names cannot be empty, `.`/`..`, contain a separator or control character, or
  take an existing sibling's name.
- **Trash:** Delete confirms first, naming the entry; a folder's dialog says its contents go to the Trash too, and
  any open dirty file at or below the entry is named while its tab stays open with its edits. Confirming sends
  Core's `trash` action; `trash_unavailable` keeps the dialog open with the error and never falls back to permanent
  `delete`.
- **Mutations and remapping:** Duplicate (`duplicate`), Copy Path, Copy Relative Path, Collapse all, and Open in
  integrated terminal (the selected folder or a file's folder, workspace roots only) are in the Files header, menus
  and palette. A rename or move remaps open tabs for the file or folder below it, including buffers, unsaved edits
  and undo history; host files follow too.
- **Drag and drop:** Drop a file on a folder or the root area. The target highlights and a collapsed folder expands
  after 700 ms of hover. A folder into itself or a descendant, and any move onto an existing name, are refused with
  a notice. Folder moves confirm first; file moves run at once and an Undo notice renames them back (if the old name
  was taken again, the notice reports Core's refusal and stays). Finder file drops are ignored by the tree.
- **Auto-reveal:** Settings > Editor > **Reveal active file in Files** is a client setting, off by default. When on,
  the Files tree expands and scrolls to the active file without taking focus.
- **Open Folder…:** a typed-path dialog with `/api/fs/list` completion and, on desktop, the native folder picker. The
  trusted local client adds the chosen absolute folder as an **Added folder** section under the project tree for
  this session (remembered per session on the client). It refreshes on expand, after its own mutations and with the
  Refresh button, and changes through `/api/fs/mutate`; its files open as Core-host tabs. It has no search, watcher or
  Git badges, as its header tooltip says, and its context menu removes it. An untrusted client gets the `local_only`
  notice and adds nothing.

## Trust rule

The host file routes and recent-file absolute entries are for the trusted local client only: the TCP peer must be
loopback (IPv4 or IPv6) and the request must carry no proxy identity header (`Forwarded`, `X-Forwarded-*`,
`X-Real-IP`, `X-Client-IP`). When the request sends an `Origin`, it must be a loopback same-origin URL matching the
`Host` and Core's listening port, so a cross-site browser page cannot use a local daemon.

Every other client gets 403 `{"error": ..., "code": "local_only"}`. The check fails closed, including when the peer is
unknown. The wider `/api` surface keeps its existing auth: when Core is bound to loopback and a bearer token is
configured, every route requires `Authorization: Bearer <token>` (401 otherwise); without a token `/api` has no
generic Origin check, which is why the host file routes add the Origin check above. Recent-files `GET` stays readable
to untrusted clients but omits absolute entries; `POST` of an absolute path from an untrusted client is 403
`local_only`, while workspace-relative entries (`{project_id, path}`) remain allowed.

## Mutations

`POST /api/project/{id}/files?session=` takes `{action, path, to?}` for a workspace entry. The actions are
`create_file`, `create_dir`, `rename`, `delete` (permanent), `duplicate` and `trash`; `rename` also moves and never
replaces an existing destination. `duplicate` copies a file or folder beside the original as `name copy.ext`, then
`name copy 2.ext` and so on, never overwriting; symlinks inside a copied folder are copied as links and never followed.
Folders over 2,000 entries or 500 MiB are refused with code `too_large`; a failed copy leaves nothing behind.
`trash` uses the system trash through Send2Trash and refuses with code `trash_unavailable` when no trash is
available, never falling back to permanent deletion. Symlink entries and traversal remain rejected. These mutations
publish a global `files.changed` event with `source: "user"`, `action`, `path` and, for rename/duplicate, `to`.
Errors have `{error, code}`.

`POST /api/fs/mutate` is the host-scoped mutation route with the same trust check as the other `/api/fs` routes
(403 `local_only`). Its body is `{action, path, to?}` with absolute or `~` paths, for `create_file`, `create_dir`,
`rename`, `duplicate` and `trash`; there is no permanent delete. It returns `{action, path, to}` with resolved paths
(`to` is null when the action has no destination). `rename` and `trash` act on a final symlink itself, not its
target. Renaming or trashing `/`, the home folder, Nexus's own state folder, a filesystem root, any registered project
root, or a folder that contains one is refused with 403 `protected_path`. Folders are compared by identity, so another
spelling of the same folder (letter case on macOS) is refused too. Duplicate has the same naming, symlink and `too_large` rules, and
trash the same `trash_unavailable` rule. It publishes `files.changed` for each known project or worktree containing
the source or destination, so a rename across two projects publishes for both.

## Quick Open (Rune)

Rune's **⌘P** (`files.quick_open`, Rune only) opens a centred Quick Open picker. Its keys are
`files.quick_open` for Quick Open, `palette.open` for the command palette (moved to **⌘⇧P** in Rune) and
`editor.preview` for Markdown preview (**⌘⇧V**). The TUI is unchanged: `ctrl+p` is the palette and
`ctrl+shift+p` is Markdown preview.

- **Empty query**: the focused session's open file tabs first, then recent files from `GET
  /api/recent-files`, deduplicated by resolved path. Untrusted clients receive only the workspace entries
  Core exposes.
- **Typing**: `GET /api/project/{id}/files/search?q=&limit=30&directories=1&session=` (the session when the
  Files root is a worktree), showing the file name first and the directory muted with matched characters
  highlighted. Replies are debounced and stale replies are dropped by request id and sequence.
- **`/` or `~` prefix**: path completion from `GET /api/fs/list?path=`; folders end in `/`, Tab completes
  the selected entry, and Enter on a folder goes through `open_path` (reveal inside the workspace, system
  file manager outside). On an untrusted client the 403 `local_only` reply becomes one line of explanation
  instead of results.
- **`:line[:col]`**: split from the query and applied to the chosen file. Paths are passed literally to
  `open_path` — no URL parsing or percent decoding, so names containing `#` or `%` open as typed.
- **`@`**: shows "Symbols are not available yet". **`>`**: closes Quick Open and opens the command palette
  with the rest of the text as its query.
- **Enter** opens a pinned tab, **⌘Enter** opens to the side through `open_path::open`; Up/Down move, a
  click activates a row, and Esc closes and restores focus.
- **Compare with…** picks its left file through the same Quick Open, accepting workspace files and
  absolute/`~` host paths (with the same `/api/fs/stat` + `/api/fs/file` read and `local_only` reason).

In the web build the browser may reserve Cmd/Ctrl+P for Print; the manifest binding stays `cmd+p` as
decided rather than inventing another chord.

## Opening, caps and stat

Operations open the path first with `O_NONBLOCK`, then `fstat` the descriptor, so a FIFO or device never hangs and a
symlink swap cannot redirect the check. `GET /api/fs/file` and `GET /api/fs/raw` accept regular files only; FIFOs,
devices, sockets and directories are refused with 400 `not_regular_file` (listing a non-directory is 400
`not_directory`). The text cap stays 1 MiB. A larger or binary file returns the same 415 `not_text` body as the
project editor route (`error`, `code`, `mime`, `size`, `reason: "binary" | "too_large"`), so clients can show the info
card.

`GET /api/fs/stat` reports `path` (resolved), `requested`, `kind` (`file`, `directory`, `fifo`, `socket`, `device`,
`other`), `size`, `mtime`, `mime`, `editable` (regular UTF-8 text within the cap), `too_large` and `project`.

Rune's Compare with… file picker also accepts an absolute or `~` host path for the left side: it stats the path
through `/api/fs/stat` and reads its text through `/api/fs/file`; an untrusted client's 403 `local_only` stays in the
picker as a short reason. The right side of a compare is always the clicked workspace file's working copy.

`project` is `{project_id, directory, path}` when the resolved path is inside a registered project root or worktree;
the deepest root wins, `directory` is that resolved root and `path` is relative to it. Otherwise it is `null`.
Clients route such paths to the normal project tab and sidebar. A host write inside a known project publishes the
normal `files.changed` event (`source: "editor"`) and invalidates that root's search index.

`PUT /api/fs/file` takes `{path, content, revision}` (body up to 8 MiB for JSON escaping; content still at most 1
MiB). `revision` is the SHA-256 revision a read returned, or `"new"` to create. A mismatch is 409 `stale_file` with
`current_revision`. The write replaces the resolved target atomically (temporary file plus rename), so a symlink
stays a symlink and the target keeps its mode.

## Link routing (Rune)

Rune routes timeline file and folder links through `nexus-rune/src/open_path.rs`; the TUI keeps its own link handling
and rejects out-of-root links. Rune parses absolute paths, `~/…`, `file://` URLs and relative paths (relative to the
focused workspace) in assistant Markdown links, inline-code paths, plain user text and tool output, with `:line[:col]`
and percent decoding (a malformed escape keeps the literal text). Hover shows the resolved path and action without
statting; the right-click menu offers Open, Open to the side, Reveal in sidebar / Reveal in Finder, and Copy path (web
links: Open, Open to the side, Copy link).

- A file inside the focused workspace opens as a normal tab at the line and column; a folder reveals and expands in
  the left Files sidebar (opening it if hidden). Open to the side reuses the right split group.
- A file in another known project or in a session-less worktree Core cannot address, and any file outside every
  workspace, opens as a **Core-host tab** by resolved absolute path: text files are editable through `/api/fs/file`
  (revisioned saves, 409 `stale_file`), images, audio and video use the `media_view` viewers over `/api/fs/raw`, and
  PDFs and binary or oversized files show the info card. Core-host tabs show the absolute path and **Reveal in
  Finder**; their info card **Open in default app** uses `/api/fs/open`.
- A folder outside every workspace opens in the system file manager through `/api/fs/open` (falling back to `reveal`
  when Core refuses `open` on a non-regular file). A missing path shows "File not found" and opens no tab.
- Untrusted (remote/phone) clients get the local-only notice for outside paths and stay workspace-only.
- Symlinks resolve on Core (`/api/fs/stat` returns the resolved path, `requested` the input); Rune displays the resolved
  path. A symlink whose root differs lexically still opens in the project tab selected by Core's `project` field.
- `/api/fs/open` is the trusted local client only; a 403 `local_only` stays a short notice in the client.

## Routes

| Method | Path | Body / query | Returns |
| --- | --- | --- | --- |
| GET | `/api/fs/stat` | `?path=` | stat object above |
| GET | `/api/fs/list` | `?path=` | `{path, requested, entries}`; entries have `name`, `kind`, `size`, `mtime`, `git_status` (null), `ignored` |
| GET | `/api/fs/file` | `?path=` | `{path, requested, content, revision, language}` or 415 `not_text` |
| PUT | `/api/fs/file` | `{path, content, revision}` | `{path, requested, revision, bytes}` or 409 `stale_file` |
| GET | `/api/fs/raw` | `?path=`, optional `Range` | raw bytes streamed with the same headers and single-range 206/416 behavior as the project raw route |
| POST | `/api/fs/open` | `{path, action: "open" \| "reveal"}` | `{opened}` or `{revealed}`, plus `path` and `requested`; `open` needs a regular file, `reveal` a file or directory; only on the trusted local client (403 `local_only`) |
| POST | `/api/fs/mutate` | `{action, path, to?}` | `{action, path, to}` with resolved paths; only on the trusted local client (403 `local_only`) |
| GET | `/api/recent-files` | | `{files: [...]}` most recent first; untrusted clients get no absolute entries |
| POST | `/api/recent-files` | `{project_id, directory?, path}` or `{path}` (absolute) | `{files: [...]}` after recording the entry |

## Search

`GET /api/project/{id}/files/search?q=&limit=&directories=&session=` returns `{query, paths}` over the visible
tracked plus untracked, non-ignored files of the selected root. It is a cached in-memory index per root (at most 8
roots), built off the event loop on first query, invalidated by file mutations and `files.changed` events, and
refreshed after a 3-second TTL while serving the previous index. Queries run off the event loop.

Matching is case-insensitive with ranked tiers: exact basename, basename prefix, basename substring, path substring,
then fuzzy subsequence with bonuses for word-boundary starts and contiguous runs. Ties order by depth, directories
ahead of files, then path. `limit` defaults to 30, caps at 100, and 0 returns nothing. `q` defaults to `""`, which
lists the first visible paths. The walk skips hidden entries and all symlinks and stops after 50,000 entries.

## Recent files

Core keeps the last 50 opened paths, most recent first and deduplicated, in `$NEXUS10_HOME/recent-files.json` (mode
0600, parent 0700, written atomically via a temporary file and rename; concurrent posts are serialized). A corrupt or
unreadable file is treated as empty and replaced by the next write. A workspace entry is stored relative with its
`project_id` and optional `directory`; an outside-workspace entry is stored as its resolved absolute path.
