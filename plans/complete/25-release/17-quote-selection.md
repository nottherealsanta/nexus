# 17 — Quote selected timeline text into the composer (Rune only)

**Status:** Done 2026-12-23 (Rune). A reply that is still streaming keeps its selection; a selection scrolled away hides the
button and brings it back. Dragging over 40 replies stayed under 7 ms a frame at p99 in a debug build, no slower than
without the feature. Not checked by hand yet: the real macOS window, Safari and Chrome (for 09). **After:** nothing. **Before:** 09.
**Shares:** `interface/manifest.toml` with 02, 05–08, 14–16 (merge one at a time).

User request (2026-12-22): when text is selected in Rune's context timeline, an icon button appears at the top right of
the selection. Clicking it adds the text to the composer as a quote with `>`. It has a keyboard shortcut too.

New capability, so it is **Rune only** under the [client rule](README.md#client-rule-user-2026-12-22). The TUI does not
change.

## Today

- Timeline text in Rune is selectable (`nexus-rune/src/ui.rs`: user messages, replies through `assistant_markdown`,
  reasoning, tool output). `⌘C` copies it as drawn, without Markdown marks (`tests/copy_selection.rs`). Nothing else
  acts on a selection.
- `compose::append_draft` (`compose.rs:716`) already adds a block of text to the end of the draft; only the terminal's
  Attach uses it.
- The pinned Rune revision (`ef4ab7b`) has what this needs; no framework change is expected:

  | API | Use |
  | --- | --- |
  | `El::on_selection_change` | On the timeline scroller: hears start, change, clear and `dragging` |
  | `Cx::selection_rects` | One box per selected line, in window points, not clipped to the viewport |
  | `Tx::text_selection` | The selected text when the button or key fires, plus `truncated()` |
  | `El::keeps_text_selection` | Pressing the button keeps the selection and focus |
  | `Tx::clear_text_selection` | Clears the selection after quoting |

## Behaviour (decided; change here if the user disagrees)

### Button

- One small icon button: a quote glyph, no text. Tooltip `Quote in composer` with the shortcut; the accessible label is
  the same text. It uses existing theme tokens (raised fill, border, hover).
- It appears when the selection is finished (mouse released, double-click word, or `⌘A`), not while dragging.
- **Position:** just above the selection, its right edge aligned with the right end of the first visible selected line.
  If there is no room above, it goes below the last visible line. It stays inside the timeline and never covers
  selected text.
- It follows the selection on scroll, resize and streaming. It hides while the selection is fully out of view and
  returns with it.
- It goes away when the selection clears, the session changes, or a dialog or the palette opens.
- It is drawn as an overlay, so showing it never moves the timeline.

### What it covers

- Any selectable text **in the timeline**: user messages, replies, reasoning, tool output, code and notices.
- Not the composer, sidebars, inspector, editor, terminal, browser or dialogs. A selection there shows no button, and
  the shortcut does nothing.
- No button when the session has no usable composer.

### Quote format

- The text is what `⌘C` would copy. Every line gets `> `; an empty line inside the quote becomes `>`, so it stays one
  block.
- Line endings are normalised, and blank lines at the start and end are dropped. Indentation is kept, so code stays
  readable. A line that already starts with `>` becomes `> >`.
- A selection of only whitespace adds nothing.
- It is plain draft text: visible, editable, and sent exactly as shown. No chip, no hidden source reference.

Selecting two paragraphs with `Check this` already in the draft gives:

```text
Check this

> First paragraph.
>
> Second paragraph.

|
```

(`|` is the caret.)

### Where it goes

- At the **end** of the draft as its own block, with one blank line before it (none if the draft is empty) and one
  after. The caret lands after the quote and the composer takes focus, ready to type.
- The rest of the draft, its images and its collapsed pastes are untouched. Quoting again adds another block.
- One undo removes the quote.
- It goes to the composer of the session the text came from. With split groups, that group becomes active first.
- The selection then clears, so the button goes away. The timeline does not scroll.
- Quoting never sends. It works while a turn is running.

### Shortcut

- **`⌘⇧.`** (`Ctrl+Shift+.` outside macOS): the `>` key, so it is easy to remember. It is unused in the manifest today.
- It works wherever keyboard focus is, as long as timeline text is selected. With no selection it does nothing.
- Also in the command palette as **Quote selection in composer**, unavailable with `Select text in the timeline first.`
  Opening the palette must not lose the selection.

## Work

1. **Interface** (`interface/manifest.toml`):
   - Command `timeline.quote_selection`: `clients = "rune"` (the manifest's marker for Rune-only commands),
     `keys = { nsh = "cmd+shift+." }`, `key_context = "global"`, placement `palette`.
   - New `when` term `timeline.selection` in the vocabulary.
   - Add the alias `cmd+shift+>` if the browser reports the shifted character (as `ctrl+shift+~` had to be handled).
     Check `check_manifest.py` accepts `.` and `>` as keys.
2. **Quote text** (`nexus-rune/src/compose.rs`): a pure `quote_block(&str) -> Option<String>` and `append_quote`, which
   builds on `append_draft`. `append_draft` adds an extra newline when the draft already ends in one; make sure stacked
   quotes keep exactly one blank line between them without changing the terminal's Attach.
3. **Selection state and button** (new `nexus-rune/src/quote_selection.rs`): hook `on_selection_change` on the timeline
   scroller (`ui.rs`, `scroller`), keep only "has a finished timeline selection, and in which session", and draw the
   overlay from `selection_rects`. Put the placement maths in a pure function. Do not store the text or rebuild the
   timeline on each drag frame (`tx.live_only()` where nothing visible changed).
4. **Command** (`nexus-rune/src/commands.rs`): one handler for the button, key and palette. `palette_catalogue` hides
   `nsh`-only commands except a named few; add this one. Hold the selection while the palette is open, since focus moves
   to its search field.
5. **Docs:** `nexus-rune/README.md`; a short section in `docs/timeline-copy.md`; a Rune-only row in
   `docs/porting-ledger.md`.

**Files:** `interface/manifest.toml`; `nexus-rune/src/{quote_selection,ui,compose,commands}.rs`, a new
`nexus-rune/tests/quote_selection.rs`; the docs above. `nexus-tui` changes only if a new `when` term makes its manifest
parsing fail.

## Check early

- **Selections across messages.** Dragging from one message into another only works where they share a
  `selection_group`. This step quotes whatever can be selected today; widening selection is separate work.
- **Streaming.** Selecting text in a reply that is still being written: confirm the selection survives new text. If it
  does not, record it here and handle it separately.
- **Rows scrolled away.** `selection_rects` has no boxes for unmounted rows, so the button must cope with an empty list
  while a selection exists.
- **Truncated selection.** Rune caps collection at 10,000 unbuilt rows or 4 MiB. If `truncated()` is true, show a notice
  instead of quoting part of the text silently.
- **Web.** `⌘⇧.` must reach the app in Safari and Chrome on macOS, and `Ctrl+Shift+.` on Linux and Windows.

## Not in this step

The TUI; the phone and iOS (adding it there needs the user's approval, [05](../05-mobile-and-design.md#mobile-scope));
quoting from the editor, terminal or browser; keeping Markdown marks or a link back to the source message; other actions
beside the button.

## Done when

- [ ] Unit tests for `quote_block`: one line, several paragraphs, code indentation, existing `>`, CRLF, outer blank
      lines, whitespace only.
- [ ] Draft tests: empty draft, existing text, two quotes in a row, images and pastes kept, one undo removes the quote.
- [ ] Placement tests: room above, no room above, partly scrolled, fully out of view, narrow window.
- [ ] Headless test: selecting a reply shows the button; clicking it and pressing `⌘⇧.` give the same draft, focus the
      composer and clear the selection; nothing is sent.
- [ ] Headless test: a selection outside the timeline shows no button and the shortcut changes nothing.
- [ ] The button is absent during a drag, and dragging a selection in a long timeline is no slower than before.
- [ ] `⌘C` still copies as before.
- [ ] Rune screenshots, light and dark: a one-line selection, a multi-line one, one at the top edge, and the composer
      after quoting. Checked in the macOS window and on the web.
- [ ] `check_manifest.py`, Rune's tests and `nexus check` pass; the TUI looks and behaves as before.
