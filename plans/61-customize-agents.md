# 61. Customize a built-in agent from Settings

**Implemented 2026-12-03** (not yet seen by the user on a restarted Core). Built-in agents are never copied into `~/.nexus/agents` unless the user clicks
**Customize** on that agent in Settings → Agents (TUI and NSH desktop/web; mobile: none).

## 1. Why

A global file with a built-in's name shadows every later change to the built-in. Until 2026-12-03,
`nexus agents reinit` copied all four built-ins into the home, so prompt fixes in `builtin_agents/` silently stopped
applying (the orchestrator kept running a stale `orchestrate.md` copy that lacked the later edit-tools and Mermaid
lines). `reinit` now removes such copies instead (see landed.md, 12-03).

## 2. Decisions (user, 2026-12-03)

- On update, existing installs lose their global copies of built-ins (only the user's installs exist): Core removes
  them once at startup, backing them up to `<home>/backups/agents-<time>/`.
- An outdated customized copy is flagged in Settings only. No diff.
- Global only; no per-project customize.

## 3. Design

- [x] Core: manifest `<home>/agents/.overrides.json` records each customized agent with the built-in's sha256 at copy
  time. No manifest → one-time startup cleanup of built-in copies, then an empty manifest (fail-open).
- [x] Core: `POST /api/agent/{name}/customize` (copy + record hash; 404 / 409) and `POST /api/agent/{name}/reset`
  (move to backup); catalog fields `builtin`, `customized`, `outdated`, `custom_path`.
- [x] TUI and NSH: Settings → Agents section `Built-in agents`: status `built-in` / `customized · <path>` /
  `customized · built-in updated since your copy`, action `Customize` / `Reset to built-in`.
- Not in this step: opening the copy in the editor (the editor only opens project files).
