import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";
import usageScenario from "../interface/scenarios/provider-usage.json";

const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const session = {
  id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Refactor loader", model: "",
  permission: "ask", created: 1, updated: 2, effort: null, agent: "build", parent_id: null, archived: 0,
  revision: 1, disabled_tools: "[]",
};
const network = (extra: Record<string, unknown> = {}) => ({
  "GET */__nexus/host": { body: { host: "test", canStart: false } },
  "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1 } },
  "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [project], sessions: [session], running: [], approvals: [], questions: [], selected: null } },
  "GET */api/event*": { body: 'event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n', headers: { "content-type": "text/event-stream" } },
  "GET */api/provider": { body: [] },
  "GET */api/config": { body: { revision: "test", values: { defaults: { model: "", effort: "", agent: "", permission: "allow" }, tools: { disabled: [] }, ui: { detail: "medium", reduced_motion: false } }, defaults: {}, schema: {}, errors: [] } },
  "GET */api/model/last*": { body: { model: "scripted/m" } },
  "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
  "GET */api/agent*": { body: { agents: [], problems: [] } },
  "GET */api/skill*": { body: { skills: [], problems: [] } },
  "GET */api/mcp*": { body: { servers: [] } },
  "GET */api/session/*": { body: session },
  ...extra,
});

describe("provider usage", () => {
  test("hides only the requested rows from saved provider usage", async () => {
    const app = await open("./App.tsx", {
      network: network({ "GET */api/usage": { body: usageScenario } }),
      width: 1024, height: 768, platform: "web",
    });
    await app.waitFor("id:rail-project-prj_1");
    await app.keyboard.press("mod+shift+u");
    await app.waitFor("text:Other Copilot note");
    const shown = app.texts().join("\n");
    for (const text of ["Window", "Progress", "Left", "Reserve", "Expires", "━━╴───────", "76%", "90%", "Other xAI note", "Other Copilot note", "Prepaid credits: $1.00"]) expect(shown.includes(text)).toBe(true);
    for (const text of ["Limit reached:", "of credits", "225 of 300 left", "Prepaid credits: $2.50", "AI credits used this period: 10", "Chat: unlimited", "Completions: unlimited"]) expect(shown.includes(text)).toBe(false);
  });

  test("lists every connected provider, including those without plan limits", async () => {
    const app = await open("./App.tsx", {
      network: network({
        "GET */api/usage": { body: { fetched: 1, providers: [
          { id: "codex", label: "ChatGPT (Codex)", plan: "Plus", notes: [], error: null,
            windows: [{ label: "5-hour", used_percent: 42, resets_at: null }] },
          { id: "openai", label: "OpenAI (API key)", plan: "", notes: ["No plan limits; token usage is in the session totals."], error: null, windows: [] },
        ] } },
        "POST */api/usage": { body: { fetched: 2, providers: [
          { id: "codex", label: "ChatGPT (Codex)", windows: [{ label: "5-hour", used_percent: 55 }] },
        ] } },
      }),
      width: 1024, height: 768, platform: "web",
    });
    await app.waitFor("id:rail-project-prj_1");
    await app.keyboard.press("mod+shift+u");
    await app.waitFor("id:usage");
    const shown = app.texts().join("\n");
    expect(shown.includes("Provider usage")).toBe(true);
    expect(shown.includes("ChatGPT (Codex)") && shown.includes("58%")).toBe(true);
    expect(shown.includes("OpenAI (API key)")).toBe(true);
    expect(shown.includes("No plan limits; token usage is in the session totals.")).toBe(true);
    await app.press("id:usage-refresh");
    await app.waitFor("text:45%");
    await app.keyboard.press("escape");
    expect(app.shows("id:usage")).toBe(false);
  });

  test("names the empty state when no provider is connected", async () => {
    const app = await open("./App.tsx", {
      network: network({ "GET */api/usage": { body: { fetched: 1, providers: [] } } }),
      width: 1024, height: 768, platform: "web",
    });
    await app.waitFor("id:rail-project-prj_1");
    await app.keyboard.press("mod+shift+u");
    await app.waitFor("id:usage");
    expect(app.texts().join("\n").includes("No provider is connected.")).toBe(true);
  });
});

describe("provider usage links, reset credits and rail preview", () => {
  const now = () => Date.now() / 1000;
  const data = () => ({ fetched: now(), providers: [
    { id: "codex", label: "ChatGPT (Codex)", plan: "Plus", notes: ["Other Codex note"], dashboard_url: "https://chatgpt.com/codex/settings/usage",
      reset_credits: { available: 2, expires_at: [now() + 3 * 86400 + 4 * 3600 + 120, now() + 9 * 86400] },
      windows: [{ label: "5-hour", used_percent: 0, kind: "five_hour" }, { label: "Weekly", used_percent: 84, kind: "weekly" }] },
    { id: "claude", label: "Claude", windows: [{ label: "5-hour session", used_percent: 0, kind: "five_hour" }, { label: "Weekly (all models)", used_percent: 23, kind: "weekly" }, { label: "Weekly (Breakdown)", kind: "other" }] },
    { id: "copilot", label: "Copilot", windows: [{ label: "Premium requests (monthly)", used_percent: 7.4, kind: "monthly" }] },
    { id: "bad", label: "Unavailable", error: "timed out", windows: [] },
  ] });
  const launch = () => open("./App.tsx", { network: network({ "GET */api/usage": { body: data() } }), width: 1024, height: 768, platform: "web" });

  test("hides Codex notes and the breakdown row, links reset credits", async () => {
    const app = await launch();
    await app.waitFor("id:rail-project-prj_1");
    await app.keyboard.press("mod+shift+u");
    await app.waitFor("id:usage-resets-codex");
    const shown = app.texts().join("\n");
    expect(shown.includes("Other Codex note")).toBe(false);
    expect(shown.includes("Breakdown")).toBe(false);
    expect(shown.includes("Weekly (all models)")).toBe(true);
    await app.screenshot(`/tmp/usage-shots/nsh-usage-modal.png`);
    expect(/Limit resets\s+2 available · expires 3d 4h \+1/.test(shown)).toBe(true);
    await app.press("id:usage-resets-codex");
    await app.press("id:usage-link-codex");
    expect(app.openedUrls()).toEqual(["https://chatgpt.com/codex/settings/usage", "https://chatgpt.com/codex/settings/usage"]);
    expect(shown.includes("usage-link-claude")).toBe(false);
  });

  test("rail Usage button sits above Add project, previews on hover and opens the modal", async () => {
    const app = await launch();
    await app.waitFor("id:rail-usage");
    const usage = app.layout("id:rail-usage")!, add = app.layout("id:rail-add-project")!;
    expect(usage.y + usage.height <= add.y).toBe(true);
    await app.hover("id:rail-usage");
    await app.waitFor("id:rail-usage-codex");
    const shown = app.texts().join("\n");
    expect(shown).toContain("5h 100% · wk 16% · 2 resets");
    expect(shown).toContain("5h 100% · wk 77%");
    expect(shown).toContain("mo 92.6%");
    expect(shown).toContain("timed out");
    await app.screenshot(`/tmp/usage-shots/nsh-rail-usage-hover.png`);
    expect(app.requests().filter((r) => r.method === "POST" && r.url.includes("/api/usage")).length).toBe(0);
    await app.press("id:rail-usage");
    await app.waitFor("id:usage");
  });
});
