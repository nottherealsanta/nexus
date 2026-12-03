// Settings > Browser: Nexus Chromium install state, the consented download, Clear browser data, Always allow your Chrome.
import { describe, expect, open, test } from "nsh/test";

const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const connected = 'event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n';
const config = { revision: "t", values: { defaults: { permission: "allow" }, tools: { disabled: [] }, ui: { detail: "medium", reduced_motion: false }, browser: { always_allow_chrome: false, show_window: false } }, defaults: {}, schema: {}, errors: [] };
const status = (install: any) => ({ ok: true, mode: "own", uvx: "/u/uvx", browser: null, chrome: null, problems: [], note: "", install, window: "stopped", profile: "/h/browser/profile", extension: false });
const base = {
  "GET */__nexus/host": { body: { host: "test", canStart: false } },
  "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1, home: "/work/home" } },
  "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [project], sessions: [], running: [], approvals: [], questions: [], selected: null } },
  "GET */api/event*": { body: connected, headers: { "content-type": "text/event-stream" } },
  "GET */api/provider": { body: [] },
  "GET */api/config": { body: config },
  "GET */api/model/last*": { body: { model: "scripted/m" } },
  "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
  "GET */api/agent*": { body: { agents: [], problems: [] } },
  "GET */api/skill*": { body: { skills: [], problems: [] } },
  "GET */api/mcp*": { body: { servers: [] } },
};

async function boot(extra: Record<string, unknown>) {
  const app = await open("./App.tsx", { network: { ...base, ...extra } as any, width: 1280, height: 1000, platform: "web" });
  await app.waitFor("id:header");
  await app.keyboard.press("mod+,");
  await app.waitFor("id:settings");
  await app.press("id:section-browser");
  await app.waitFor("id:browser-chromium");
  return app;
}

describe("Settings > Browser", () => {
  test("rows in order; missing shows Not installed, and Download asks consent before POST", async () => {
    const app = await boot({ "GET */api/browser": { body: status({ state: "missing", version: "158.0.8127.107", path: "/h/chromium" }) }, "POST */api/browser/install": { status: 202, body: { state: "downloading", bytes: 0, total: 200000000 } } });
    await app.waitFor("text:Not installed");
    await app.screenshot("/tmp/browser-shots/nsh-missing.png");
    const t = app.texts();
    const order = ["Nexus Chromium", "Browser tools", "Always allow your Chrome", "Show browser window", "Clear browser data"].map((s) => t.indexOf(s));
    expect(order.every((i) => i >= 0)).toBe(true);
    expect([...order].sort((a, b) => a - b)).toEqual(order);
    expect(t.some((s) => s.includes("without asking each session"))).toBe(true);
    expect(t.some((s) => s.includes("about 200 MB"))).toBe(true);
    expect(t).not.toContain("Use my Chrome profile");
    await app.press("id:setting-browser.download-action");
    await app.waitFor("id:confirm-dialog");
    expect(app.requests().some((r) => r.method === "POST" && r.url.includes("/api/browser/install"))).toBe(false);
    await app.press("id:confirm-ok");
    await app.waitUntil(() => app.requests().some((r) => r.method === "POST" && r.url.includes("/api/browser/install")));
  });

  test("downloading shows percent and megabytes; installed shows the version", async () => {
    const downloading = await boot({ "GET */api/browser": { body: status({ state: "downloading", bytes: 90000000, total: 200000000 }) } });
    await downloading.waitFor("text:Downloading 45% · 90 of 200 MB");
    await downloading.screenshot("/tmp/browser-shots/nsh-downloading.png");
    const installed = await boot({ "GET */api/browser": { body: status({ state: "ready", version: "158.0.8127.107", path: "/h/c" }) } });
    await installed.waitFor("text:Installed 158.0.8127.107");
    await installed.screenshot("/tmp/browser-shots/nsh-installed.png");
    const broken = await boot({ "GET */api/browser": { body: status({ state: "broken", error: "checksum mismatch" }) } });
    await broken.waitFor("text:Broken: checksum mismatch");
  });

  test("Clear browser data confirms, then POSTs; a 409 error is shown", async () => {
    const app = await boot({ "GET */api/browser": { body: status({ state: "ready", version: "1" }) }, "POST */api/browser/clear": { status: 409, body: { error: "a browser call is running" } } });
    await app.press("label:Clear browser data >> nth=1");
    await app.waitFor("id:confirm-dialog");
    expect(app.texts()).toContain("Delete the Nexus browser's sign-ins, cookies and history?");
    await app.press("id:confirm-ok");
    await app.waitUntil(() => app.texts().some((s) => s.includes("a browser call is running")));
  });
});
