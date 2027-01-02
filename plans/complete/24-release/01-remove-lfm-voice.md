# 01 — Delete `lfm-voice/` and Core's `lfm` Manager mode

**Parallel with:** 00, and with 02/03/05 (no shared files). User request 2026-12-20: "delete lfm-voice folder".

## Current state

- `lfm-voice/` (Prime root): 97 tracked files, ~1.4 GB on disk (most of it ignored weights/eval output).
- Core depends on it for `manager.mode = "lfm"`:
  - `nexus-core/nexus/manager/lfm/supervisor.py:22` resolves `parents[4] / "lfm-voice"` and runs
    `uv run --project <dir> python -m lfm_voice serve` (line 74).
  - `nexus-core/nexus/manager/lfm/cli.py:24` runs `python -m lfm_voice download`.
  - `nexus-core/nexus/manager/lfm/{proxy,lifecycle}.py`; `nexus-core/nexus/config.py:335` (allowed modes include
    `"lfm"`), `:434` (legacy `lfm_warm`), `:499` (`mode in ("lfm", "pipeline")`).
  - `nexus-core/tests/test_manager_lfm_cli.py`; spikes `nexus-core/scripts/spikes/{tier1_e2e,stt_compare}.py`.
  - `.gitignore:23-24` (`/lfm-voice/evals/...`).
  - Docs/plans: `plans/complete/84-lfm-manager-voice.md`, `86`, `87`, `88`, `plans/complete/85-lfm-tier1-manager.md`,
    reports under `reports/` (historical; leave reports as they are).
- **Not** in scope: `nexus-voice`'s `examples/lfm_voice.rs` and its `[[example]] lfm_voice` (separate component; a Rust
  example, not this folder). Leave it.

## Do

1. Check first what `"pipeline"` mode shares with `lfm` (config line 499, `manager/lfm/lifecycle.py`). If pipeline
   mode needs code under `manager/lfm/`, keep that part (move or rename it only if it is otherwise unreachable) and
   report it. If removing `lfm` would change any other mode's behaviour, stop and report before editing.
2. Remove `lfm` from allowed `manager.mode` values; a config that still says `lfm` falls back to the default mode
   with a one-line warning (do not crash Core). Remove the supervisor/CLI/proxy code only used by `lfm`, the LFM CLI
   test, and the `nexus` CLI subcommand if any (`grep -rn lfm scripts/ nexus-core/nexus`).
3. Check the clients: `grep -rn '"lfm"\|lfm' nexus-tui/src nexus-rune/src interface/manifest.toml`. If a settings
   picker offers `lfm`, remove it in both clients (UI parity) and in the manifest.
4. `git rm -r lfm-voice`, then delete the remaining ignored files; drop the `.gitignore` lines.
5. Docs: update `docs/manager.md` (and any page listing Manager modes) and mark plan 84 as superseded (LFM mode
   removed 2026-12-20) in `plans/README.md`; add a porting-ledger row if old Nexus had it (it did not, so likely
   none).

## Done when

- `lfm-voice/` gone from disk and git; `grep -rn "lfm-voice\|lfm_voice" --exclude-dir=reports --exclude-dir=.git .`
  finds only nexus-voice's example and historical plans/complete.
- Core tests pass (`cd nexus-core && uv run pytest -q`), ruff clean; a config with `manager.mode = "lfm"` loads with a
  warning (add a test).
- Merged to `main`, pins bumped if clients changed.
