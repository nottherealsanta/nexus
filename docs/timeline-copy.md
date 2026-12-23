# Timeline clipboard formats

On desktop/web, a finished turn's footer offers **Copy**, the raw Markdown text of its last nonempty assistant message, and **Copy all**, the turn as Markdown. Running turns have no footer. These controls do not appear on the phone.

Both the footer's controls and a table's Copy are revealed by hover or keyboard focus, in the TUI, Rune and NSH alike (on a touch device NSH shows them, as there is no hover). They never drop for lack of room: when a footer's stats leave no space beside them, Copy and Copy all take a row of their own above the stats, and a table too wide to keep Copy beside its top edge gets a row of their own above it. In Rune, turn-footer Copy / Copy all and the user-message copy control are hover/focus-only and keyboard-focusable; Markdown table Copy is not yet implemented because `rune-kit` Markdown has no table-action hook.

Copy all starts at the user message that opened the turn and stops before the next such message. It includes textual user messages (including steers and notices) as `## User` sections, and assistant text as `## Assistant` sections, in message/part order. Reasoning and non-text attachments are not included. Each tool call appears at its position as:

````markdown
## Tool: read

### Arguments

```
{"path":"example.txt"}
```

### Output

```
example contents
```
````

Arguments are the raw recorded argument string. Output is the recorded text matched by call ID; a missing result is empty. Fences use at least three backticks, or one more than the longest run of backticks in their contents, so the contents cannot close the fence. Sections are separated by a blank line. Only loaded history can be copied.

A Markdown table's Copy button copies its header followed by its body as tab-separated values, one row per line. Cell text is plain, without inline Markdown markup or link destinations; literal tabs and line breaks within cells are replaced with spaces. Fenced code retains its separate source-copy action.

## Quoting selected timeline text (Rune only)

Selecting text in Rune's timeline shows a quote-glyph button over the selection; **⌘⇧.** (Ctrl+Shift+. outside macOS) or **Quote selection in composer** in the command palette (non-modal over a selection) performs the same action. It appends the text exactly as Copy would draw it to the end of that session's composer as a Markdown quote: each line prefixed with `> `, internal empty lines as `>`, normalised line endings, outer blank lines dropped, indentation kept and an existing `>` becoming `> >`. Existing draft text, images and collapsed pastes are untouched; one blank line separates blocks, the caret lands after the quote, one undo removes it, and nothing is sent. Selections outside the timeline (composer, editor, terminal, browser, dialogs, sidebars) show no button and the shortcut does nothing; a selection too large to collect shows a notice instead of quoting part of it. The TUI has no timeline quoting.
