// Inline catalog pickers (model, agent, effort) in the composer completion overlay, desktop and phone.
// The modal Picker stays for other lists; these three open in place above the card.
import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";

const connected = 'event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n';
const session = {
  id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Task", model: "codex/gpt-4",
  permission: "ask", created: 1, updated: 2, effort: null, agent: "build", parent_id: null, archived: 0,
  revision: 1, disabled_tools: "[]",
};
const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const models = [
  { ref: "codex/gpt-4", name: "GPT-4", context: 128_000, efforts: ["low", "medium", "high"] },
  { ref: "codex/gpt-5", name: "GPT-5", context: 200_000, efforts: ["low", "medium", "high"] },
  { ref: "codex/zeta", name: "Zeta", context: 32_000, efforts: [] },
];
const agents = [
  { name: "build", source: "builtin", mode: "all" },
  { name: "plan", source: "builtin", mode: "subagent" },
  { name: "review", source: "project", mode: "primary" },
];

function network(extra: Record<string, any> = {}) {
  const values = { defaults: { model: "", effort: "", agent: "", permission: "allow" }, tools: { disabled: [] }, ui: { detail: "medium", reduced_motion: false, favorite_models: [] as string[] } };
  return {
    "GET */__nexus/host": { body: { host: "test", canStart: false } },
    "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1 } },
    "GET */api/config": { body: { revision: "t", values, defaults: {}, schema: {}, errors: [] } },
    "PATCH */api/config": (req: any) => {
      const body = JSON.parse(req.body ?? "{}");
      const set = body.set ?? {};
      const next = { ...values, ui: { ...values.ui, ...(set["ui.favorite_models"] ? { favorite_models: set["ui.favorite_models"] } : {}) } };
      return { body: { revision: "t2", values: next, defaults: {}, schema: {}, errors: [] } };
    },
    "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [project], sessions: [session], running: [], approvals: [], questions: [], selected: null } },
    "GET */api/event*": { body: connected, headers: { "content-type": "text/event-stream" } },
    "GET */api/provider": { body: [] },
    "GET */api/model/last*": { body: { model: "codex/gpt-4" } },
    "GET */api/model*": { body: { source: "t", models, model: "codex/gpt-4" } },
    "GET */api/agent*": { body: { agents, problems: [] } },
    "GET */api/skill*": { body: { skills: [], problems: [] } },
    "GET */api/mcp*": { body: { servers: [] } },
    "GET */api/session/ses_1/message*": { body: [] },
    "GET */api/session/ses_1/snapshot": { body: null },
    "GET */api/session/ses_1/turn*": { body: { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } } },
    "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
    "GET */api/session/ses_1/input": { body: { held: false, inputs: [] } },
    "GET */api/session/ses_1/switch-cost*": { body: { cache_lost: false } },
    "POST */api/session/ses_1/model": { body: { ...session, model: "codex/gpt-5", revision: 2 } },
    "POST */api/session/ses_1/agent": { body: { ...session, agent: "review", revision: 2 } },
    "PATCH */api/session/ses_1": { body: { ...session, effort: "high", revision: 2 } },
    "GET */api/session/ses_1": { body: session },
    "GET */api/session/*": { body: session },
    ...extra,
  } as Record<string, any>;
}

async function composer(extra: Record<string, any> = {}) {
  const app = await open("./ComposerFixture.tsx", { network: network(extra), width: 1024, height: 768, platform: "web" });
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  await app.waitFor("id:composer-input");
  return app;
}

describe("inline catalog pickers", () => {
  test("a chip opens the model list without touching the draft; typing filters it", async () => {
    const app = await composer();
    await app.press("id:composer-model");
    await app.waitFor("id:completion-codex/gpt-5");
    expect(app.shows("id:picker")).toBe(false);
    expect(app.texts()).toContain("Change model");
    expect(app.shows("id:completion-codex/zeta")).toBe(true);
    await app.type("id:composer-input", "gpt5");
    await app.waitFor("text:filter: gpt5");
    // The query filters; the draft is untouched.
    expect(app.value("id:composer-input")).toBe("");
    expect(app.shows("id:completion-codex/zeta")).toBe(false);
    // Backspace edits the query, still without touching the draft.
    await app.keyboard.press("backspace");
    await app.waitFor("text:filter: gpt");
    expect(app.value("id:composer-input")).toBe("");
    await app.keyboard.press("tab");
    await app.waitUntil(() => !app.shows("id:completion"));
    await app.waitUntil(() => app.requests().some((r) => r.method === "POST" && r.url.endsWith("/api/session/ses_1/model")));
    expect(app.value("id:composer-input")).toBe("");
  });

  test("Esc closes the list, keeps the draft and leaves the model alone", async () => {
    const app = await composer();
    await app.type("id:composer-input", "keep me");
    await app.press("id:composer-model");
    await app.waitFor("id:completion");
    await app.type("id:composer-input", "zzz");
    await app.waitFor("id:completion-note");
    expect(app.texts()).toContain("0 of 0");
    await app.keyboard.press("escape");
    await app.waitUntil(() => !app.shows("id:completion"));
    expect(app.value("id:composer-input")).toBe("keep me");
    expect(app.requests().some((r) => r.method === "POST" && r.url.endsWith("/api/session/ses_1/model"))).toBe(false);
  });

  test("the agent chip lists primary agents only and accepts with Enter", async () => {
    const app = await composer();
    await app.press("id:composer-agent");
    await app.waitFor("id:completion");
    expect(app.texts()).toContain("Change agent");
    await app.waitFor("id:completion-review");
    expect(app.shows("id:completion-plan")).toBe(false);
    await app.keyboard.press("down");
    await app.keyboard.press("enter");
    await app.waitUntil(() => app.requests().some((r) => r.method === "POST" && r.url.endsWith("/api/session/ses_1/agent")));
    expect(app.value("id:composer-input")).toBe("");
  });

  test("Ctrl+F toggles a model favourite from the selected row", async () => {
    const app = await composer();
    await app.press("id:composer-model");
    await app.waitFor("id:completion-codex/gpt-5");
    await app.keyboard.press("down");
    await app.keyboard.press("ctrl+f");
    await app.waitUntil(() => app.requests().some((r) => r.method === "PATCH" && r.url.includes("/api/config")));
    const patch = app.requests().find((r) => r.method === "PATCH" && r.url.includes("/api/config"))!;
    expect(JSON.parse(patch.body!).set).toEqual({ "ui.favorite_models": ["codex/gpt-5"] });
    await app.waitFor("id:completion-star-codex/gpt-5");
  });

  test("/model <filter> filters the same list and accepting removes the command text", async () => {
    const app = await composer();
    await app.type("id:composer-input", "/model gpt5");
    await app.waitFor("id:completion");
    expect(app.texts()).toContain("Change model");
    await app.waitFor("text:filter: gpt5");
    expect(app.shows("id:completion-codex/zeta")).toBe(false);
    await app.keyboard.press("enter");
    await app.waitUntil(() => app.value("id:composer-input") === "");
    await app.waitUntil(() => app.requests().some((r) => r.method === "POST" && r.url.endsWith("/api/session/ses_1/model")));
  });

  test("/effort <filter> removes the command and writes the effort", async () => {
    const app = await composer();
    await app.type("id:composer-input", "/effort hi");
    await app.waitFor("id:completion-high");
    expect(app.texts()).toContain("Reasoning effort");
    await app.keyboard.press("enter");
    await app.waitUntil(() => app.value("id:composer-input") === "");
    await app.waitUntil(() => app.requests().some((r) => r.method === "PATCH" && r.url.endsWith("/api/session/ses_1")));
  });
});
