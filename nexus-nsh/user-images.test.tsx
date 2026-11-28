// A user's image is stored by reference (API 1.7): the timeline fetches its artifact once, then shows it.
import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";

const connected = `event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n`;
const session = { id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Look at this", model: "", permission: "ask", created: 1, updated: 2, effort: null, agent: "build", parent_id: null, archived: 0, revision: 1, disabled_tools: "[]" };
const snapshot = {
  watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" },
  projects: [{ id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 }],
  sessions: [session], running: [], approvals: [], questions: [], selected: null,
};
const messages = [
  { id: "m1", session_id: "ses_1", seq: 1, role: "user", created: 1, parts: [
    { type: "text", text: "what is this?" }, { type: "text", text: "[Image A]" },
    { type: "image", name: "shot.png", artifact: "art_1", mime: "image/png" },
  ] },
];
const turns = { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } };
const network = {
  "GET */__nexus/host": { body: { host: "test", canStart: false } },
  "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1, api_version: { major: 1, minor: 7 } } },
  "GET */api/snapshot*": { body: snapshot },
  "GET */api/event*": { body: connected, headers: { "content-type": "text/event-stream" } },
  "GET */api/provider": { body: [] },
  "GET */api/config": { body: { revision: "test", values: { defaults: { model: "", effort: "", agent: "", permission: "allow" }, tools: { disabled: [] }, ui: { detail: "medium", reduced_motion: false } }, defaults: {}, schema: {}, errors: [] } },
  "GET */api/session/*/context*": { body: { used: 0, window: null, exact: false } },
  "GET */api/model/last*": { body: { model: "scripted/m" } },
  "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
  "GET */api/agent*": { body: { agents: [], problems: [] } },
  "GET */api/skill*": { body: { skills: [], problems: [] } },
  "GET */api/mcp*": { body: { servers: [] } },
  "GET */api/artifact/art_1": { body: "png bytes", headers: { "content-type": "image/png" } },
  "GET */api/session/ses_1/open*": { body: { session, starting: null, messages, messages_more: false, oldest_seq: 1,
    turns: [], turns_more_before: false, floor: null, usage: { since: null, models: {} } } },
  "GET */api/session/ses_1/message*": { body: messages },
  "GET */api/session/ses_1/snapshot": { body: null },
  "GET */api/session/ses_1/turn*": { body: turns },
  "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
  "GET */api/session/*": { body: session },
};

describe("Stored user images", () => {
  test("a stored image is fetched once by its artifact and then opens", async () => {
    const app = await open("./App.tsx", { network, width: 1024, height: 768, platform: "web" });
    await app.waitFor("text:Look at this");
    await app.press("id:session-ses_1");
    await app.waitFor("id:user-image-1-0");
    const fetches = () => app.requests().filter((r) => r.method === "GET" && r.url.includes("/api/artifact/art_1"));
    await app.waitUntil(() => fetches().length > 0);
    await app.press("id:user-image-1-0");
    await app.waitFor("id:image-preview");
    expect(fetches().length).toBe(1);
  });
});
