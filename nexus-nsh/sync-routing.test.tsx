// Event routing and frame coalescing: live-only fragments must not rebuild the settled UI, and a
// burst of changed() calls must bump once per frame while still running the reconcile side effects.
import { expect, test } from "nsh/test";
import { eventKind } from "./src/core/sync";
import { listRev, rev, syncHost } from "./src/store";

test("only the live-row fragment events skip the settled UI", () => {
  for (const type of ["text_delta", "reasoning_delta", "tool_args_delta", "tool_call_started", "part_done"]) {
    expect(eventKind(type)).toBe("live");
  }
  for (const type of ["session.status", "message.added", "turn.summary", "usage", "done", "permission.asked", "session.updated"]) {
    expect(eventKind(type)).toBe("settled");
  }
  expect(eventKind("wire_event")).toBe("wire");
  expect(eventKind("wire_response")).toBe("wire");
});

test("changed coalesces a burst into one rev bump", async () => {
  const before = rev();
  syncHost.changed();
  syncHost.changed();
  syncHost.changed();
  expect(rev()).toBe(before);
  await new Promise((resolve) => setTimeout(resolve, 40));
  expect(rev()).toBe(before + 1);
  syncHost.changed();
  await new Promise((resolve) => setTimeout(resolve, 40));
  expect(rev()).toBe(before + 2);
});

test("a background-session change updates the lists without repainting the open session", async () => {
  const beforeRev = rev();
  const beforeLists = listRev();
  syncHost.changed({ selected: false, lists: true });
  await new Promise((resolve) => setTimeout(resolve, 40));
  expect(rev()).toBe(beforeRev);
  expect(listRev()).toBe(beforeLists + 1);
});
