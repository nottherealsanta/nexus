# Draft: NSH session reload after Core restart

**Status:** Draft, not scheduled or implemented. Based on `aea75362` on `release/0.18-prep`; adapt to current `main` rather than merging the old branch wholesale.

## Problem

`nexus-nsh/src/store.ts` stores the response to `/api/session/{id}/input` as received. If an older or broken Core, or a test mock, returns a response without an `inputs` array, composer readers can throw during a state update. The old branch reports that this interrupted the Core-restart path before the open session's history reloaded, leaving the timeline at “Loading session…”. Reproduce against current `main` before assuming the same failure path still exists.

## Proposed change

- Normalize the response in `loadInputs`: use an empty array when `inputs` is missing or not an array, and a boolean for `held`. Preserve the existing sequence check so stale responses cannot overwrite newer ones.
- Check the current API contract and restart flow; avoid hiding actual request failures or changing how valid pending inputs are handled.
- Add focused tests for missing, null and valid inputs, stale responses, and reloading the open session after a Core restart with a malformed response. Run the relevant NSH web tests.
- Update the matching documentation if the observable behavior or API expectations change. Check whether the TUI has an equivalent failure path; preserve client parity where applicable.
