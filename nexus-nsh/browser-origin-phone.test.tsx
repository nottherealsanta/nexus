// Plan 62.5 on the phone: a browser extension comment is a user message, labelled `via Browser` in
// the details a long press reveals (the phone hides message meta until then).
import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";

const session = { id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Flights", model: "", permission: "ask", created: 1, updated: 2, effort: null, agent: "build", parent_id: null, archived: 0, revision: 1, disabled_tools: "[]", status: "idle" };
const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const connected = `event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n`;
const crop = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAGAAAAA8CAIAAAAWtijjAAAA0UlEQVR42u3YsQ3CQAyG0YzDTJkpM7EQSxCJmkj4XITfz3J517zO3/Yyl7MhAAQIECBAgAABMj8B7cfz3Md+XOznzbf9r78VoDk6FaBROs1AeTrngzagSJ02oFSdHqBgnQagbJ1VoHidJaAJOnWgITpFoDk6FaBROs1AkVdIG1DqjdYDFHzBNgBl3/erQPH1YwloQhuqAw0pZ5q0Jq1Ja9KatCatSWvSmrQmrUlr0pq0Jq1Ja9KatCatSWvSmrQmfdsmbQABAgQIECBAgACZi3kDZWllFZo/zlQAAAAASUVORK5CYII=";
const comment = { id: "msg_b", session_id: "ses_1", seq: 1, role: "user", origin: "browser", created: 3,
  parts: [
    { type: "text", text: "Browser comment on https://example.test/flights:\n1. #book — button \"Book\": make this cheaper" },
    { type: "image", data_url: crop, name: "browser-crop.png" },
  ] };

function network(extra: Record<string, unknown> = {}) {
  return {
    "GET */__nexus/host": { body: { host: "test", canStart: false } },
    "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1 } },
    "GET */api/config": { body: { revision: "t", values: { defaults: { model: "", effort: "", agent: "", permission: "ask" }, tools: { disabled: [] }, ui: { detail: "medium", reduced_motion: true } }, defaults: {}, schema: {}, errors: [] } },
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
    "GET */api/search*": { body: { hits: [] } },
    "GET */api/session/ses_1/message*": { body: [comment] },
    "GET */api/session/ses_1/snapshot": { body: null },
    "GET */api/session/ses_1/turn*": { body: { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } } },
    "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
    "GET */api/session/ses_1/input": { body: { held: false, inputs: [] } },
    "GET */api/session/ses_1/browser": { body: { browsers: ["nexus"], chrome_granted: false } },
    "GET */api/session/*": { body: session },
    "GET */api/browser/tabs": { body: { tabs: [] } },
    "GET */api/browser": { body: { ok: true, window: "minimized", extension: true } },
    ...extra,
  } as Record<string, any>;
}

describe("plan 62.5 via Browser on the phone", () => {
  test("labelled parts are inline and not expandable", async () => {
    const labelled = { ...comment, parts: [
      { type: "text", text: "what is this? " },
      { type: "text", text: "hidden selector details", collapsed: true, label: "element: p#mwWg" },
      { type: "text", text: " next" },
    ] };
    const app = await open("./App.tsx", { network: network({ "GET */api/session/ses_1/message*": { body: [labelled] } }), width: 390, height: 844, platform: "ios", storage: { "nexus.core": "http://nexus.invalid:4747" } });
    await app.waitFor("id:splash", { state: "gone" });
    await app.press("id:session-ses_1");
    await app.waitFor("id:msg-user");
    expect(app.texts().join("\n")).toContain("what is this? [element: p#mwWg] next");
    expect(app.texts().join("\n")).not.toContain("hidden selector details");
    expect(app.shows("id:user-chip-1-1")).toBe(false);
  });
  test("a browser comment says via Browser after a long press", async () => {
    const app = await open("./App.tsx", {
      network: network(),
      width: 390, height: 844, platform: "ios", storage: { "nexus.core": "http://nexus.invalid:4747" },
    });
    await app.waitFor("id:splash", { state: "gone" });
    await app.press("id:session-ses_1");
    await app.waitFor("id:msg-user");
    expect(app.texts().join("\n")).not.toContain("via Browser");
    await app.longPress("id:msg-user");
    await app.waitFor("id:user-details-1");
    expect(app.texts().join("\n")).toContain("via Browser");
  });
});
