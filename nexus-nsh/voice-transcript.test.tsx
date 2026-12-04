import { expect, test } from "nsh/test";
import { open } from "./open-bundle";
import { appendTranscript } from "./src/dictation-logic";
import scenario from "../interface/scenarios/voice-transcript.json";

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
  "GET */api/session/ses_1/open*": { body: { session, starting: null, messages_more: false, oldest_seq: 1, turns: [], turns_more_before: false, floor: null, usage: { since: null, models: {} }, approvals: [], questions: [], messages: [{ id: "voice_message", session_id: "ses_1", seq: 1, created: 1, role: "user", parts: [{ type: "text", text: scenario.message }] }] } },
  "GET */api/session/ses_1/message*": { body: [{ id: "voice_message", session_id: "ses_1", seq: 1, created: 1, role: "user", parts: [{ type: "text", text: scenario.message }] }] },
  "GET */api/session/ses_1/snapshot": { body: null },
  "GET */api/session/ses_1/input": { body: { held: false, inputs: [] } },
  "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
  "GET */api/session/ses_1/turn*": { body: { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } } },
  "GET */api/session/*": { body: session },
  "POST */api/session/ses_1/prompt": { body: {} },
};

test("the composer keeps the visible voice notice in the submitted context", async () => {
  const app = await open("./App.tsx", { network, width: 1280, height: 768, platform: "web", colorScheme: "dark" });
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  // Feed the same completed draft produced by the composer's dictation callback.
  await app.paste("id:composer-input", { text: appendTranscript(scenario.typed, scenario.transcript, scenario.minSeconds) });
  await app.waitUntil(() => app.value("id:composer-input") === scenario.message);
  await app.waitUntil(() => app.texts().join(" ").includes(scenario.notice));
  await app.screenshot("/tmp/nexus-voice-transcript-nsh.png");
  await app.submit("id:composer-input");
  await app.waitUntil(() => app.requests().some((r) => r.url.endsWith("/prompt")));
  const sent = app.requests().find((r) => r.url.endsWith("/prompt"))!;
  const body = typeof sent.body === "string" ? JSON.parse(sent.body) : sent.body;
  expect(body.text).toBe(scenario.message);
});

test("a short recording inserts and submits plain text without the voice notice", async () => {
  const short = scenario.shortRecording;
  const app = await open("./App.tsx", { network, width: 1280, height: 768, platform: "web", colorScheme: "dark" });
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  await app.paste("id:composer-input", { text: appendTranscript(short.typed, short.transcript, scenario.minSeconds - 1) });
  await app.waitUntil(() => app.value("id:composer-input") === short.message);
  expect(app.value("id:composer-input")).toBe(short.message);
  await app.submit("id:composer-input");
  await app.waitUntil(() => app.requests().some((r) => r.url.endsWith("/prompt")));
  const sent = app.requests().find((r) => r.url.endsWith("/prompt"))!;
  const body = typeof sent.body === "string" ? JSON.parse(sent.body) : sent.body;
  expect(body.text).toBe(short.message);
});

test("Send finishes dictation and sends the final transcript; Stop keeps it in the draft", async () => {
  const voice = scenario.sendWhileRecording;
  const app = await open("./VoiceTranscriptFixture.tsx", { network: {
    ...network,
    "GET */api/voice": { body: { stt: { state: "loaded" } } },
    "POST */api/voice/stt/prepare": { body: {} },
    "POST */api/voice/transcribe?partial=1": { body: { text: voice.preview } },
    "POST */api/voice/transcribe": { body: { text: voice.transcript }, delay: 500 },
  }, width: 1280, height: 768, platform: "web", colorScheme: "dark" });
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  const prompts = () => app.requests().filter((r) => r.url.endsWith("/prompt"));
  const start = async () => {
    await app.waitFor("id:dictation-start");
    await app.press("id:dictation-start");
    await app.waitFor("id:dictation-preview");
  };
  await start();
  expect(app.value("id:composer-input")).toBe("");
  expect(app.shows("id:send")).toBe(true);
  expect(app.shows("id:dictation-stop")).toBe(true);
  const stopButton = app.layout("id:dictation-stop")!;
  const sendButton = app.layout("id:send")!;
  expect(stopButton.width).toBe(sendButton.width);
  expect(stopButton.height).toBe(sendButton.height);
  expect(app.shows("id:dictation-cancel")).toBe(false);
  const first = app.layout("id:dictation-preview-line-0")!;
  const third = app.layout("id:dictation-preview-line-2")!;
  const fourth = app.layout("id:dictation-preview-line-3")!;
  expect(third.y - first.y >= first.height * 2 - 1).toBe(true);
  expect(fourth.y > third.y).toBe(true);
  await app.screenshot("/tmp/nexus-dictation-send-nsh.png");
  await app.press("id:send");
  expect(prompts().length).toBe(0);
  await app.waitUntil(() => prompts().length === 1);
  const sent = prompts()[0].body;
  expect((typeof sent === "string" ? JSON.parse(sent) : sent).text).toBe(voice.shortMessage);
  await app.waitUntil(() => app.value("id:composer-input") === "");

  await start();
  await app.press("id:dictation-stop");
  await app.waitUntil(() => app.value("id:composer-input") === voice.shortMessage);
  expect(prompts().length).toBe(1);
});

test("typing takes over from inline dictation and keeps the visible words", async () => {
  const app = await open("./VoiceTranscriptFixture.tsx", { network, width: 1280, height: 768, platform: "web", colorScheme: "dark" });
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  await app.waitFor("id:composer-input");
  const takeover = scenario.takeover;
  await app.type("id:composer-input", takeover.draft);
  await app.waitUntil(() => app.value("id:composer-input") === takeover.draft);
  await app.paste("id:composer-input", { text: "[long voice]" });
  await app.waitFor("id:dictation-preview");
  expect(app.shows("id:composer-input-row")).toBe(true);
  expect(app.shows("id:dictation-status")).toBe(false);
  expect(app.shows("id:dictation-level-meter")).toBe(false);
  expect(app.texts().some((text) => text.includes(`${takeover.draft} ${takeover.preview}`))).toBe(true);
  expect(app.texts().join(" ").includes("Pending transcript")).toBe(false);
  expect(app.value("id:composer-input")).toBe(takeover.draft);
  await app.waitUntil(() => {
    const view = app.layout("id:dictation-preview-scroll"), content = app.layout("id:dictation-preview-text");
    return !!view && !!content && Math.abs((content.y + content.height) - (view.y + view.height)) <= 1;
  });
  const viewport = app.layout("id:dictation-preview-scroll")!;
  const paragraph = app.layout("id:dictation-preview-text")!;
  expect(viewport.height <= 220).toBe(true);
  expect(viewport.height > 200).toBe(true);
  expect(paragraph.width <= viewport.width + 1).toBe(true);
  expect(paragraph.height > viewport.height).toBe(true);
  await app.screenshot("/tmp/nexus-dictation-preview.png");
  await app.keyboard.press("escape");
  await app.waitFor("id:dictation-start");
  const longPreview = `${takeover.preview} that wraps across the composer when repeated `.repeat(30) + " " + "unbroken".repeat(160) + " LATESTWORDS";
  expect(app.value("id:composer-input")).toBe(`${scenario.notice}\n\n${takeover.draft} ${longPreview}`);
  await app.paste("id:composer-input", { text: "[start voice]" });
  await app.waitFor("id:dictation-preview");
  await app.keyboard.press(takeover.typed);
  await app.waitFor("id:dictation-start");
  expect(app.shows("id:dictation-preview")).toBe(false);
  expect(app.value("id:composer-input")).toBe(`${scenario.notice}\n\n${takeover.draft} ${longPreview} ${takeover.preview} ${takeover.typed}`);
  await app.screenshot("/tmp/nexus-dictation-typing-nsh.png");
  await app.type("id:composer-input", "yz");
  expect(app.value("id:composer-input")).toBe(`${scenario.notice}\n\n${takeover.draft} ${longPreview} ${takeover.preview} ${takeover.typed}yz`);

  await app.paste("id:composer-input", { text: "[finishing voice]" });
  await app.waitFor("id:dictation-preview");
  await app.paste("id:composer-input", { text: " pasted" });
  await app.waitFor("id:dictation-start");
  expect(app.shows("id:dictation-preview")).toBe(false);
  expect(app.value("id:composer-input")).toBe(`${scenario.notice}\n\n${takeover.draft} ${longPreview} ${takeover.preview} ${takeover.typed}yz ${takeover.preview} pasted`);
});

test("stops and keeps active composer dictation when an ordinary key is pressed", async () => {
  const app = await open("./VoiceTranscriptFixture.tsx", { network, width: 1280, height: 768, platform: "web", colorScheme: "dark" });
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  await app.waitFor("id:composer-input");
  const prompts = () => app.requests().filter((r) => r.url.endsWith("/prompt"));

  const ks = scenario.keyStop;
  await app.type("id:composer-input", ks.draft);
  await app.waitUntil(() => app.value("id:composer-input") === ks.draft);
  await app.paste("id:composer-input", { text: "[start voice]" });
  await app.waitFor("id:dictation-preview");
  await app.keyboard.press(ks.key);
  await app.waitFor("id:dictation-start");
  expect(app.shows("id:dictation-preview")).toBe(false);
  expect(app.value("id:composer-input")).toBe(ks.result);
  expect(prompts().length).toBe(0);
  await app.screenshot("/tmp/nexus-dictation-keystop-nsh.png");

  // Pressing Enter once kept in the draft now submits normally.
  await app.keyboard.press("enter");
  await app.waitUntil(() => prompts().length === 1);
  expect(app.value("id:composer-input")).toBe("");

});

test("Enter finishes active dictation and sends the final transcript once", async () => {
  const voice = scenario.sendWhileRecording;
  const app = await open("./VoiceTranscriptFixture.tsx", { network: {
    ...network,
    "GET */api/voice": { body: { stt: { state: "loaded" } } },
    "POST */api/voice/stt/prepare": { body: {} },
    "POST */api/voice/transcribe?partial=1": { body: { text: voice.preview } },
    "POST */api/voice/transcribe": { body: { text: voice.transcript }, delay: 500 },
  }, width: 1280, height: 768, platform: "web", colorScheme: "dark" });
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  await app.press("id:dictation-start");
  await app.waitFor("id:dictation-preview");
  await app.keyboard.press("enter");
  const prompts = () => app.requests().filter((r) => r.url.endsWith("/prompt"));
  expect(prompts().length).toBe(0);
  await app.waitUntil(() => prompts().length === 1);
  const body = typeof prompts()[0].body === "string" ? JSON.parse(prompts()[0].body as string) : prompts()[0].body;
  expect(body.text).toBe(voice.shortMessage);
  await app.waitUntil(() => app.value("id:composer-input") === "");
});

test("a short recording's kept preview has no voice notice", async () => {
  const app = await open("./VoiceTranscriptFixture.tsx", { network, width: 1280, height: 768, platform: "web", colorScheme: "dark" });
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  await app.waitFor("id:composer-input");
  const takeover = scenario.takeover;
  await app.type("id:composer-input", takeover.draft);
  await app.waitUntil(() => app.value("id:composer-input") === takeover.draft);
  await app.paste("id:composer-input", { text: "[short voice]" });
  await app.waitFor("id:dictation-preview");
  await app.keyboard.press("end");
  await app.waitFor("id:dictation-start");
  expect(app.value("id:composer-input")).toBe(scenario.keyStop.shortResult);
});

test("Enter before a preview arrives sends the final transcript", async () => {
  const voice = scenario.sendWhileRecording;
  const app = await open("./VoiceTranscriptFixture.tsx", { network: {
    ...network,
    "GET */api/voice": { body: { stt: { state: "loaded" } } },
    "POST */api/voice/stt/prepare": { body: {} },
    "POST */api/voice/transcribe?partial=1": { body: { text: "" }, delay: 1000 },
    "POST */api/voice/transcribe": { body: { text: voice.transcript }, delay: 150 },
  }, width: 1280, height: 768, platform: "web", colorScheme: "dark" });
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  await app.waitFor("id:dictation-start");
  await app.press("id:dictation-start");
  await app.waitFor("id:dictation-stop");
  await app.waitUntil(() => app.requests().some((r) => r.url.includes("/api/voice/transcribe?partial=1")));
  await app.keyboard.press("enter");
  await app.waitUntil(() => app.requests().some((r) => r.url.endsWith("/prompt")), { timeout: 8000 });
  const sent = app.requests().filter((r) => r.url.endsWith("/prompt"));
  expect(sent.length).toBe(1);
  expect((typeof sent[0].body === "string" ? JSON.parse(sent[0].body) : sent[0].body).text).toBe(voice.shortMessage);
});

test("early typing before preview finishes finalizes in anchor order and keeps second key", async () => {
  const voice = scenario.sendWhileRecording;
  const app = await open("./VoiceTranscriptFixture.tsx", { network: {
    ...network,
    "GET */api/voice": { body: { stt: { state: "loaded" } } },
    "POST */api/voice/stt/prepare": { body: {} },
    "POST */api/voice/transcribe?partial=1": { body: { text: "" }, delay: 800 },
    "POST */api/voice/transcribe": { body: { text: voice.transcript }, delay: 300 },
  }, width: 1280, height: 768, platform: "web", colorScheme: "dark" });
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  await app.waitFor("id:dictation-start");
  await app.press("id:dictation-start");
  await app.waitFor("id:dictation-stop");
  await app.waitUntil(() => app.requests().some((r) => r.url.includes("/api/voice/transcribe?partial=1")));
  await app.keyboard.press("x");
  await app.keyboard.press("y");
  await app.waitUntil(() => app.value("id:composer-input") === `${voice.shortMessage} xy`, { timeout: 8000 });
  expect(app.requests().filter((r) => r.url.endsWith("/prompt")).length).toBe(0);
});
