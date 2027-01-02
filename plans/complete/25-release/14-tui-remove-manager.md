# 14 — Remove the Manager assistant from the TUI

**Status:** Done (2026-12-23), merged with [22](22-core-stalls-tui-cpu.md). Not tried: dictation with a real microphone, and a live Rune call beside the TUI (remote events are covered by tests). **Depends on:** none. **Blocks:** 09.

User decision (2026-12-22): remove the Manager assistant from the TUI completely, including the wave, voice calls and
cards. It stays in Settings.

This is a **client-specific difference** from Rune, approved by the user: add a row to
[docs/porting-ledger.md](../../../docs/porting-ledger.md) when it lands. Rune keeps the Manager unchanged.

## Remove from the TUI

- The header Manager control, its right-click / key menu and the dot-matrix wave (user, assistant-voice and
  Manager-working layers; `nexus-tui/src/indicator.rs`).
- Voice calls: start/stop, mute, live audio, barge-in, and wake word (it only starts calls).
- Manager cards: the card modal and **Reopen last card**.
- `/manager` commands and the Manager keys and palette entries.
- Code, tests and README text that only these use.

## Keep

- **Settings → Manager**, including Memory, Soul and the voice choice and test (they configure what Rune uses).
- Dictation (speech to text).
- `via Manager` labels and the Manager's messages in session timelines (one timeline rule).
- Core and Rune behaviour.

## Assumed (change here if the user disagrees)

- **Open Manager session** and **View all sessions** go too, as they live in the header menu.
- A wake word setting that would only affect the TUI is hidden there.

## Also touch

`interface/manifest.toml` (mark Manager commands and the wake word rows `clients = "rune"`, a new value: Rune hides
`"nsh"` commands from its palette, so that value would remove them there too; `check_manifest.py` must pass), the `manager-*` scenarios
the TUI uses, `docs/manager.md`, `interface/design-language.md` (says both clients draw the same wave) and
`AGENTS.md`, where the Manager dropdown text assumes both clients. Land the TUI and interface commits, then bump the
pins.

## Done when

- [x] The TUI shows no Manager control, wave, call or card, including while Rune holds a call.
- [x] Settings → Manager still loads and saves in the TUI; dictation still works.
- [x] TUI tests, `check_manifest.py` and `nexus check` pass.
- [x] TUI screenshots of the header and Settings → Manager.
