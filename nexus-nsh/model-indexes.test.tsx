// The Model's derived indexes: one build per version, O(1)/O(tree) row helpers, and the same
// counts the free rail functions produce.
import { expect, test } from "nsh/test";
import { Model } from "./src/core/reduce";
import { projectCounts as freeCounts } from "./src/project-rail";

function fixture() {
  const model = new Model();
  model.generation = "log_t";
  let seq = 0;
  const event = (type: string, session_id: string | undefined, data: object = {}) => {
    const id = ++seq;
    model.applyEvent({ id, type, session_id: session_id ?? null, data, time: id, cursor: `log_t:${id}` });
  };
  const session = (id: string, project = "p1", parent: string | null = null, call: string | null = null, status = "idle") =>
    event("session.created", id, { id, project_id: project, parent_id: parent, parent_call_id: call, status, title: id });
  return { model, event, session };
}

test("children, tree, rootOf and childForCall come from the index", () => {
  const { model, session } = fixture();
  session("root");
  session("child", "p1", "root");
  session("grandchild", "p1", "child", "call_1");
  for (let i = 0; i < 600; i++) session(`other_${i}`, "p2");
  expect(model.childCount("root")).toBe(1);
  expect(model.childCount("child")).toBe(1);
  expect(model.tree("root")).toEqual(["root", "child", "grandchild"]);
  expect(model.rootOf("grandchild")).toBe("root");
  expect(model.childForCall("child", "call_1")?.id).toBe("grandchild");
  expect(model.childForCall("root", "call_1")).toBeUndefined();
  expect(model.childCount("other_0")).toBe(0);
});

test("isBusy and attention follow descendants, and a new event invalidates the index", () => {
  const { model, event, session } = fixture();
  session("root");
  session("child", "p1", "root");
  session("grandchild", "p1", "child");
  event("session.status", "grandchild", { status: "busy", turn_id: "t1" });
  expect(model.isBusy("root")).toBe(true);
  expect(model.isBusy("child")).toBe(true);
  expect(model.isBusy("grandchild")).toBe(true);
  event("session.status", "grandchild", { status: "idle" });
  expect(model.isBusy("root")).toBe(false);
  event("permission.asked", "grandchild", { id: "per_1", session_id: "grandchild", call_id: "c1" });
  expect(model.attention("root")).toBe(true);
  expect(model.attention("child")).toBe(true);
  expect(model.attention("grandchild")).toBe(true);
  event("permission.replied", "grandchild", { id: "per_1", outcome: "allowed" });
  expect(model.attention("root")).toBe(false);
});

test("a direct edit plus markChanged invalidates the index", () => {
  const { model, session } = fixture();
  session("root");
  expect(model.childCount("root")).toBe(0);
  model.sessions.set("direct", { id: "direct", project_id: "p1", parent_id: "root", title: "direct" } as any);
  expect(model.childCount("root")).toBe(0);
  model.markChanged();
  expect(model.childCount("root")).toBe(1);
});

test("project counts and activity match the free rail functions and are cached per version", () => {
  const { model, event, session } = fixture();
  session("root", "p1", null, null, "busy");
  session("child", "p1", "root");
  session("idle", "p1");
  session("elsewhere", "p2");
  event("permission.asked", "child", { id: "per_1", session_id: "child", call_id: "c1" });
  event("message.added", "idle", { id: "m1", session_id: "idle", seq: 1, role: "assistant", parts: [], created: 2 });
  model.unreadSessions.add("idle");
  model.markChanged();
  const now = 1_000_000;
  const expected = freeCounts("p1", model.sessions.values(), model.approvals.values(), model.questions.values(), model.running, model.unreadSessions, model.failedSessions);
  expect(model.projectCounts("p1")).toEqual(expected);
  expect(model.projectCounts("missing")).toEqual([0, 0, 0, 0]);
  expect(model.projectActivity("p1", now).running).toBe(1);
  const recent = model.sessionsRecent();
  expect(model.sessionsRecent()).toBe(recent);
  event("session.status", "idle", { status: "idle" });
  expect(model.sessionsRecent()).not.toBe(recent);
});

test("sessionsRecent sorts by update and byUser by last user message", () => {
  const { model, event, session } = fixture();
  session("a");
  session("b");
  model.sessions.get("a")!.updated = 10;
  model.sessions.get("b")!.updated = 20;
  model.sessions.get("a")!.last_user_message_at = 30;
  model.markChanged();
  expect(model.sessionsRecent().map((s) => s.id)).toEqual(["b", "a"]);
  expect(model.sessionsByUserMessage().map((s) => s.id)).toEqual(["a", "b"]);
  event("message.added", "b", { id: "m1", session_id: "b", seq: 1, role: "user", parts: [], created: 40 });
  expect(model.sessionsByUserMessage().map((s) => s.id)).toEqual(["b", "a"]);
});
