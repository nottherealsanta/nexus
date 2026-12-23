# 15 — ripgrep in Settings > Tools

**Status:** Implemented 2026-12-23 (user approved 2026-12-23); full `nexus check` runs at landing. **After:** nothing; land before
[16](16-lsp-kernel.md) (shared Settings and lookup code).

User request (2026-12-22): `grep` should use ripgrep when the user's system has it; Settings > Tools should say Nexus
prefers it and show how to install it (`brew install ripgrep`).

## Today

- `tools/grep.py` checks `shutil.which("rg")` on every call and uses it when found; otherwise a Python scan runs. Both
  have a 20 s limit. Regex syntax differs (Rust regex or Python `re`), and only ripgrep reads `.ignore`/`.rgignore`.
- `install.sh`, `nexus doctor` and Core's startup log mention a missing `rg`. Settings does not.
- Core inherits the `PATH` of whatever started it, so an installed `rg` can be missed.
- Plan 74 measured the Python scan at 3.1 s p99 and 17.1 s at worst.

## Decisions

- **Status row and action, no on/off switch.** ripgrep is always preferred when found.
- **Copy the install command; Nexus does not run it.** No Settings row runs a package manager today.
- **Core detects it**, because Core runs `rg`. The clients never look on their own machine.
- **Not on phones:** Tools is not in the mobile Settings list, and that stays.

## Work

1. **Core: one executable lookup** (new `nexus/executables.py`): `PATH`, then `$HOMEBREW_PREFIX/bin`,
   `/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin`, `~/.cargo/bin`. It returns the absolute path, and a separate
   call runs `--version` with a short timeout. `grep.py`, `doctor.py` and the startup warning use it; `grep` runs the
   returned path. Do not change Core's own `PATH`.
2. **Core: status.** Add ripgrep to the existing `GET /api/services` answer: found, path, version, and an install
   command chosen from the package manager found on Core's machine (`brew`, `apt`, `dnf`, `pacman`, else `cargo`).
   Keep the version probe off the event loop, and cache it by path and modification time.
3. **Manifest, TUI and Rune:** a status row and a copy action in Tools.

   | State | Row text |
   | --- | --- |
   | Found | `ripgrep 16.0.0 · /opt/homebrew/bin/rg` |
   | Missing | `Not installed · using the slower built-in search` |
   | Help text | `Nexus uses ripgrep for file searches when it is installed.` |
   | Action, only when missing | `Copy install command` → `brew install ripgrep` |

   The row refreshes when Settings opens, so an install shows up without restarting Core.
4. **Docs:** `docs/tools.md` (which search runs, and the differences) and `docs/config.md`.

**Files:** `nexus-core/nexus/{executables,doctor,daemon,server}.py`, `tools/grep.py`; `interface/manifest.toml`;
`nexus-tui/src/{actions,app,render}.rs`; `nexus-rune/src/settings.rs`.

## Done when

- [x] Tests: `rg` on `PATH`; only in a fallback folder; missing; present but failing `--version`.
- [x] `grep` uses `rg` when Core starts with a minimal `PATH` and Homebrew's copy exists.
- [x] Installing `rg` while Core runs changes both the next `grep` and the row, without a restart.
- [x] Paired TUI and Rune screenshots of both states; the copied command is correct.
- [ ] `nexus check` passes.
