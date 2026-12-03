// The phone's compact Chrome approval card (plan 62.3): Core's title and reason, without a parameter table.
// Run without `--target` so the app runs in the phone idiom (390x844, platform "ios").
import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";

const session = { id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Flights", model: "", permission: "ask", created: 1, updated: 2, effort: null, agent: "build", parent_id: null, archived: 0, revision: 1, disabled_tools: "[]", status: "idle" };
const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const approval = {
  id: "per_1", session_id: "ses_1", tool: "browser_exec", call_id: "call_1",
  args: { reason: "find the cheapest flight", browser: "chrome", code: "open united.com" },
  title: "Use your Chrome", reason: "find the cheapest flight", browser: "chrome", grant: "browser:chrome",
};
const network = {
  "GET */__nexus/host": { body: { host: "test", canStart: false } },
  "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1 } },
  "GET */api/config": { body: { revision: "t", values: { defaults: { model: "", effort: "", agent: "", permission: "allow" }, tools: { disabled: [] }, ui: { detail: "medium", reduced_motion: false } }, defaults: {}, schema: {}, errors: [] } },
  "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [project], sessions: [session], running: [], approvals: [approval], questions: [], selected: null } },
  "GET */api/event*": { body: 'event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n', headers: { "content-type": "text/event-stream" } },
  "GET */api/provider": { body: [] },
  "GET */api/model/last*": { body: { model: "scripted/m" } },
  "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
  "GET */api/agent*": { body: { agents: [], problems: [] } },
  "GET */api/skill*": { body: { skills: [], problems: [] } },
  "GET */api/mcp*": { body: { servers: [] } },
  "GET */api/session/ses_1/message*": { body: [] },
  "GET */api/session/ses_1/snapshot": { body: null },
  "GET */api/session/ses_1/context*": { body: { used: 0, window: null, exact: false } },
  "GET */api/session/ses_1/turn*": { body: { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } } },
  "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
  "GET */api/session/ses_1/input": { body: { held: false, inputs: [] } },
  "GET */api/session/ses_1/browser": { status: 404, body: { error: "not found" } },
  "GET */api/session/*": { body: session },
} as Record<string, any>;

describe("plan 62.3 phone browser approval", () => {
  test("the compact card shows Core's title and reason, without the parameter table", async () => {
    const app = await open("./App.tsx", { network, width: 390, height: 844, platform: "ios", storage: { "nexus.core": "http://nexus.invalid:4747" } });
    await app.waitFor("id:splash", { state: "gone" });
    await app.press("id:session-ses_1");
    await app.waitFor("id:waiting-card");
    await app.waitFor("text:Use your Chrome");
    expect(app.texts().some((t) => t.includes("find the cheapest flight"))).toBe(true);
    expect(app.shows("id:waiting-table")).toBe(false);
    expect(app.shows("id:phone-approval")).toBe(true);
  });
});
