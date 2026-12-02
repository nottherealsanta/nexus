# 60. Edit by line range, so models stop scripting edits

**Approved 2026-12-02.** 60.1 (wording) landed. 60.2 approved by the user: line-range edits under a read version, the
UI diff computed by Core and shown to the user but not sent to the model ("the diff is a view of the tool call that
happened"), no block-by-opener form for now.

## 1. Why

Claude models often change files from `bash` instead of `edit`/`patch`: `python3 - <<EOF s=open(p).read();
s.replace(...)`, `sed -i`, `cat >> f <<EOF`, and above all slicing between two `s.index("marker")` anchors to replace a
whole block without restating its old text. Measured in `~/.nexus/nexus.db` (tool calls since 2026-11-25, `build`
agent; the shell count is a text heuristic that also catches some read-only scripts):

| Models | `edit`/`patch`/`write` | shell edits |
| --- | --- | --- |
| Claude (`claude/`, `claude-direct/`, `copilot/claude-*`) | 489 | 568 |
| everything else | 3,001 | 1,337 |

`edit` is not failing for Claude (3 errors in 389 calls) and its schema is close to Claude Code's Edit. Causes:

1. The rule was uneven: firm in `build.md`, weak in the `bash` description (no mention of heredocs or scripts), absent
   from `orchestrate.md` and `quick.md`.
2. `edit` and `patch` both need the old text. Replacing a 60-line block means restating 60 lines; the `s.index` script
   avoids that, so Claude takes it.

Reference harnesses (shallow clones in `references/`, gitignored): **omp** (`can1357/oh-my-pi`) is the only one that
attacks cause 2. Its default `hashline` mode has `read` print `[path#TAG]` (a 4-hex snapshot tag) and numbered lines,
and edits address original line numbers or a syntax block under that tag; a stale tag is rejected with re-read
instructions (`crates/edit/prompts/hashline.md`, `crates/edit/src/modes/hashline/mismatch.rs`). Its system prompt says
"Content-addressed file edits: MUST use edit; NEVER sed/perl/python for them", allowing scripts only for mechanical bulk
or encoding transforms. **opencode** gives Claude exact-replace `edit` + `write` and GPT-5+ `patch`, with soft wording.
**codex** relies on `apply_patch` wording and only intercepts `apply_patch` typed into the shell. **t3code** wraps
other agents. None of them blocks shell writes in general.

## 2. 60.1 Wording (implemented 2026-12-02, not yet committed)

- `nexus-core/nexus/tools/bash.py`: "Never change a file from the shell (`sed -i`, redirects, heredocs, python scripts
  that rewrite it); use `edit`, `patch` or `write`. A script is acceptable only for a mechanical change across many
  files or an encoding transform those tools cannot express."
- `build.md`, `quick.md`, `orchestrate.md`: the same rule as "File edits MUST use the dedicated editing tools; NEVER
  …", without naming tools (`test_builtin_bodies_do_not_describe_tools`).
- Applies to new sessions only (definitions and frozen prompts are not rewritten).

## 3. 60.2 Design: line-range edits under a file version

**Version.** `read` adds one first line, `[version a3f9c2]`, the first 6 hex digits of SHA-256 over the whole file's
bytes (also on partial reads). It is computed, not stored: no session state, so it survives daemon restarts, resume and
compaction, and an unchanged file always has the same version. Today `read` records nothing (`docs/tools.md` "There is no
read-before-edit guard"); that stays true.

**Edit schema.** A third form of `edit`, beside `old_string`/`new_string` and `edits`:

```json
{"path": "a.py", "version": "a3f9c2",
 "lines": [{"start": 120, "end": 180, "text": "…new block…"},
           {"start": 300, "end": 299, "text": "inserted before line 300\n"}]}
```

- 1-based inclusive line numbers **as of that version** (as the model read them); ranges must not overlap and are applied
  bottom-up, atomically, like `edits`. `end = start - 1` inserts before `start`; `text: ""` deletes.
- Under the file lock the tool hashes the current file. On mismatch it rejects with: "a.py changed since version a3f9c2
  (now 7be014); here are lines 115–185 as they are now:" plus the numbered lines and the new version, so a retry needs no
  separate `read`.
- A range that includes a line longer than `read`'s 2,000-character clip is rejected (the model never saw it whole);
  use `old_string` for those.
- Success result (all the model gets): `edited a.py (lines 120–180 → 14 lines; version now 7be014)`, so chained edits
  can use the new version without re-reading. Core also records the exact unified diff of the changed lines with the
  call, for the clients and the inspector only, never in the model's context (§5 Q2).

**Clients.** Both draw edit diffs from the call arguments today (`old_string`/`new_string`; TUI `timeline.rs:4017–4088`,
`render.rs:5414–5467`; NSH `timeline.tsx:537–553, 594–614, 723–795`, `composer.tsx:1316–1335`). For the new form:
the approval card shows "replace lines 120–180 of a.py" and the new text as `+` lines; the finished row shows the diff
from the result. TUI and NSH change together (`.agents/skills/nexus-ui-parity`), with paired screenshots.

**Wire schemas.** The extra `anyOf` branch is folded wire-only by `normalize_tool_schema` (Claude) and
`flatten_root_combinators` (Chat Completions); add tests for both. The `edit` description gains one sentence: "After a
`read`, replace whole line ranges with `version` + `lines` instead of restating old text."

**Prefix rule.** The new schema applies to new sessions. `run` keeps accepting the existing forms, so stored definitions
in older sessions stay valid. `read`'s new first line changes results, not definitions.

## 4. Steps

- [x] 60.1 Wording in `bash` and the three agent prompts.
- [x] 60.2a (2026-12-02; diff travels as `ToolResult.diff`, column `turn_tool.diff`) Core: `read` version line; `edit` `version`/`lines` form; stale rejection with current lines; tests in
  `tests/test_tools.py`; wire-schema tests for Claude and Chat Completions; `docs/tools.md` (read format, file
  mutations, edit).
- [x] 60.2b (2026-12-02) Clients: TUI and NSH render the new form (approval card and finished row); NSH tests; paired screenshots in
  `reports/60-edit-line-ranges/`. Shared scenario `interface/scenarios/edit-line-ranges.json`; the finished row and its +N −M
  use `result.diff` when present.
- [ ] 60.2c Live check: a Claude session (Sonnet) replacing a large block uses `lines`; a GPT and a Copilot Gemini
  session still edit normally.
- [ ] 60.3 After a week, re-run the measurement in §1 and record the ratio here. If Claude still scripts block
  replacements, consider omp's block-by-opener form ("replace the block starting at line N").

## 5. Open questions for the user

1. **Read header.** Decided (user, 2026-12-02): yes, every text `read` gains the `[version …]` first line, for all models.
2. **Result diff.** User (2026-12-02): the diff is computed by Core, so it should not cost model tokens. Proposed: Core
   stores the exact diff with the call for the clients only, and the model's result is the one-line summary (option B,
   a narrow exception to the one-timeline rule, justified because the version check proves the removed lines are what
   the model's read was based on). **Decided (user, 2026-12-02): B.** The diff is a view of the tool call that happened;
   the model gets the one-line summary. Original question: For the UI diff to be honest (one timeline: the UI shows only what the model has), the result must
   contain the removed lines. Full diff (exact, costs input tokens equal to the old block), or a clipped diff (first and
   last 3 removed lines plus "… N lines removed", which the UI shows the same way)?
3. **Block-by-opener** form now, or only if 60.3 shows it is needed? **Decided (user, 2026-12-02): later**, only if 60.3
   shows it is needed.
