# 13 — Sub agents launched twice

**Status:** Fixed in Core on 2026-12-22 (user request); takes effect after a Core restart.

## What happened

An agent edited a file and launched four sub agents in one message. Eight ran: each task twice, in the same folders,
overwriting each other's files and doubling the model calls. The launching agent saw only one id per task.

## Cause

`nexus-core/nexus/loop.py` starts sibling `session` / `fork` calls together, then goes through the message's calls in
order and skipped only launches still in `pending`. When another tool came first, launches that finished while it ran
(`wait=false` returns at once) had already left `pending`, so the loop ran them again and replaced the first result.

## Fix

Skip a call that is in `pending` **or already in `done`**. Test:
`tests/test_loop.py::test_child_launches_that_finish_during_an_earlier_tool_run_once` (failed with each launch run
twice before the fix).

## Done when

- [x] Test fails before and passes after the fix.
- [x] `nexus check`: Core (3,406 passed), TUI, Rune and shared crates pass. Its only failure was the link check, because
      this file was not in git yet.
- [x] Core restarted by the user, and one live message with another tool call followed by launches starts exactly as many:
      2026-12-25, one message with two file edits and then three launches started exactly three.
