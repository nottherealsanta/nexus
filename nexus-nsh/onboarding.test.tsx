// First-run onboarding (plans/52): opens once per Core home, walks the manifest's steps and writes the choices to config.
import { describe, expect, open, test } from "nsh/test";
import webSearch from "../interface/scenarios/web-search.json";

const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const connected = 'event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n';
const providers = [
  { id: "codex", label: "Codex", connected: true, verified: true, methods: ["browser"] },
  { id: "claude", label: "Claude", connected: false, verified: true, methods: ["cli"] },
];
const modelList = [{ ref: "codex/gpt-6-luna", name: "GPT-6 Luna" }, { ref: "codex/gpt-6", name: "GPT-6" }];
const base = (ui: object, extra: object = {}) => ({
  "GET */__nexus/host": { body: { host: "test", canStart: false } },
  "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1, home: "/work/home" } },
  "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [project], sessions: [], running: [], approvals: [], questions: [], selected: null } },
  "GET */api/event*": { body: connected, headers: { "content-type": "text/event-stream" } },
  "GET */api/provider": { body: providers },
  "GET */api/config": { body: { revision: "t", values: { defaults: {}, agents: { models: {}, fallbacks: {}, efforts: {} }, tools: { disabled: [] }, ui: { detail: "medium", reduced_motion: true, ...ui } }, defaults: {}, schema: {}, errors: [] } },
  "PATCH */api/config": { body: { revision: "t2", values: { defaults: {}, agents: { models: {}, fallbacks: {}, efforts: {} }, tools: { disabled: [] }, ui: { detail: "medium", reduced_motion: true, onboarded: true } }, defaults: {}, schema: {}, errors: [] } },
  "GET */api/model/last*": { body: { model: "scripted/m" } },
  "POST */api/model/last": { body: { model: "codex/gpt-6-luna", source: "agent" } },
  "GET */api/model*": { body: { source: "t", models: modelList, model: "scripted/m" } },
  "GET */api/agent*": { body: { agents: [], problems: [] } },
  "GET */api/skill*": { body: { skills: [], problems: [] } },
  "GET */api/mcp*": { body: { servers: [] } },
  "GET */api/search/service": { body: { state: "running", url: "http://127.0.0.1:8080", runtime: "container", detail: null } },
  ...extra,
});
const patches = (app: any) => app.requests().filter((r: any) => r.method === "PATCH" && r.url.includes("/api/config")).map((r: any) => JSON.parse(r.body ?? "{}"));

describe("Onboarding", () => {
  test("session model is first and is remembered before a session exists", async () => {
    const app = await open("./App.tsx", { network: base({ onboarded: false }, { "GET */api/model*": { body: { models: [{ ...modelList[0], efforts: ["low", "high"] }] } } }), width: 1280, height: 768 });
    await app.waitFor("id:onboarding");
    await app.press("id:onboarding-next");
    await app.press("id:onboarding-next");
    await app.waitFor("id:onboarding-model-session");
    await app.press("id:onboarding-model-session");
    await app.press("text:codex/gpt-6-luna");
    await app.waitUntil(() => app.requests().some((r: any) => r.method === "POST" && r.url.includes("/api/model/last")));
    await app.waitFor("text:Reasoning effort");
    await app.press("text:high");
    await app.waitUntil(() => app.requests().some((r: any) => r.method === "POST" && r.url.includes("/api/model/last") && JSON.parse(r.body ?? "{}").effort === "high"));
    await app.press("id:onboarding-skip");
    await app.waitUntil(() => !app.shows("id:onboarding"));
    expect(app.texts().join("\n")).toContain("GPT-6 Luna");
    expect(app.requests().some((r: any) => r.method === "POST" && r.url.endsWith("/api/session"))).toBe(false);
  });
  test("opens when the home has not finished it, and not when it has", async () => {
    const fresh = await open("./App.tsx", { network: base({ onboarded: false }), width: 1280, height: 768 });
    await fresh.waitFor("id:onboarding");
    expect(fresh.texts().join("\n")).toContain("Welcome to Nexus");
    const done = await open("./App.tsx", { network: base({ onboarded: true }), width: 1280, height: 768 });
    await done.waitFor("id:header");
    expect(done.shows("id:onboarding")).toBe(false);
  });

  test("walks the steps with Next and Back, filling command keys", async () => {
    const app = await open("./App.tsx", { network: base({ onboarded: false }), width: 1280, height: 768 });
    await app.waitFor("id:onboarding");
    await app.press("id:onboarding-next");
    await app.waitFor("id:onboarding-step-provider");
    expect(app.texts().join("\n")).toContain("Codex");
    await app.press("id:onboarding-back");
    await app.waitFor("id:onboarding-step-welcome");
    expect(app.texts().join("\n")).not.toContain("{key:");
  });

  test("Enter takes the focused Next button, and Esc goes back", async () => {
    const app = await open("./App.tsx", { network: base({ onboarded: false }), width: 1280, height: 768 });
    await app.waitFor("id:onboarding");
    await app.keyboard.press("enter");
    await app.waitFor("id:onboarding-step-provider");
    await app.keyboard.press("escape");
    await app.waitFor("id:onboarding-step-welcome");
  });

  test("on the agents step Enter opens the focused row's picker and ↓ moves down", async () => {
    const app = await open("./App.tsx", { network: base({ onboarded: false }), width: 1280, height: 768 });
    await app.waitFor("id:onboarding");
    await app.press("id:onboarding-next");
    await app.press("id:onboarding-next");
    await app.waitFor("id:onboarding-step-agents");
    await app.keyboard.press("down");
    await app.keyboard.press("down");
    await app.keyboard.press("enter");
    await app.waitFor("id:picker");
    expect(app.texts().join("\n")).toContain("Model for scout");
  });

  test("the default agent button cycles and writes defaults.agent", async () => {
    const app = await open("./App.tsx", { network: base({ onboarded: false }), width: 1280, height: 768 });
    await app.waitFor("id:onboarding");
    await app.press("id:onboarding-next");
    await app.press("id:onboarding-next");
    await app.press("id:onboarding-root-agent");
    await app.waitUntil(() => patches(app).some((p: any) => p.set?.["defaults.agent"] === "orchestrate"));
  });

  test("an agent row writes its model, and Skip marks the tour done", async () => {
    const app = await open("./App.tsx", { network: base({ onboarded: false }), width: 1280, height: 768 });
    await app.waitFor("id:onboarding");
    await app.press("id:onboarding-next");
    await app.press("id:onboarding-next");
    await app.waitFor("id:onboarding-step-agents");
    expect(app.texts().join("\n")).toContain("luna, haiku or hydrogen");
    await app.press("id:onboarding-model-scout");
    await app.waitFor("id:picker");
    await app.press("text:codex/gpt-6-luna");
    await app.waitUntil(() => patches(app).some((p: any) => p.set?.["agents.models"]?.scout?.[0] === "codex/gpt-6-luna"));
    await app.press("id:onboarding-skip");
    await app.waitUntil(() => patches(app).some((p: any) => p.set?.["ui.onboarded"] === true));
    await app.waitUntil(() => !app.shows("id:onboarding"));
  });

  test("with no provider connected the model rows say why", async () => {
    const none = base({ onboarded: false }, { "GET */api/provider": { body: providers.map((p) => ({ ...p, connected: false })) } });
    const app = await open("./App.tsx", { network: none, width: 1280, height: 768 });
    await app.waitFor("id:onboarding");
    await app.press("id:onboarding-next");
    await app.press("id:onboarding-next");
    await app.waitFor("id:onboarding-no-provider");
  });

  test("Replay onboarding in Settings opens it again", async () => {
    const app = await open("./App.tsx", { network: base({ onboarded: true }), width: 1280, height: 768 });
    await app.waitFor("id:header");
    await app.keyboard.press("mod+,");
    await app.waitFor("id:settings");
    await app.press("id:section-about");
    await app.press("id:setting-about-onboarding");
    await app.waitFor("id:onboarding");
  });

  test("the shared web search scenario draws the same state in both clients", async () => {
    const app = await open("./App.tsx", { network: base({ onboarded: false }, { "GET */api/search/service": { body: webSearch.service } }), width: 1280, height: 768 });
    await app.waitFor("id:onboarding");
    await app.press("id:onboarding-next");
    await app.press("id:onboarding-next");
    await app.press("id:onboarding-next");
    await app.waitFor("id:onboarding-step-search");
    await app.waitUntil(() => app.texts().join("\n").includes(webSearch.service.url!));
    const shown = app.texts().join("\n");
    for (const fact of webSearch.expect) expect(shown).toContain(fact);
    for (const fact of webSearch.absent) expect(shown).not.toContain(fact);
    const failed = await open("./App.tsx", { network: base({ onboarded: false }, { "GET */api/search/service": { body: webSearch.error_service } }), width: 1280, height: 768 });
    await failed.waitFor("id:onboarding");
    await failed.press("id:onboarding-next");
    await failed.press("id:onboarding-next");
    await failed.press("id:onboarding-next");
    await failed.waitFor("id:onboarding-search-status");
    await failed.waitUntil(() => failed.texts().join("\n").includes(webSearch.error_service.detail));
    expect(failed.texts().join("\n")).toContain(webSearch.error_service.detail);
  });

  test("entering the search step starts SearXNG in the background, and Retry starts it again", async () => {
    const stopped = { state: "stopped", url: "http://127.0.0.1:8080", runtime: "docker", detail: null };
    const network = base({ onboarded: false }, {
      "GET */api/search/service": { body: stopped },
      "POST */api/services/search/start": { body: { ...stopped, state: "starting" } },
    });
    const app = await open("./App.tsx", { network, width: 1280, height: 768 });
    await app.waitFor("id:onboarding");
    await app.press("id:onboarding-next");
    await app.press("id:onboarding-next");
    await app.press("id:onboarding-next");
    await app.waitFor("id:onboarding-search-status");
    await app.waitUntil(() => app.requests().some((r: any) => r.method === "POST" && r.url.includes("/api/services/search/start")));
    await app.waitUntil(() => app.texts().join("\n").includes("Web search is starting"));
    const shown = app.texts().join("\n");
    expect(shown).toContain("Retry");
    expect(shown).toContain("Web search is starting");
    // The button is disabled while the start request is in flight; it enables again with the settled state.
    await app.waitUntil(() => !app.texts().join("\n").includes("starting…"));
    const started = (app: any) => app.requests().filter((r: any) => r.method === "POST" && r.url.includes("/api/services/search/start")).length;
    const before = started(app);
    await app.press("id:onboarding-search-retry");
    await app.waitUntil(() => started(app) > before);
    // Next continues without waiting for the container.
    await app.press("id:onboarding-next");
    await app.waitFor("id:onboarding-step-browser");
    await app.press("id:onboarding-next");
    await app.waitFor("id:onboarding-step-timeline");
  });

  test("the browser step shows Core's guidance, and Retry only asks again", async () => {
    let status: any = { ok: false, mode: "own", uvx: "/u/uvx", browser: null, chrome: null, note: "The browser tools use their own profile.",
      problems: ["no Chrome or Chromium found: install Google Chrome or Chromium (macOS: brew install --cask google-chrome)"] };
    const network = base({ onboarded: false }, { "GET */api/browser": () => ({ body: status }) } as any);
    const app = await open("./App.tsx", { network, width: 1280, height: 768 });
    await app.waitFor("id:onboarding");
    for (let i = 0; i < 4; i++) await app.press("id:onboarding-next");
    await app.waitFor("id:onboarding-step-browser");
    await app.waitFor("text:not ready");
    const shown = app.texts().join("\n");
    expect(shown).toContain("only when you choose");
    expect(shown).toContain("Always allow your Chrome");
    expect(shown).toContain("install Google Chrome");
    expect(shown).not.toContain("browser-use install");
    status = { ...status, ok: true, browser: { name: "Google Chrome", path: "/c" }, problems: [] };
    const asked = () => app.requests().filter((r: any) => r.method === "GET" && r.url.includes("/api/browser")).length;
    const before = asked();
    await app.press("id:onboarding-browser-retry");
    await app.waitUntil(() => asked() > before);
    await app.waitUntil(() => app.texts().includes("ready"));
    expect(app.requests().some((r: any) => r.method !== "GET" && r.url.includes("browser"))).toBe(false);
    await app.press("id:onboarding-next");
    await app.waitFor("id:onboarding-step-timeline");
  });

  test("Settings shows the search service state and follows a background start", async () => {
    const app = await open("./App.tsx", { network: base({ onboarded: true }, { "GET */api/search/service": { body: webSearch.service } }), width: 1280, height: 768 });
    await app.waitFor("id:header");
    await app.keyboard.press("mod+,");
    await app.waitFor("id:settings");
    await app.press("id:section-tools");
    await app.waitFor("id:search-status");
    const shown = app.texts().join("\n");
    expect(shown).toContain("running");
    expect(shown).toContain("http://127.0.0.1:8080");
    expect(shown).toContain("runtime container");
  });
});
