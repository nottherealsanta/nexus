import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";

const session = {
  id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Main work", model: "", permission: "ask",
  created: 1, updated: 2, effort: null, agent: "build", parent_id: null, archived: 0, revision: 1, disabled_tools: "[]",
};
const run = { ...session, id: "ses_run", title: "Automation run", launched_by: "automation", created: 3, updated: 4,
  automation: { id: "prj_1:triage", name: "triage", firing_id: "fir_2", stopped: null } };
const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const triage = {
  id: "prj_1:triage", name: "triage", scope: "project", project_id: "prj_1",
  path: "/work/demo/.nexus/automations/triage.md", description: "Triage new tickets",
  schedule: "every 30m", agent: "build", model: null, run_in: "checkout", enabled: true,
  condition: { kind: "mcp", summary: "tickets/search: $.issues[*]", mcp: "tickets/search" },
  repeat: "new", batch: "one", limits: { steps: 200, minutes: 30, tokens: 0 },
  paused: false, next_due: null, error: null, running: false, active: true,
  last: { id: "fir_2", status: "started", reason: null, started: 200, finished: 201, sessions: ["ses_run"], trigger: "manual" },
};
const broken = {
  id: "prj_1:broken", name: "broken", scope: "project", project_id: "prj_1",
  path: "/work/demo/.nexus/automations/broken.md", error: "missing frontmatter (--- ... ---)",
  paused: false, next_due: null, running: false, last: null,
};
const firings = [
  { id: "fir_2", status: "started", reason: null, started: 200, trigger: "manual", sessions: ["ses_run"],
    data: { matched: 3, new: 1, matches: [{ key: "PROJ-1" }],
      check: { model: "copilot/luna", input: "Is a ticket assigned?", answer: "{\"pass\": true}" } } },
  { id: "fir_1", status: "skipped", reason: "nothing new since the last run", started: 100, trigger: "schedule", sessions: [],
    data: { matched: 2, new: 0 } },
];
const network = (extra: Record<string, unknown> = {}) => ({
  "GET */__nexus/host": { body: { host: "test", canStart: false } },
  "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1 } },
  "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [project], sessions: [session, run], running: [], approvals: [], questions: [], selected: null } },
  "GET */api/event*": { body: 'event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n', headers: { "content-type": "text/event-stream" } },
  "GET */api/provider": { body: [] },
  "GET */api/model/last*": { body: { model: "scripted/m" } },
  "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
  "GET */api/agent*": { body: { agents: [], problems: [] } },
  "GET */api/skill*": { body: { skills: [], problems: [] } },
  "GET */api/mcp*": { body: { servers: [] } },
  "GET */api/kernel*": { body: [] },
  "GET */api/bash*": { body: [] },
  "GET */api/terminal*": { body: [] },
  "GET */api/automation/prj_1%3Atriage": { body: { ...triage, content: "---\nevery: 30m\n---\nTriage", firings } },
  "GET */api/automation/*": { body: { ...broken, content: null, firings: [] } },
  "GET */api/automation*": { body: { automations: [triage, broken] } },
  "GET */api/session/ses_1/message*": { body: [] },
  "GET */api/session/ses_1/snapshot": { body: null },
  "GET */api/session/ses_1/turn*": { body: { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } } },
  "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
  "GET */api/session/*": { body: session },
  ...extra,
});

async function openList(app: any) {
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  await app.type("id:composer-input", "/automations");
  await app.press("id:send");
  await app.waitFor("id:automation-prj_1:triage");
}

describe("automations", () => {
  test("the list shows schedules, last results and broken files, with the TUI's hints", async () => {
    const app = await open("./App.tsx", { network: network(), width: 1280, height: 900, platform: "web" });
    await openList(app);
    const shown = app.texts().join("\n");
    expect(shown).toContain("Automations · This project");
    expect(shown).toContain("every 30m");
    expect(shown).toContain("last started");
    expect(shown).toContain("missing frontmatter");
    expect(shown).toContain("a all projects");
    expect(shown.includes("e edit")).toBe(false);
    expect(app.shows("id:automation-run-prj_1:broken")).toBe(false);
  });

  test("details show each check's condition result and the model's check", async () => {
    const app = await open("./App.tsx", { network: network(), width: 1280, height: 900, platform: "web" });
    await openList(app);
    await app.press("id:automation-prj_1:triage-toggle");
    await app.waitUntil(() => app.texts().join("\n").includes("3 matched · 1 new: PROJ-1"));
    const shown = app.texts().join("\n");
    expect(shown).toContain("2 matched · 0 new");
    expect(shown).toContain("(run now)");
    expect(shown).toContain("Last plain-words check by copilot/luna:");
    expect(shown).toContain("Is a ticket assigned?");
    expect(shown).toContain("e edit");
    expect(shown).toContain("d delete");
  });

  test("Run checks now and d deletes only after the confirmation", async () => {
    const posts: string[] = [], deletes: string[] = [];
    const app = await open("./App.tsx", {
      network: network({
        "POST */api/automation/*": (req: any) => { posts.push(String(req.url)); return { body: { status: "skipped", reason: "the condition did not hold", sessions: [] } }; },
        "DELETE */api/automation/*": (req: any) => { deletes.push(String(req.url)); return { body: { ok: true } }; },
      }),
      width: 1280, height: 900, platform: "web",
    });
    await openList(app);
    await app.press("id:automation-run-prj_1:triage");
    await app.waitUntil(() => posts.some((u) => u.endsWith("/api/automation/prj_1%3Atriage/run")));
    await app.press("id:automation-prj_1:triage-toggle");
    await app.keyboard.press("d");
    await app.waitFor("text:Delete automation");
    expect(deletes.length).toBe(0);
    await app.press("text:Delete");
    await app.waitUntil(() => deletes.length === 1);
    expect(deletes[0]).toContain("/api/automation/prj_1%3Atriage");
  });

  test("an automation's notification is a toast whose detail goes to the run", async () => {
    const event = { id: 1, type: "automation.notified", session_id: null, cursor: "log_t:1", data: {
      id: "prj_1:triage", name: "triage", firing_id: "fir_2", session: "ses_1", source: "agent", level: "warning",
      title: "triage", message: "Two tickets need you.", created: 1 } };
    const stream = 'event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n'
      + `event: automation.notified\ndata: ${JSON.stringify(event)}\n\n`;
    const app = await open("./App.tsx", {
      network: network({ "GET */api/event*": { body: stream, headers: { "content-type": "text/event-stream" } } }),
      width: 1280, height: 900, platform: "web",
    });
    await app.waitFor("text:Two tickets need you.");
    await app.press("id:toast-open");
    await app.waitFor("id:alert-detail-session");
    expect(app.texts().join("\n")).toContain("enter go to session");
    const before = app.requests().length;
    await app.press("id:alert-detail-session");
    await app.waitUntil(() => !app.shows("id:alert-detail"));
    await app.waitUntil(() => app.requests().slice(before).some((r) => r.url.includes("/api/session/ses_1")));
  });

  test("a finished automation run is not in the session list by default", async () => {
    const app = await open("./App.tsx", { network: network(), width: 1280, height: 900, platform: "web" });
    await app.waitFor("id:session-ses_1");
    expect(app.shows("id:session-ses_run")).toBe(false);
  });
});
