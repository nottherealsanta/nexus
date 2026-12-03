// A Core daemon running code older than the checkout says so in the banner, with a
// Restart action; running turns are interrupted only after the confirmation.
import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";

const connected = `event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n`;
const session = { id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Refactor loader", model: "", permission: "ask", created: 1, updated: 2, effort: null, agent: "build", parent_id: null, archived: 0, revision: 1, disabled_tools: "[]" };
const emptyTurns = { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } };

function network(running: object[] = []) {
  const snapshot = {
    watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" },
    projects: [{ id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 }],
    sessions: [session], running, approvals: [], questions: [], selected: null,
  };
  return {
    "GET */__nexus/host": { body: { host: "test", canStart: false } },
    "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1, code: "running", code_disk: "disk", stale: true } },
    "GET */api/snapshot*": { body: snapshot },
    "GET */api/event*": { body: connected, headers: { "content-type": "text/event-stream" } },
    "GET */api/provider": { body: [] },
    "GET */api/model/last*": { body: { model: "scripted/m" } },
    "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
    "GET */api/agent*": { body: { agents: [], problems: [] } },
    "GET */api/skill*": { body: { skills: [], problems: [] } },
    "GET */api/mcp*": { body: { servers: [] } },
    "GET */api/session/ses_1/message*": { body: [] },
    "GET */api/session/ses_1/snapshot": { body: null },
    "GET */api/session/ses_1/context": { body: { used: 0, window: null, exact: false } },
    "GET */api/session/ses_1/turn*": { body: emptyTurns },
    "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
    "GET */api/session/ses_1/input": { body: { held: false, inputs: [] } },
    "GET */api/session/*": { body: session },
    "POST */api/restart": { status: 202, body: { restarting: true, interrupted: running.length } },
  };
}

function restarted(app: { requests(): any[] }) {
  return app.requests().find((r) => r.method === "POST" && r.url.endsWith("/api/restart"));
}

describe("stale Core", () => {
  test("the banner says Core is running old code and offers Restart", async () => {
    const app = await open("./App.tsx", { network: network(), width: 1024, height: 768, platform: "web" });
    await app.waitFor("text:Core is running old code");
    expect(app.shows("id:banner")).toBe(true);
    expect(app.shows("text:Restart")).toBe(true);
    expect(app.texts().join(" ")).toContain("Restart to load the changes on disk");
    expect(app.texts().join(" ")).not.toContain("Core does not report an API version");
  });

  test("Restart without a running turn sends force false and toasts", async () => {
    const app = await open("./App.tsx", { network: network(), width: 1024, height: 768, platform: "web" });
    await app.waitFor("text:Core is running old code");
    await app.press("text:Restart");
    await app.waitUntil(() => !!restarted(app));
    expect(JSON.parse(String(restarted(app).body))).toEqual({ force: false });
    await app.waitFor("text:Restarting Core");
  });

  test("a running turn is interrupted only after the confirmation", async () => {
    const app = await open("./App.tsx", { network: network([{ id: "trn_1", session_id: "ses_1", status: "running" }]), width: 1024, height: 768, platform: "web" });
    await app.waitFor("text:Core is running old code");
    await app.press("text:Restart");
    await app.waitFor("id:confirm-dialog");
    const dialog = app.texts().join("\n");
    expect(dialog).toContain("Restart Core");
    expect(dialog).toContain("interrupts 1 running turn");
    expect(restarted(app)).toBeFalsy();
    await app.press("id:confirm-ok");
    await app.waitUntil(() => !!restarted(app));
    expect(JSON.parse(String(restarted(app).body))).toEqual({ force: true });
  });

  test("a 409 for a turn that started meanwhile asks before forcing", async () => {
    const app = await open("./App.tsx", {
      network: {
        ...network(),
        "POST */api/restart": (req: any) => {
          if (!JSON.parse(String(req.body)).force) return { status: 409, body: { error: "1 turn is running", code: "turns_running", turns: 1 } };
          return { status: 202, body: { restarting: true, interrupted: 1 } };
        },
      },
      width: 1024, height: 768, platform: "web",
    });
    await app.waitFor("text:Core is running old code");
    await app.press("text:Restart");
    await app.waitFor("id:confirm-dialog");
    expect(app.texts().join("\n")).toContain("interrupts 1 running turn");
    await app.press("id:confirm-ok");
    await app.waitUntil(() => app.requests().filter((r) => r.method === "POST" && r.url.endsWith("/api/restart")).length === 2);
    const posts = app.requests().filter((r) => r.method === "POST" && r.url.endsWith("/api/restart"));
    expect(JSON.parse(String(posts[1].body))).toEqual({ force: true });
  });
});
