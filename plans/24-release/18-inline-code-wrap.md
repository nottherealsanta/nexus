# 18 — Long inline code must wrap inside the column (Rune; check TUI)

**After:** 11 (rune on its latest build — the fix may be in, or belong in, rune-kit's Markdown). Parallel with wave B
otherwise. Small.

## User report (2026-12-20)

Screenshot of an agent reply in the Nexus app: a long inline code span with no spaces —
`src/{alerts,ask_ui,browser_comment,browser_comment_bar,browser_pane,commands,compose,composer_usage,diagram_view,…}`
— runs straight past the right edge of the text column (and off the window), instead of wrapping like the rest of
the paragraph. Everything else in the reply wraps correctly.

## Current code (read 2026-12-20)

- Assistant text is rendered by **rune-kit's** `Markdown` (upstream `anomalyco/rune`, feature `markdown`):
  `assistant_markdown_segment` in `nexus-rune/src/ui.rs:2282–2293` →
  `Markdown::new(body).style(prose(dark)).selectable(true).wrap_code(true).streaming(live)…`. `wrap_code(true)` is
  set; it evidently covers fenced code blocks, not unbreakable inline code runs. The same builder is used for context
  details (`ui.rs:3782`) and other Markdown views (`manager_ui.rs`, `starting_context.rs`, `entry_list.rs`, …).
- The text layout breaks only at spaces/punctuation it considers break opportunities; a run joined by commas and
  slashes without spaces has none, so it overflows.

## Do

1. After 11 lands, reproduce with a test/snap: an assistant message containing the exact string above (and a long
   URL, a long path without separators, a 200-char identifier) at 1440 px and at a narrow width (e.g. 700 px).
2. If latest rune-kit already offers it (e.g. an overflow-wrap / break-anywhere option for inline code or for text
   in general), turn it on in every Markdown builder Nexus uses. If not, the fix is in rune-kit: lines must break
   inside an inline code run (prefer after `,` `/` `.` `_` `-`, else anywhere) when the run is wider than the
   remaining line — CSS `overflow-wrap: anywhere` behaviour. As with plan step 10 (dropped), the route for an
   upstream change is the user's call: report the minimal patch and ask (upstream PR vs. pinned fork) before landing.
3. Selection/copy of the wrapped code must still copy the original text without inserted newlines.
4. TUI: check the same message; it should already hard-wrap. Confirm with a frame dump; fix only if it overflows.

## Done when

- Screenshots at both widths show the long code span wrapped inside the column; copying it yields the original
  single-line string; test added.
- `cargo test` green; merged/pinned (and the rune route agreed with the user if needed).

## Landed (2026-12-20)

- Latest rune-kit already has `Markdown::wrap_anywhere(bool)`, so no rune-kit change was needed (the user decided
  not to pursue an upstream patch). Turned it on in every Markdown builder in nexus-rune (assistant replies, phone
  replies, context detail dialog, btw, manager, entry list, editor preview).
- Tests: `timeline_smoke::long_inline_code_wraps_inside_the_column_at_both_widths` (1440 px and 700 px snapshots) and
  `copy_selection::one_long_inline_code_span_wraps_inside_the_column_and_copies_unbroken` (wrapped code copies the
  original single-line string). Copies of the before/after shots were kept under `/private/tmp/t18-shots`.
- TUI checked with a 120x36 frame dump of the same message: it already hard-wraps inside the column, no change.
- Landed in nexus-rune `a1eb9443b0eaaa63055c3ae34cb4511252ce10f7`.
