// Plan 62.4/62.5 clients: `via Browser` on messages and queued input, and the browser chip's
// Show browser / Hide / Bring to front actions with the live `browser.window` state.
import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";
import { originLabel } from "./src/origin";

const session = { id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Flights", model: "", permission: "ask", created: 1, updated: 2, effort: null, agent: "build", parent_id: null, archived: 0, revision: 1, disabled_tools: "[]", status: "idle" };
const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const connected = `event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n`;
const event = (id: number, type: string, data: unknown, session_id: string | null = "ses_1") =>
  `id: ${id}\nevent: ${type}\ndata: ${JSON.stringify({ id, type, session_id, cursor: `log_t:${id}`, data })}\n\n`;
const crop = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAGAAAAA8CAIAAAAWtijjAAAA0UlEQVR42u3YsQ3CQAyG0YzDTJkpM7EQSxCJmkj4XITfz3J517zO3/Yyl7MhAAQIECBAgAABMj8B7cfz3Md+XOznzbf9r78VoDk6FaBROs1AeTrngzagSJ02oFSdHqBgnQagbJ1VoHidJaAJOnWgITpFoDk6FaBROs1AkVdIG1DqjdYDFHzBNgBl3/erQPH1YwloQhuqAw0pZ5q0Jq1Ja9KatCatSWvSmrQmrUlr0pq0Jq1Ja9KatCatSWvSmrQmfdsmbQABAgQIECBAgACZi3kDZWllFZo/zlQAAAAASUVORK5CYII=";
const browserComment = { id: "msg_b", session_id: "ses_1", seq: 1, role: "user", origin: "browser", created: 3,
  parts: [
    { type: "text", text: "Browser comment on https://example.test/flights (\"Flights\"):\n1. #book — button \"Book\" at 10,20 80×24: make this one cheaper" },
    { type: "image", data_url: crop, name: "browser-crop.png" },
  ] };
const tabs = [
  { id: "tab_1", session: "ses_1", browser: "nexus", title: "Flights", url: "https://example.test/flights", mode: "own" },
  { id: "tab_c", session: "ses_1", browser: "chrome", title: "Mail", url: "https://mail.example.test", mode: "chrome" },
];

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
    "GET */api/session/ses_1/message*": { body: [browserComment] },
    "GET */api/session/ses_1/snapshot": { body: null },
    "GET */api/session/ses_1/turn*": { body: { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } } },
    "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
    "GET */api/session/ses_1/input": { body: { held: false, inputs: [] } },
    "GET */api/session/ses_1/browser": { body: { browsers: ["nexus"], chrome_granted: false } },
    "GET */api/session/*": { body: session },
    "GET */api/browser/tabs": { body: { tabs } },
    "GET */api/browser": { body: { ok: true, window: "minimized", extension: true, extension_connected: true } },
    ...extra,
  } as Record<string, any>;
}

async function openDesktop(extra: Record<string, unknown> = {}, width = 1280) {
  const app = await open("./App.tsx", { network: network(extra), width, height: 900, platform: "web" });
  await app.waitFor("id:splash", { state: "gone" });
  await app.press("id:session-ses_1");
  await app.waitFor("id:composer-input");
  return app;
}

const posts = (app: any, suffix: string) => app.requests().filter((r: any) => r.method === "POST" && r.url.endsWith(suffix));
const waitTabs = (app: any) => app.waitUntil(() => app.requests().some((r: any) => r.url.endsWith("/api/browser/tabs")));

describe("plan 62.5 via Browser", () => {
  test("any origin reads as via <Origin>", () => {
    expect(originLabel("manager")).toBe("via Manager");
    expect(originLabel("browser")).toBe("via Browser");
    expect(originLabel("automation")).toBe("via Automation");
    expect(originLabel("somewhere")).toBe("via Somewhere");
    expect(originLabel("")).toBe(null);
    expect(originLabel(null)).toBe(null);
  });

  test("a browser comment on the timeline says via Browser", async () => {
    const app = await openDesktop();
    await app.waitFor("id:msg-user");
    expect(app.texts().join("\n")).toContain("via Browser");
    await app.screenshot("../reports/62.4/clients/nsh-desktop-via-browser.png");
  });

  test("labelled parts stay inline and reveal their exact text", async () => {
    const comment = { ...browserComment, parts: [
      { type: "text", text: "1. what is this? " },
      { type: "text", text: "selector: p#mwWg\nouterHTML: <p>Hello</p>", collapsed: true, label: "element: p#mwWg" },
      { type: "text", text: "\n2. make this bigger " },
      { type: "text", text: "box: 412,90 300×120", collapsed: true, label: "region 412,90 300×120" },
    ] };
    const app = await openDesktop({ "GET */api/session/ses_1/message*": { body: [comment] } });
    await app.waitFor("id:user-chip-1-1");
    expect(app.texts().join("\n")).not.toContain("selector: p#mwWg");
    await app.screenshot("../reports/62.4/clients/nsh-inline-collapsed.png");
    await app.press("id:user-chip-1-1");
    await app.waitFor("id:context-detail-text");
    expect(app.texts().join("\n")).toContain("element: p#mwWg");
    expect(app.texts().join("\n")).not.toContain("Pasted text");
    expect(app.texts().join("\n")).toContain("selector: p#mwWg\nouterHTML: <p>Hello</p>");
    await app.screenshot("../reports/62.4/clients/nsh-inline-expanded.png");
    await app.keyboard.press("Escape");
    await app.waitFor("id:context-detail", { state: "gone" });
  });

  test("unlabelled collapsed pastes keep their existing viewer", async () => {
    const comment = { ...browserComment, parts: [
      { type: "text", text: "Summarise this:" },
      { type: "text", text: "the full pasted text", collapsed: true },
    ] };
    const app = await openDesktop({ "GET */api/session/ses_1/message*": { body: [comment] } });
    await app.waitFor("id:user-paste-1-0");
    expect(app.texts().join("\n")).not.toContain("the full pasted text");
    await app.press("id:user-paste-1-0");
    await app.waitFor("id:context-detail-text");
    expect(app.texts().join("\n")).toContain("Pasted text");
    expect(app.texts().join("\n")).toContain("the full pasted text");
  });

  test("a browser comment queued while the turn runs says via Browser on its pending row", async () => {
    const app = await openDesktop({
      "GET */api/session/ses_1/input": { body: { held: false, inputs: [{ id: "in_b", session_id: "ses_1", mode: "queue", origin: "browser", parts: [{ type: "text", text: "Browser comment on https://example.test" }] }] } },
    });
    await app.waitFor("id:pending-inputs");
    await app.waitFor("text:via Browser · Browser comment on https://example.test");
    await app.screenshot("../reports/62.4/clients/nsh-queued-via-browser.png");
  });
});

describe("plan 62.4 browser chip actions", () => {
  test("Show browser restores the session's Nexus tab, then Hide minimises the window", async () => {
    const app = await openDesktop({
      "GET */api/browser": { body: { ok: true, window: "minimized", extension: true } },
      "POST */api/browser/show": { status: 204, body: null },
      "POST */api/browser/hide": { status: 204, body: null },
    });
    await app.waitFor("id:browser-chip-show");
    await waitTabs(app);
    await app.screenshot("../reports/62.4/clients/nsh-chip-minimized.png");
    expect(app.enabled("id:browser-chip-show")).toBe(true);
    expect(app.shows("id:browser-chip-hide")).toBe(false);
    await app.press("id:browser-chip-show");
    await app.waitUntil(() => posts(app, "/api/browser/show").length === 1);
    expect(JSON.parse(posts(app, "/api/browser/show")[0].body as string)).toEqual({ tab: "tab_1" });

    const normal = await openDesktop({
      "GET */api/browser": { body: { ok: true, window: "normal", extension: true } },
      "POST */api/browser/hide": { status: 204, body: null },
    });
    await normal.waitFor("id:browser-chip-hide");
    await normal.screenshot("../reports/62.4/clients/nsh-chip-normal.png");
    await normal.press("id:browser-chip-hide");
    await normal.waitUntil(() => posts(normal, "/api/browser/hide").length === 1);
  });

  test("browser.window keeps the chip live: normal shows Hide, headless disables Show", async () => {
    const app = await openDesktop({
      "GET */api/event*": { body: connected + event(1, "browser.window", { browser: "nexus", window: "normal", extension: true }, null), headers: { "content-type": "text/event-stream" } },
      "GET */api/browser": { status: 404, body: { error: "not found" } },
    });
    await app.waitFor("id:browser-chip-hide");
    const headless = await openDesktop({
      "GET */api/event*": { body: connected + event(1, "browser.window", { browser: "nexus", window: "headless", extension: true }, null), headers: { "content-type": "text/event-stream" } },
      "GET */api/browser": { status: 404, body: { error: "not found" } },
    });
    await headless.waitFor("id:browser-chip-show");
    await headless.waitUntil(() => !headless.enabled("id:browser-chip-show"));
    expect(headless.shows("id:browser-chip-hide")).toBe(false);
    await headless.screenshot("../reports/62.4/clients/nsh-chip-headless.png");
  });

  test("stopped disables Show and a 409 from Core is shown briefly", async () => {
    const stopped = await openDesktop({ "GET */api/browser": { body: { ok: true, window: "stopped", extension: true } } });
    await stopped.waitFor("id:browser-chip-show");
    await stopped.waitUntil(() => !stopped.enabled("id:browser-chip-show"));

    const app = await openDesktop({
      "GET */api/browser": { body: { ok: true, window: "minimized", extension: true } },
      "POST */api/browser/show": { status: 409, body: { error: "the Nexus browser runs headless" } },
    });
    await app.waitFor("id:browser-chip-show");
    await app.press("id:browser-chip-show");
    await app.waitFor("text:the Nexus browser runs headless");
  });

  test("a session using your Chrome gets Bring to front for its Chrome tab", async () => {
    const app = await openDesktop({
      "GET */api/session/ses_1/browser": { body: { browsers: ["chrome"], chrome_granted: true } },
      "POST */api/browser/tabs/tab_c/front": { status: 204, body: null },
    });
    await app.waitFor("id:browser-chip-front");
    await waitTabs(app);
    expect(app.shows("text:Your Chrome")).toBe(true);
    expect(app.shows("id:browser-chip-show")).toBe(false);
    await app.screenshot("../reports/62.4/clients/nsh-chip-chrome.png");
    await app.press("id:browser-chip-front");
    await app.waitUntil(() => posts(app, "/api/browser/tabs/tab_c/front").length === 1);
  });
});
