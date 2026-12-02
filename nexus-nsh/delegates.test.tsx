// An orchestrating agent's delegates with no model run on its model: Settings > Agents and the agent picker warn
// (docs/agents.md). The TUI pins the same wording in tests/behaviour.rs.
import { describe, expect, open, test } from "nsh/test";
import { delegateHint, delegateWarnings, unsetDelegates } from "./src/delegates";

const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const connected = 'event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n';
const child = (name: string, model = "") => ({ name, mode: "subagent", source: "builtin", description: name, tools: [],
  subagent: { pool: [], fallbacks: [], efforts: {}, effective: model ? { model, source: "agent" } : { model: "", source: "parent" } } });
const agents = [
  { ...child("build"), mode: "all" },
  { name: "orchestrate", mode: "primary", source: "builtin", description: "Coordinates", tools: [], delegates: ["scout", "quick", "build"] },
  child("quick", "codex/small"),
  child("scout"),
];
const values = { defaults: {}, agents: { models: { build: ["codex/gpt-5"] }, fallbacks: {}, efforts: {} }, tools: { disabled: [] }, ui: { detail: "medium", reduced_motion: true, onboarded: true } };
const config = { revision: "t", values, defaults: {}, schema: {}, errors: [] };
const WARNING = "orchestrate hands work to subagents with no model set (scout), so they run on orchestrate's own model. Choose cheaper models for them below.";

describe("unset delegates", () => {
  test("a pool or an agent-file model counts as set", () => {
    expect(unsetDelegates(agents[1], agents, config)).toEqual(["scout"]);
    expect(unsetDelegates(agents[0], agents, config)).toEqual([]);
    expect(delegateWarnings(agents, config)).toEqual([WARNING]);
    expect(delegateHint(agents[1], agents, config)).toBe("no model: scout would use its model");
    const all = { values: { agents: { models: { build: ["codex/gpt-5"], scout: ["codex/small"] } } } };
    expect(delegateWarnings(agents, all)).toEqual([]);
    expect(delegateHint(agents[1], agents, all)).toBe("");
  });

  test("Settings > Agents shows the warning", async () => {
    const app = await open("./App.tsx", {
      network: {
        "GET */__nexus/host": { body: { host: "test", canStart: false } },
        "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1, home: "/work/home" } },
        "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [project], sessions: [], running: [], approvals: [], questions: [], selected: null } },
        "GET */api/event*": { body: connected, headers: { "content-type": "text/event-stream" } },
        "GET */api/provider": { body: [{ id: "codex", label: "Codex", connected: true, verified: true, methods: ["browser"] }] },
        "GET */api/config": { body: config },
        "GET */api/model/last*": { body: { model: "scripted/m" } },
        "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
        "GET */api/agent*": { body: { agents, problems: [] } },
        "GET */api/skill*": { body: { skills: [], problems: [] } },
        "GET */api/mcp*": { body: { servers: [] } },
      },
      width: 1024, height: 768, platform: "web",
    });
    await app.waitFor("id:header");
    await app.press("id:rail-settings");
    await app.waitFor("id:settings");
    await app.press("id:section-agents");
    await app.waitFor("id:agent-delegates-warning");
    expect(app.texts().join("\n")).toContain(WARNING);
  });
});
