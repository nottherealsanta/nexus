# Share `code` data between root and sub agents

Status 2027-01-02: **complete** (steps 1–5), not released; decisions taken by the user on 2026-12-10. This was split
from [plan 72](72-code-tool-usage.md), which covers the fixes found by reviewing past sessions. It is built in the
Rust Core: `nexus-core/crates/nx-tools/src/kernels.rs`, `nexus-core/sidecar/nexus_sidecar/kernel.py` (Monty kernels,
`pydantic-monty==1.1.0`) and the child launch in `nexus-core/crates/nx-runtime/src/children.rs`. File names of the old
Python Core below are from before the port.

## Problem

Every session has its own private default kernel, keyed by its own ID (`runtime.py:3356` passes
`root=session.id, caller=session.id`). The only way to share data is to hand a child the parent's `kernel_id`. That
has three costs:

- The sessions' cells run one at a time (`kernel.lock`), so parallel children block each other.
- Names collide without any error.
- The shared kernel helps only with data; the parent model still knows a value only once it prints it.

## Design

- **Copy the parent's variables at launch** (user, 2026-12-10: copied at launch, not at the child's first cell).
  - When a sub agent is launched, Core copies the launching parent's kernel snapshot (`worker.dump()`, or the stored
    `kernel.snapshot` if the kernel is idle).
  - The child's default kernel is created lazily on its first cell. It loads that copy with `worker.load_session`.
  - The child sees the parent's variables, runs in parallel, and cannot change the parent's.
  - If the parent has no kernel yet, the child starts empty.
  - Forks get the same copy. That is allowed because it is a copy, not a borrow.
- **A store for the session tree.** Core holds one in-memory key-value store per root session, shared by the root and
  all of its descendants.
  - Every kernel gets two built-ins from creation: `share(name, value)` and `shared(name)`. They are kernel
    built-ins, not tools, so the request prefix stays the same.
  - Values are plain data (str, int, float, bool, None, list, dict) and are copied when written.
  - Each entry records which session wrote it and when; a later write replaces the value.
  - The cap is **16 MB per tree** (user, 2026-12-10). A write that would exceed it fails with a clear error naming
    the current size.
  - `shared()` with no argument lists the entries: name, type and size, and writer.
  - Reading a missing name raises an error that lists the names that do exist.
- **Published names in the report.** When a child finishes, Core appends one line to its report, e.g.
  `shared: call_sites (list, 42 items)`. The parent knows what exists without printing it. The parent model still only
  knows a value once it prints it.
- **Lifetime: in memory only, while the tree is live** (user, 2026-12-10).
  - After a Core restart, `shared(name)` raises a clear "lost in a Core restart" error, and the child's text report is
    the fallback.
  - The store is dropped when the root session is deleted or archived.
  - Revisit durable storage with [plan 89 §6](../89-token-efficiency.md) (sub agents surviving a handoff).
- **Inspector.** The inspector lists the tree's store (names, writer, size, preview) so users can see it.
- **Explicit `kernel_id` sharing stays** as an advanced option (user, 2026-12-10). The `code` description mentions it in
  one sentence after `share` and `shared`.

### Settled for the Rust Core (2027-01-02)

- The store lives in the sidecar next to the kernels, keyed by the root session of the **calling** session. `share` and
  `shared` are ordinary calls without `await` (probed with `pydantic-monty` 1.1.0) and are not tool calls.
- A parent that is busy in a cell gives the child its state from before that cell; a launch never waits for it.
- A copy that the child never uses is not listed as a kernel and takes no worker.
- When a root session hands off, its store moves to the successor. Carried sub agents find it through `carried_to`; their
  `parent_id` is not changed. If that successor is deleted, they can still run code, without the shared values.
- Copies stay in the sidecar by reference: at most 256 unused ones and 256 MB of distinct bytes, oldest dropped first.
  Copying a heap of about 40 MB at launch takes 0.2 ms.
- `GET /api/session/{id}/shared` lists the store for the inspector. The view is a new capability, so Rune only
  ([client rule](../25-release/README.md#client-rule-user-2026-12-22)).

### Not verified

- Use by a real model: whether agents choose `share` and the launch copy by themselves, and what that saves. Measure with
  `scripts/code-usage-report` after a week of use.
- `nexus check` in one pass: two tests of the old Python Core hit its event-loop timer on a busy machine and passed when
  rerun; every other stage passed.

## Steps

1. Store and built-ins in `kernels.py`: a per-root store, `share`/`shared`, copy on write, the 16 MB cap, listing, and
   the restart error.
2. Snapshot copy at launch: the child launch path in `runtime.py` passes the parent's snapshot to the child's kernel
   entry, which loads it on the first cell.
3. Report line for published names, appended by Core when a child finishes.
4. Inspector view of the store.
5. Description and docs: `tools/code.py` (written together with plan 72's item 5), `docs/tools.md` and
   `docs/agents.md`.

## Tests (`nexus-core/tests/test_kernels.py`, plus a runtime launch test)

- A child sees the parent's variables, and its writes do not reach the parent.
- Parallel children share data without blocking each other.
- Copy semantics on write and read.
- The 16 MB cap.
- `shared()` listing.
- The "lost in a Core restart" error.
- The report line.
- A fork gets a copy.

Gate: `nexus check`.

## Overlap with plan 72

Plan 72's items 1–4 also change `kernels.py`. Sequence the two plans, or give one builder ownership of `kernels.py`
for both. Plan 72's description rewrite (item 5) should land after this plan, so the description covers `share` and
`shared`.
