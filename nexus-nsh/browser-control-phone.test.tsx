// Plan 62.6 on the phone: the hand-back card hides Always allow and says Hand back / Keep control.
import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";

const session = { id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Flights", model: "", permission: "ask", created: 1, updated: 2, effort: null, agent: "build", parent_id: null, archived: 0, revision: 1, disabled_tools: "[]", status: "idle" };
const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const connected = `event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n`;
const card = {
  id: "per_control", session_id: "ses_1", tool: "browser_exec", call_id: "call_control",
  args: { browser: "nexus", reason: "Build wants to continue in Flights" },
  title: "Hand the browser back?", reason: "Build wants to continue in Flights",
  browser: "nexus", grant: "browser:control", grantable: false,
  control: { target: "tab_1", tab: "Flights" },
};

function network(extra: Record<string, unknown> = {}) {
  return {
    "GET */__nexus/host": { body: { host: "test", canStart: false } },
    "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1 } },
    "GET */api/config": { body: { revision: "t", values: { defaults: { model: "", effort: "", agent: "", permission: "ask" }, tools: { disabled: [] }, ui: { detail: "medium", reduced_motion: true } }, defaults: {}, schema: {}, errors: [] } },
    "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [project], sessions: [session], running: [], approvals: [card], questions: [], selected: null } },
    "GET */api/event*": { body: connected, headers: { "content-type": "text/event-stream" } },
    "GET */api/provider": { body: [] },
    "GET */api/model/last*": { body: { model: "scripted/m" } },
    "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
    "GET */api/agent*": { body: { agents: [], problems: [] } },
    "GET */api/skill*": { body: { skills: [], problems: [] } },
    "GET */api/mcp*": { body: { servers: [] } },
    "GET */api/kernel*": { body: [] },
    "GET */api/bash": { body: [] },
    "GET */api/search*": { body: { hits: [] } },
    "GET */api/session/ses_1/message*": { body: [] },
    "GET */api/session/ses_1/snapshot": { body: null },
    "GET */api/session/ses_1/turn*": { body: { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } } },
    "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
    "GET */api/session/ses_1/input": { body: { held: false, inputs: [] } },
    "GET */api/session/ses_1/browser": { body: { browsers: ["nexus"], chrome_granted: false } },
    "GET */api/session/*": { body: session },
    "GET */api/browser/tabs": { body: { tabs: [] } },
    "GET */api/browser": { body: { ok: true, window: "minimized", extension: true } },
    ...extra,
  } as Record<string, any>;
}

describe("plan 62.6 hand-back card on the phone", () => {
  test("no Always allow; Hand back and Keep control answer it", async () => {
    const app = await open("./App.tsx", {
      network: network({ "POST */api/session/ses_1/permission/per_control": { body: {} } }),
      width: 390, height: 844, platform: "ios", storage: { "nexus.core": "http://nexus.invalid:4747" },
    });
    await app.waitFor("id:splash", { state: "gone" });
    await app.press("id:session-ses_1");
    await app.waitFor("id:waiting-card");
    await app.waitFor("text:Hand the browser back?");
    const all = app.texts().join("\n");
    expect(all).toContain("Hand back");
    expect(all).toContain("Keep control");
    expect(app.shows("id:allow-session")).toBe(false);
    await app.press("id:allow-once");
    await app.waitUntil(() => app.requests().some((r: any) => r.method === "POST" && r.url.endsWith("/permission/per_control")));
    expect(JSON.parse(app.requests().find((r: any) => r.method === "POST" && r.url.endsWith("/permission/per_control"))!.body as string)).toEqual({ reply: "allow" });
  });

  test("the Sessions row's quick action says Hand back for this card", async () => {
    const app = await open("./App.tsx", {
      network: network(),
      width: 390, height: 844, platform: "ios", storage: { "nexus.core": "http://nexus.invalid:4747" },
    });
    await app.waitFor("id:splash", { state: "gone" });
    await app.waitFor("id:session-needs-ses_1");
    expect(app.texts()).toContain("Wants the browser back");
    expect(app.texts()).toContain("Hand back");
    expect(app.shows("id:session-allow-ses_1")).toBe(true);
  });
});
