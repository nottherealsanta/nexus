import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";
import imageBackspace from "../interface/scenarios/image-backspace.json";

const session = {
  id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Task", model: "", permission: "ask",
  created: 1, updated: 2, effort: null, agent: "build", parent_id: null, archived: 0, revision: 1, disabled_tools: "[]",
};

const network = (extra: Record<string, unknown> = {}) => ({
  "GET */__nexus/host": { body: { host: "test", canStart: false } },
  "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1 } },
  "GET */api/config": { body: { revision: "test", values: { defaults: { model: "", effort: "", agent: "", permission: "allow" }, tools: { disabled: [] }, ui: { detail: "medium", reduced_motion: false } }, defaults: {}, schema: {}, errors: [] } },
  "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [{ id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 }], sessions: [session], running: [], approvals: [], questions: [], selected: null } },
  "GET */api/event*": { body: 'event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n', headers: { "content-type": "text/event-stream" } },
  "GET */api/provider": { body: [] },
  "GET */api/model/last*": { body: { model: "scripted/m" } },
  "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
  "GET */api/agent*": { body: { agents: [], problems: [] } },
  "GET */api/skill*": { body: { skills: [], problems: [] } },
  "GET */api/mcp*": { body: { servers: [] } },
  "GET */api/session/ses_1/message*": { body: [] },
  "GET */api/session/ses_1/snapshot": { body: null },
  "GET */api/session/ses_1/context*": { body: { used: 0, window: null, exact: false } },
  "GET */api/session/ses_1/turn*": { body: { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } } },
  "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
  "GET */api/session/ses_1/input": { body: { held: false, inputs: [] } },
  "POST */api/session/ses_1/prompt": { status: 202, body: { status: "busy" } },
  "GET */api/session/*": { body: session },
  ...extra,
});

async function openComposer() {
  const app = await open("./ComposerFixture.tsx", { network: network(), width: 1024, height: 768, platform: "web" });
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  await app.waitFor("id:composer-input");
  return app;
}

describe("image backspace", () => {
  test("backspace immediately after a pasted image marker removes the whole marker and matching attachment", async () => {
    const app = await openComposer();
    const { before, between, after, first, second } = imageBackspace;

    await app.type("id:composer-input", before);
    await app.paste("id:composer-input", { files: ["./fixtures/clipboard.png"] });
    await app.waitUntil(() => app.value("id:composer-input") === `${before}${first}`);

    await app.type("id:composer-input", between);
    await app.paste("id:composer-input", { files: ["./fixtures/clipboard.png"] });
    await app.waitUntil(() => app.value("id:composer-input") === `${before}${first}${between}${second}`);

    await app.type("id:composer-input", after);
    await app.waitUntil(() => app.value("id:composer-input") === `${before}${first}${between}${second}${after}`);
    await app.waitFor("id:composer-image-2");

    // Move the caret immediately after the second marker (before `after`), then press Backspace once.
    for (let i = 0; i < after.length; i++) await app.keyboard.press("left");
    await app.keyboard.press("backspace");

    await app.waitUntil(() => app.value("id:composer-input") === `${before}${first}${between}${after}`);
    expect(app.value("id:composer-input")).toBe(`${before}${first}${between}${after}`);
    expect(app.shows("id:composer-image-1")).toBe(true);
    expect(app.shows("id:composer-image-2")).toBe(false);
    expect(app.shows("id:image-previews")).toBe(true);

    // Ordinary backspace still deletes one character of `between`, and typing works at the caret.
    await app.keyboard.press("backspace");
    await app.waitUntil(() => app.value("id:composer-input") === `${before}${first}${between.slice(0, -1)}${after}`);
    await app.keyboard.press("x");
    await app.waitUntil(() => app.value("id:composer-input") === `${before}${first}${between.slice(0, -1)}x${after}`);

    // Sending submits only the remaining Image A attachment and the edited text.
    await app.submit("id:composer-input");
    await app.waitUntil(() => app.requests().some((r) => r.method === "POST" && r.url.endsWith("/prompt")));
    const req = app.requests().find((r) => r.method === "POST" && r.url.endsWith("/prompt"))!;
    const body = JSON.parse(req.body!);
    expect(body.text).toBe(`${before}${first}${between.slice(0, -1)}x${after}`);
    expect(body.images.length).toBe(1);
    expect(body.images[0].name).toBe("Image A");
  });

  test("backspace immediately after the first image marker removes Image A and renumbers Image B to Image A", async () => {
    const app = await openComposer();
    const { before, between, after, first, second } = imageBackspace;

    await app.type("id:composer-input", before);
    await app.paste("id:composer-input", { files: ["./fixtures/clipboard.png"] });
    await app.waitUntil(() => app.value("id:composer-input") === `${before}${first}`);

    await app.type("id:composer-input", between);
    await app.paste("id:composer-input", { files: ["./fixtures/clipboard.png"] });
    await app.waitUntil(() => app.value("id:composer-input") === `${before}${first}${between}${second}`);

    await app.type("id:composer-input", after);
    await app.waitUntil(() => app.value("id:composer-input") === `${before}${first}${between}${second}${after}`);
    await app.waitFor("id:composer-image-2");

    // Move the caret immediately after the first marker (`before + first`).
    const back = (between + second + after).length;
    for (let i = 0; i < back; i++) await app.keyboard.press("left");
    await app.keyboard.press("backspace");

    await app.waitUntil(() => app.value("id:composer-input") === `${before}${between}${first}${after}`);
    expect(app.value("id:composer-input")).toBe(`${before}${between}${first}${after}`);
    expect(app.shows("id:composer-image-1")).toBe(false);
    expect(app.shows("id:composer-image-2")).toBe(true);
    expect(app.texts()).toContain("Image A");
    expect(app.texts()).not.toContain("Image B");
  });
});
