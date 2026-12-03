import { expect, test } from "nsh/test";
import { open } from "./open-bundle";

// The composer's live dictation preview stacks one Text per logical line over a hidden textarea. Every
// line, blank one and soft-wrapped continuation must use the composer's 16/24 metric: a hard-newline
// line must start exactly where the previous line (however many visual rows it wrapped to) ends.
const LINE = 24;
const session = { id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Voice transcript", model: "scripted/m", permission: "allow", created: 1, updated: 2, agent: "build", parent_id: null, archived: 0, revision: 1, disabled_tools: "[]" };
const network = {
  "GET */__nexus/host": { body: { host: "test", canStart: false } },
  "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1 } },
  "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [{ id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 }], sessions: [session], running: [], approvals: [], questions: [], selected: null } },
  "GET */api/event*": { body: 'event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n', headers: { "content-type": "text/event-stream" } },
  "GET */api/provider": { body: [] },
  "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
  "GET */api/agent*": { body: { agents: [], problems: [] } },
  "GET */api/skill*": { body: { skills: [], problems: [] } },
  "GET */api/mcp*": { body: { servers: [] } },
  "GET */api/session/ses_1/open*": { body: { session, starting: null, messages_more: false, oldest_seq: 1, turns: [], turns_more_before: false, floor: null, usage: { since: null, models: {} }, approvals: [], questions: [], messages: [] } },
  "GET */api/session/ses_1/message*": { body: [] },
  "GET */api/session/ses_1/snapshot": { body: null },
  "GET */api/session/ses_1/input": { body: { held: false, inputs: [] } },
  "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
  "GET */api/session/ses_1/turn*": { body: { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } } },
  "GET */api/session/*": { body: session },
  "POST */api/session/ses_1/prompt": { body: {} },
};

test("dictation preview keeps one line spacing across wraps, hard newlines and the notice blank line", async () => {
  const app = await open("./VoiceTranscriptFixture.tsx", { network, width: 1280, height: 900, platform: "web", colorScheme: "dark" });
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  await app.waitFor("id:composer-input");
  const body = "redesign how settings looks on both the clients it should look clear and you can have a lot of spacing um every detail should be clear and have uh notes on there";
  await app.paste("id:composer-input", { text: `[Voice transcript — may contain errors.]\n\n${body}\n` });
  await app.paste("id:composer-input", { text: "[start voice]" });
  await app.waitFor("id:dictation-preview");

  const line = (n: number) => app.layout(`id:dictation-preview-line-${n}`)!;
  const notice = line(0), blank = line(1), wrapped = line(2), typed = line(3);

  // The notice, the blank line it leaves and the next line are all one line apart.
  expect(blank.y - notice.y).toBe(LINE);
  expect(blank.height).toBe(LINE);
  expect(wrapped.y - blank.y).toBe(LINE);
  // A soft-wrapped line grows by whole lines...
  expect(wrapped.height).toBeGreaterThan(LINE);
  expect(wrapped.height % LINE).toBe(0);
  // ...and the hard newline after it starts exactly at its end, on one line of its own.
  expect(typed.y).toBe(wrapped.y + wrapped.height);
  expect(typed.height).toBe(LINE);
  await app.screenshot("/tmp/nexus-composer-line-spacing-after.png");
});
