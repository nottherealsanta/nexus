# 21 — Better `/btw` side-question interface, short replies (Core + Rune + TUI)

**Status:** Done (2026-12-21). 21a `70542637`; 21b: the user picked candidate A "Focus" (full question on top, status
chip with spinner/elapsed and `N/10`, answer as main body with Copy answer, tool rows folded once finished, context
folds as timeline rows, quiet footer); nexus-rune `b123782`, nexus-tui `3b5d08d`, nexus-interface `8016692`
(`scenarios/btw-modal.json`). Candidates B "Structured card" and C "Timeline-native" stay on the `btw-candidates`
branches, not merged. (Added 2026-12-21 from the user's request: "better interface for /btw" and "instruction to keep
the reply short for btw".)

Two parts. They can land separately; 21a is small and can go first.

## 21a — Tell the model to keep the reply short (Core)

**Now:** `BTW_MARKER` in `nexus-core/nexus/runtime.py` (~203) says "be quick, answer fast and be very much to the
point". That is about speed, not length; side answers still come back as long, headed write-ups that do not fit the
modal.

**Change:** add an explicit length instruction to the marker, e.g. "Keep the reply short: answer in a few sentences
or a short list, no headings, no preamble, no recap of what you looked at. Give more detail only if the question asks
for it." Keep it fixed text ahead of the question (the marker is the side run's first user message, not the system
prompt, so the cached prefix is unchanged).

- Owns: `BTW_MARKER` in `runtime.py`, any Core test that asserts the marker text, `docs/agents.md` ("`/btw`: a
  user-started read-only fork", where it describes what the marker tells the model), `docs/api.md` ("Handoff, titles
  and `/btw`") if it describes the marker, a porting-ledger note on the existing `/btw` row.
- Done when: the marker carries the short-reply instruction; focused Core tests for btw pass
  (`cd nexus-core && uv run pytest -q -k btw`); docs match.

## 21b — Better modal (Rune + TUI, phone included)

**Now (Rune `nexus-rune/src/btw.rs` `Btw::parts` / `dialog`, ~168–340; TUI `nexus-tui/src/btw.rs` and its
`render.rs` modal):** a 720 px dialog titled `Side question · <question>` whose body is one Markdown blob:

- an `Inherited context · N messages · [i] expand` line that expands to the raw inherited prefix as a JSON code
  block;
- `Read-only side question · N/10 tool calls · Running…/Finished`, then the tool lines, then the answer, all in the
  same prose block, so status, tool progress and the answer look alike;
- a `Context · [c] expand` line that expands to a transcript with `**role**` headers and JSON parts;
- `Not added to the session's context.` and a footer repeating the message count.

Problems to fix: the answer is not the visual focus; status is plain text (no spinner, no elapsed time); tool
progress is unstyled; the inherited prefix and context are dumped as JSON instead of reusing the timeline's own row
rendering; the question is truncated in the title; no copy of the answer; the message count is shown twice.

**Approach:** the agent first draws 2–3 candidate layouts (Rune `--snap` and TUI screenshots from a seeded mock
scenario: running with tools, finished with a short answer, finished with a long answer, error) and the **user picks**
before the build. Directions to cover in the candidates:

- question shown in full at the top, the answer as the main body in prose; status as a small header chip with a
  spinner and elapsed time while running, `N/10` calls beside it;
- tool calls as compact, muted one-line rows (like collapsed tool rows in the timeline), folded once the answer
  arrives;
- inherited context and full context as folds that reuse timeline row rendering rather than JSON;
- a Copy-answer action; Esc close/cancel as today; "Not added to the session's context" as a quiet footer hint;
- fits short answers without a large empty dialog (21a makes most answers short).

Keep the behaviour Core and the API define (`docs/api.md` "Handoff, titles and `/btw`"): hidden fork, request-id
matching, polled checkpoints, cancel on close, nothing entering the parent timeline. No new Core endpoints unless the
chosen design needs one — report that first.

- Owns: `nexus-rune/src/btw.rs` (and the phone modal path in `phone_ui.rs` only for btw), `nexus-tui/src/btw.rs`
  and the btw modal in `nexus-tui/src/render.rs`, a btw mock scenario in `interface/scenarios/` if needed, the
  manifest `session.btw` row if wording or keys change, the `/btw` paragraph in `docs/api.md`.
- Must not touch: other dialogs, the composer, timeline rendering itself (reuse it, do not change it).
- Done when: the user-picked design is in both clients and on phone; paired Rune/TUI screenshots of the four states;
  both clients' btw tests pass; `interface/check_manifest.py` clean; pins bumped.

Rules from the [README](README.md#rules-for-every-step) apply (TUI and Rune together, components first, screenshot
skills, scratch `NEXUS10_HOME`).
