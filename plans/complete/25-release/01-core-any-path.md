# 01 — Core: open any path for trusted clients; file search; recent files

**Status:** Done 2026-12-23. **After:** 00. **Blocks:** 02, 03, 04. Contract: [docs/files.md](../../../docs/files.md).

## Today

`nexus-core/nexus/files.py:74–91` rejects absolute paths, `..`, `.` and symlinks; routes are project-scoped
(`server.py:3383–3388`, roots `:2204–2212`); text capped at 1 MiB (`files.py:191–208`). `files.open_system` /
`open_location` are loopback-only (`server.py:2320–2332`).

## Change

- New host-scoped routes (names to confirm against the route table): `GET /api/fs/stat`, `GET /api/fs/list`,
  `GET /api/fs/file`, `GET /api/fs/raw` (range requests for video), `PUT /api/fs/file` (revisioned, same stale-save
  rule), `POST /api/fs/open` (system app / reveal), taking **absolute** paths (`~` expanded by Core).
- Allowed only for the trusted local client (same check as `files.open_system`); every other client gets 403. Paths are
  resolved with `realpath`; symlinks are followed here (the user opened the path deliberately) but the resolved path is
  what is shown. Keep the 1 MiB text cap; larger files return a "too large" stat so clients can show the info card.
- `GET /api/project/{id}/files/search?q=` — confirm it does fuzzy, ranked matching over tracked + untracked,
  non-ignored files and is fast on a big repo (≤ 50 ms warm on Prime); add a cached index invalidated by the existing
  file-change events if not.
- Recent files: Core keeps a per-host list of the last 50 opened paths (workspace-relative with project id, or
  absolute), `GET/POST /api/recent-files`, stored in `$NEXUS10_HOME`.
- Workspace files keep using the project routes; when an absolute path falls inside a known project/worktree, the
  stat response says so (`project_id`, relative path) so clients route it to the normal tab and sidebar.
- Docs: create `docs/files.md` (roots, trust rule, caps, routes) and index it in `docs/README.md`.

**Done when:** tests in `nexus-core` cover: trusted read/list/raw/write of a tmp absolute path, 403 for an untrusted
client, stale-save rejection, range request, in-project detection, search ranking; `uv run pytest` for the touched
tests green; doc added.

## Result (2026-12-23)

- Routes as planned, in `nexus-core/nexus/fs_api.py`; outside files are editable (user, 2026-12-23). Trust is a loopback
  peer with no forwarding headers and, when sent, a loopback same-origin `Origin`; anyone else gets 403 `local_only`.
- `stat` returns `project` (`project_id`, `directory`, `path`) for a file in a known project or worktree, without
  spawning Git. 02–04 should route on that.
- Name search was substring only; it is now fuzzy. Warm queries: under 1 ms on Prime, 43 ms at worst on 50,000 paths.
- No client records recent files yet: 02 must `POST /api/recent-files` when it opens one.
