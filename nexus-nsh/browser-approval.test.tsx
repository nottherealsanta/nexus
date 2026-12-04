// Plan 62.3 clients: a titled Chrome approval (title + reason) on desktop and the phone, and the NSH browser chip.
import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";

const session = { id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Flights", model: "", permission: "ask", created: 1, updated: 2, effort: null, agent: "build", parent_id: null, archived: 0, revision: 1, disabled_tools: "[]", status: "idle" };
const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const connected = 'event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n';
const frame = (id: number, type: string, data: unknown) => `id: ${id}\nevent: ${type}\ndata: ${JSON.stringify({ id, type, session_id: "ses_1", cursor: `log_t:${id}`, data })}\n\n`;
const approval = {
  id: "per_1", session_id: "ses_1", tool: "browser_exec", call_id: "call_1",
  args: { reason: "find the cheapest flight", browser: "chrome", code: "open united.com" },
  title: "Use your Chrome", reason: "find the cheapest flight", browser: "chrome", grant: "browser:chrome",
};
const config = { revision: "t", values: { manager: { enabled: true }, defaults: { model: "", effort: "", agent: "", permission: "allow" }, tools: { disabled: [] }, ui: { detail: "medium", reduced_motion: false } }, defaults: {}, schema: {}, errors: [] };

function network(extra: Record<string, unknown> = {}) {
  return {
    "GET */__nexus/host": { body: { host: "test", canStart: false } },
    "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1 } },
    "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [project], sessions: [session], running: [], approvals: [approval], questions: [], selected: null } },
    "GET */api/event*": { body: connected, headers: { "content-type": "text/event-stream" } },
    "GET */api/provider": { body: [] },
    "GET */api/model/last*": { body: { model: "scripted/m" } },
    "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
    "GET */api/agent*": { body: { agents: [], problems: [] } },
    "GET */api/skill*": { body: { skills: [], problems: [] } },
    "GET */api/mcp*": { body: { servers: [] } },
    "GET */api/session/ses_1/message*": { body: [] },
    "GET */api/session/ses_1/snapshot": { body: null },
    "GET */api/session/ses_1/turn*": { body: { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } } },
    "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
    "GET */api/session/ses_1/input": { body: { held: false, inputs: [] } },
    "GET */api/session/ses_1/browser": { status: 404, body: { error: "not found" } },
    "GET */api/session/*": { body: session },
    ...extra,
  } as Record<string, any>;
}

async function openDesktop(extra: Record<string, unknown> = {}, width = 1280) {
  const app = await open("./App.tsx", { network: network(extra), width, height: 900, platform: "web" });
  await app.waitFor("id:splash", { state: "gone" });
  await app.press("id:session-ses_1");
  await app.waitFor("id:waiting-card");
  return app;
}

describe("plan 62.3 browser approval cards", () => {
  test("desktop uses Core's title as the heading and its reason above the arguments", async () => {
    const app = await openDesktop();
    await app.waitFor("text:Use your Chrome");
    const texts = app.texts();
    expect(texts).not.toContain("Allow browser_exec?");
    expect(texts.some((t) => t.includes("find the cheapest flight"))).toBe(true);
    const shown = app.texts().join("\n");
    expect(shown.indexOf("find the cheapest flight")).toBeLessThan(shown.indexOf("open united.com"));
  });

  test("a Chrome approval receives the keyboard and y allows once", async () => {
    const app = await openDesktop({ "POST */api/session/ses_1/permission/per_1": { body: {} } });
    await app.wait(150);
    await app.keyboard.press("y");
    await app.waitUntil(() => app.requests().some((r) => r.method === "POST" && r.url.includes("/permission/per_1")));
    const post = app.requests().find((r) => r.method === "POST" && r.url.includes("/permission/per_1"))!;
    expect(JSON.parse(post.body as string)).toEqual({ reply: "allow" });
  });

  test("arrows and Enter choose a Chrome approval action", async () => {
    const app = await openDesktop({ "POST */api/session/ses_1/permission/per_1": { body: {} } });
    await app.wait(150);
    await app.keyboard.press("down");
    await app.keyboard.press("down");
    await app.keyboard.press("enter");
    await app.waitUntil(() => app.requests().some((r) => r.method === "POST" && r.url.includes("/permission/per_1")));
    const post = app.requests().find((r) => r.method === "POST" && r.url.includes("/permission/per_1"))!;
    expect(JSON.parse(post.body as string)).toEqual({ reply: "deny" });
  });

  test("typing in the composer does not activate an approval shortcut", async () => {
    const app = await openDesktop({ "POST */api/session/ses_1/permission/per_1": { body: {} } });
    await app.wait(150);
    await app.type("id:composer-input", "note");
    await app.keyboard.press("y");
    await app.waitUntil(() => app.value("id:composer-input") === "notey");
    expect(app.requests().some((r) => r.method === "POST" && r.url.includes("/permission/per_1"))).toBe(false);
  });
});

describe("plan 62.3 browser chip", () => {
  test("browser.session drives the chip live: Your Chrome with Revoke", async () => {
    const app = await openDesktop({ "GET */api/event*": { body: connected + frame(1, "browser.session", { session_id: "ses_1", browsers: ["nexus", "chrome"], chrome_granted: true }), headers: { "content-type": "text/event-stream" } } });
    await app.waitFor("id:browser-chip");
    await app.waitFor("text:Your Chrome");
    expect(app.shows("id:browser-revoke")).toBe(true);
  });

  test("the chip never hides Manager at normal or narrow desktop widths", async () => {
    for (const width of [1440, 900]) {
      const app = await openDesktop({
        "GET */api/config": { body: config },
        "GET */api/session/ses_1/browser": { body: { browsers: ["nexus", "chrome"], chrome_granted: true } },
      }, width);
      await app.waitFor("id:browser-chip");
      await app.waitFor("id:open-manager-context");
      expect(app.shows("id:browser-revoke")).toBe(true);
    }
  });

  test("a session that only used the Nexus browser gets the neutral chip and no Revoke", async () => {
    const app = await openDesktop({
      "GET */api/session/ses_1/browser": { body: { browsers: ["nexus"], chrome_granted: false } },
    });
    await app.waitFor("id:browser-chip");
    await app.waitFor("text:Nexus browser");
    expect(app.shows("id:browser-revoke")).toBe(false);
  });

  test("Revoke calls DELETE and drops the grant action", async () => {
    const app = await openDesktop({
      "GET */api/session/ses_1/browser": { body: { browsers: ["nexus", "chrome"], chrome_granted: true } },
      "DELETE */api/session/ses_1/browser/chrome": { status: 204, body: null },
    });
    await app.waitFor("id:browser-chip");
    await app.waitFor("text:Your Chrome");
    await app.press("id:browser-revoke");
    await app.waitUntil(() => app.requests().some((r) => r.method === "DELETE" && r.url.endsWith("/api/session/ses_1/browser/chrome")));
    await app.waitFor("id:browser-revoke", { state: "gone" });
    expect(app.shows("id:browser-chip")).toBe(true);
  });
});
