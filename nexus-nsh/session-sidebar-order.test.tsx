// The shared sidebar-order scenario (`interface/scenarios/session-sidebar-order.json`), also run by
// the TUI: user messages move a row, agent replies and metadata do not, and creation is the fallback.
import { describe, expect, test } from "nsh/test";
import scenario from "../interface/scenarios/session-sidebar-order.json";
import { Model } from "./src/core/reduce";

const project = { id: "prj_sidebar", path: "/work/sidebar", name: "Sidebar", created: 1, updated: 1, revision: 1 };

describe("session sidebar order", () => {
  test("orders by latest user message, creation fallback, and keeps metadata from moving rows", () => {
    const model = new Model();
    model.applySnapshot({
      watermark: { generation: "log_sidebar", head: 0, floor: 0, head_cursor: "log_sidebar:0" },
      projects: [project],
      sessions: scenario.sessions as any,
      running: [], approvals: [], questions: [], selected: null,
    });
    const order = () => model.sessionsByUserMessage().filter((s) => !s.parent_id).map((s) => s.id);
    expect(order()).toEqual(scenario.initial_order);
    for (const step of scenario.steps) {
      expect(model.applyEvent({ ...step.event, data: step.event.data } as any)).toBe("applied");
      expect(order()).toEqual(step.order);
    }
  });

  test("equal recency falls back to the session id", () => {
    const model = new Model();
    const session = (id: string, created: number) => ({
      id, project_id: project.id, directory: "/work/sidebar", title: id, agent: "build",
      parent_id: null, revision: 1, created, updated: created, last_user_message_at: null,
    });
    model.applySnapshot({
      watermark: { generation: "log_sidebar", head: 0, floor: 0, head_cursor: "log_sidebar:0" },
      projects: [project], sessions: [session("ses_b", 5), session("ses_c", 9), session("ses_a", 5)] as any,
      running: [], approvals: [], questions: [], selected: null,
    });
    expect(model.sessionsByUserMessage().map((s) => s.id)).toEqual(["ses_c", "ses_a", "ses_b"]);
  });
});
