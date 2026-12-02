import { expect, test } from "nsh/test";
import { Model } from "./src/core/reduce";

test("busy state follows running descendants, not an unrelated tree or a wire burst", () => {
  const model = new Model();
  model.generation = "log_t";
  let seq = 0;
  const event = (type: string, session_id: string, data: object = {}) => {
    const id = ++seq;
    model.applyEvent({ id, type, session_id, data, time: id, cursor: `log_t:${id}` });
  };
  const session = (id: string, parent_id: string | null, status: string, archived = false) => {
    event("session.created", id, { id, parent_id, status, archived });
  };
  session("root", null, "idle");
  session("child", "root", "idle");
  session("grandchild", "child", "idle");
  session("unrelated", null, "busy");
  for (let i = 0; i < 375; i++) session(`archived_${i}`, "unrelated", "idle", true);
  event("session.status", "grandchild", { status: "busy", turn_id: "turn" });
  for (let i = 0; i < 1000; i++) event("wire_event", "grandchild");
  expect(model.isBusy("root")).toBe(true);
  expect(model.isBusy("child")).toBe(true);
  event("session.status", "grandchild", { status: "idle" });
  expect(model.isBusy("root")).toBe(false);
  expect(model.isBusy("unrelated")).toBe(true);
});
