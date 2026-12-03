import { describe, expect, open, test } from "nsh/test";

const base = { model: "", permission: "ask", created: 1, effort: null, agent: "build", parent_id: null, archived: 0, revision: 1, disabled_tools: "[]" };
const mk = (id: string, directory: string, last_user_message_at: number, extra: object = {}) => ({ ...base, id, project_id: "prj_1", directory, title: `Title ${id}`, updated: 100 - last_user_message_at, last_user_message_at, ...extra });
const network = (sessions: any[]) => ({
  "GET */__nexus/host": { body: { host: "test", canStart: false } },
  "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1 } },
  "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [{ id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 }], sessions, running: [], approvals: [], questions: [], selected: null } },
  "GET */api/event*": { body: 'event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n', headers: { "content-type": "text/event-stream" } },
  "GET */api/project/prj_1/worktrees": { body: { worktrees: [
    { path: "/work/demo", branch: "main", main: true },
    { path: "/work/demo-a", branch: "feature-a", main: false },
    { path: "/work/demo-b", branch: "feature-b", main: false },
    { path: "/work/demo-detached", branch: null, main: false },
  ] } },
  "GET */api/provider": { body: [] },
  "GET */api/model/last*": { body: { model: "scripted/m" } },
  "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
  "GET */api/agent*": { body: { agents: [], problems: [] } },
  "GET */api/skill*": { body: { skills: [], problems: [] } },
  "GET */api/mcp*": { body: { servers: [] } },
});

describe("flat worktree sessions list", () => {
  test("orders by latest user message across worktrees and labels each row", async () => {
    const sessions = [mk("s_main", "/work/demo", 8), mk("s_a1", "/work/demo-a", 10), mk("s_a2", "/work/demo-a/subdir", 6), mk("s_b1", "/work/demo-b", 9), mk("s_detached", "/work/demo-detached", 7), mk("s_child", "/work/demo-b", 11, { parent_id: "s_b1" })];
    const app = await open("./App.tsx", { network: network(sessions), width: 1024, height: 768, platform: "web" });
    await app.waitFor("id:session-place-s_detached");
    const texts = app.texts();
    const order = ["s_a1", "s_b1", "s_main", "s_detached", "s_a2"].map((id) => texts.indexOf(`Title ${id}`));
    expect(order.every((n) => n >= 0)).toBe(true);
    expect(order.every((n, i) => i === 0 || n > order[i - 1])).toBe(true);
    expect(app.shows("id:session-worktree-group")).toBe(false);
    expect(app.shows("id:session-s_child")).toBe(false);
    expect(texts.filter((t) => t === "⌥ feature-a").length).toBe(2);
    expect(texts.filter((t) => t === "⌥ feature-b").length).toBe(1);
    expect(texts.filter((t) => t === "⌥ demo-detached").length).toBe(1);
    for (const id of ["s_a1", "s_a2", "s_b1", "s_detached"]) expect(app.shows(`id:session-place-${id}`)).toBe(true);
  });

  test("active sessions precede archived sessions, each section ordered by latest user message", async () => {
    const sessions = [mk("s_main", "/work/demo", 8), mk("s_a1", "/work/demo-a", 10), mk("s_a2", "/work/demo-a", 12, { archived: 1 }), mk("s_b1", "/work/demo-b", 11, { archived: 1 })];
    const app = await open("./App.tsx", { network: network(sessions), width: 1024, height: 768, platform: "web" });
    await app.waitFor("id:session-s_a1");
    await app.press("id:chip-archived");
    await app.waitFor("id:session-place-s_b1");
    const texts = app.texts();
    const order = ["s_a1", "s_main", "s_a2", "s_b1"].map((id) => texts.indexOf(`Title ${id}`));
    expect(order.every((n) => n >= 0)).toBe(true);
    expect(order.every((n, i) => i === 0 || n > order[i - 1])).toBe(true);
    expect(app.shows("id:session-archived-rule")).toBe(true);
    expect(app.shows("id:session-worktree-group")).toBe(false);
  });
});
