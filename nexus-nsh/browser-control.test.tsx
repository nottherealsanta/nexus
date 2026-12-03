// Plan 62.6 clients: the hand-back card (grantable false, Hand back / Keep control) and the
// NSH browser chip's Take control / You have control / Hand back, live from browser.control.
import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";

const session = { id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Flights", model: "", permission: "ask", created: 1, updated: 2, effort: null, agent: "build", parent_id: null, archived: 0, revision: 1, disabled_tools: "[]", status: "idle" };
const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const connected = `event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n`;
const event = (id: number, type: string, data: unknown) =>
  `id: ${id}\nevent: ${type}\ndata: ${JSON.stringify({ id, type, session_id: "ses_1", cursor: `log_t:${id}`, data })}\n\n`;
const controlCard = {
  id: "per_control", session_id: "ses_1", tool: "browser_exec", call_id: "call_control",
  args: { browser: "nexus", reason: "Build wants to continue in Flights" },
  title: "Hand the browser back?", reason: "Build wants to continue in Flights",
  browser: "nexus", grant: "browser:control", grantable: false,
  control: { target: "tab_1", tab: "Flights" },
};
const tab = (controller: "agent" | "user") => ({ id: "tab_1", session: "ses_1", browser: "nexus", title: "Flights", url: "https://example.test/flights", mode: "own", control: { controller, since: controller === "user" ? 2 : null } });

function network(extra: Record<string, unknown> = {}) {
  return {
    "GET */__nexus/host": { body: { host: "test", canStart: false } },
    "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1 } },
    "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [project], sessions: [session], running: [], approvals: [], questions: [], selected: null } },
    "GET */api/event*": { body: connected, headers: { "content-type": "text/event-stream" } },
    "GET */api/provider": { body: [] },
    "GET */api/model/last*": { body: { model: "scripted/m" } },
    "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
    "GET */api/agent*": { body: { agents: [], problems: [] } },
    "GET */api/skill*": { body: { skills: [], problems: [] } },
    "GET */api/mcp*": { body: { servers: [] } },
    "GET */api/kernel*": { body: [] },
    "GET */api/bash": { body: [] },
    "GET */api/session/ses_1/message*": { body: [] },
    "GET */api/session/ses_1/snapshot": { body: null },
    "GET */api/session/ses_1/turn*": { body: { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } } },
    "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
    "GET */api/session/ses_1/input": { body: { held: false, inputs: [] } },
    "GET */api/session/ses_1/browser": { body: { browsers: ["nexus"], chrome_granted: false } },
    "GET */api/session/*": { body: session },
    "GET */api/browser/tabs": { body: { tabs: [tab("agent")] } },
    "GET */api/browser": { body: { ok: true, window: "minimized", extension: true } },
    ...extra,
  } as Record<string, any>;
}

async function openDesktop(extra: Record<string, unknown> = {}) {
  const app = await open("./App.tsx", { network: network(extra), width: 1280, height: 900, platform: "web" });
  await app.waitFor("id:splash", { state: "gone" });
  await app.press("id:session-ses_1");
  await app.waitFor("id:composer-input");
  return app;
}

const posts = (app: any, suffix: string) => app.requests().filter((r: any) => r.method === "POST" && r.url.endsWith(suffix));
const waitTabs = (app: any) => app.waitUntil(() => app.requests().some((r: any) => r.url.endsWith("/api/browser/tabs")));

describe("plan 62.6 hand-back card", () => {
  test("grantable false hides Allow for session and labels Hand back / Keep control", async () => {
    const app = await openDesktop({
      "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [project], sessions: [session], running: [], approvals: [controlCard], questions: [], selected: null } },
      "POST */api/session/ses_1/permission/per_control": { body: {} },
    });
    await app.waitFor("id:waiting-card");
    await app.waitFor("text:Hand the browser back?");
    await app.screenshot("../reports/62.6/clients/nsh-handback-card.png");
    const all = app.texts().join("\n");
    expect(all).toContain("Hand back");
    expect(all).toContain("Keep control");
    expect(all).toContain("Keep control with a note");
    expect(app.shows("id:allow-session")).toBe(false);
    await app.press("id:allow-once");
    await app.waitUntil(() => posts(app, "/api/session/ses_1/permission/per_control").length === 1);
    expect(JSON.parse(posts(app, "/api/session/ses_1/permission/per_control")[0].body as string)).toEqual({ reply: "allow" });
  });
});

describe("plan 62.6 browser chip control", () => {
  test("Take control shows the window and hands the page over; Hand back returns it", async () => {
    let controller: "agent" | "user" = "agent";
    const app = await openDesktop({
      "GET */api/browser/tabs": () => ({ body: { tabs: [tab(controller)] } }),
      "POST */api/browser/show": { status: 204, body: null },
      "POST */api/browser/tabs/tab_1/control": (r: any) => {
        const body = JSON.parse(r.body as string);
        controller = body.action === "take" ? "user" : "agent";
        return { body: { target: "tab_1", session: "ses_1", controller, since: controller === "user" ? 2 : null } };
      },
    });
    await app.waitFor("id:browser-chip-take");
    await waitTabs(app);
    expect(app.enabled("id:browser-chip-take")).toBe(true);
    await app.press("id:browser-chip-take");
    await app.waitUntil(() => posts(app, "/api/browser/tabs/tab_1/control").length === 1);
    expect(posts(app, "/api/browser/show").length).toBe(1);
    expect(JSON.parse(posts(app, "/api/browser/tabs/tab_1/control")[0].body as string)).toEqual({ action: "take" });
    await app.waitFor("id:browser-chip-control");
    await app.waitFor("text:You have control");
    await app.screenshot("../reports/62.6/clients/nsh-chip-you-have-control.png");
    expect(app.shows("id:browser-chip-take")).toBe(false);
    await app.press("id:browser-chip-handback");
    await app.waitUntil(() => posts(app, "/api/browser/tabs/tab_1/control").length === 2);
    expect(JSON.parse(posts(app, "/api/browser/tabs/tab_1/control")[1].body as string)).toEqual({ action: "release" });
    await app.waitUntil(() => app.shows("id:browser-chip-take"));
    expect(app.shows("id:browser-chip-control")).toBe(false);
  });

  test("browser.control keeps the chip live", async () => {
    let reads = 0;
    const app = await openDesktop({
      "GET */api/browser/tabs": () => ({ body: { tabs: [tab(reads++ > 0 ? "user" : "agent")] } }),
      "GET */api/event*": { body: connected + event(1, "browser.control", { target: "tab_1", session: "ses_1", controller: "user", since: 2 }), headers: { "content-type": "text/event-stream" } },
    });
    await app.waitFor("id:browser-chip-control");
    expect(app.shows("text:You have control")).toBe(true);
    expect(app.shows("id:browser-chip-handback")).toBe(true);
  });
});
