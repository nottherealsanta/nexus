// The web and phone cases. Each viewport runs its cases in order; a case that needs another one's page
// opens what it needs itself, so one failure does not hide the rest.
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { sleep } from "./env.mjs";

export function coreChecks(env) {
  const sessions = async () => (await env.api("GET", "/api/snapshot")).sessions;
  const messages = async (id) => (await env.api("GET", `/api/session/${id}/message`))
    .map((m) => ({ role: m.role, text: m.parts.map((p) => p.text ?? "").join("").trim() }));
  const core = {
    async find(prompt) {
      for (const session of await sessions()) {
        if ((await messages(session.id)).some((m) => m.role === "user" && m.text === prompt)) return session;
      }
      return null;
    },
    // Each message is in Core exactly once, and was answered exactly once.
    async once(prompt, reply) {
      let users = 0;
      let replies = 0;
      for (const session of await sessions()) {
        for (const message of await messages(session.id)) {
          if (message.role === "user" && message.text === prompt) users++;
          if (reply && message.role === "assistant" && message.text === reply) replies++;
        }
      }
      assert.equal(users, 1, `"${prompt}" is in Core ${users} times, expected once`);
      if (reply) assert.equal(replies, 1, `"${reply}" was answered ${replies} times, expected once`);
    },
    async running(prompt) {
      const session = await core.find(prompt);
      const snapshot = await env.api("GET", "/api/snapshot");
      return JSON.stringify(snapshot.running ?? []).includes(session.id)
        || snapshot.sessions.find((s) => s.id === session.id).status === "busy";
    },
    // A session made through the API whose first turn has ended (or is waiting on a question).
    async session(title, prompt, { directory, until } = {}) {
      const session = await env.api("POST", "/api/session", { ...(directory ? { directory } : { project: env.project.id }), title });
      await env.api("POST", `/api/session/${session.id}/prompt`, { text: prompt });
      const done = until ?? (async () => (await messages(session.id)).some((m) => m.role === "assistant" && m.text));
      for (let i = 0; !(await done(session.id)); i++) {
        assert.ok(i < 100, `Core did not finish "${prompt}"`);
        await sleep(100);
      }
      return session;
    },
    attention: () => env.api("GET", "/api/attention"),
    // For the end of a run: a message that was repeated after its own case had looked is still caught.
    async noRepeats() {
      const seen = new Map();
      for (const session of await sessions()) {
        for (const message of await messages(session.id)) {
          if (message.role === "user") seen.set(message.text, (seen.get(message.text) ?? 0) + 1);
        }
      }
      const repeated = [...seen].filter(([, count]) => count > 1).map(([text, count]) => `"${text}" ×${count}`);
      assert.equal(repeated.length, 0, `messages in Core more than once: ${repeated.join(", ")}`);
    },
  };
  return core;
}

export function viewportCases({ env, core, width, phone }) {
  const tag = `${phone ? "p" : "w"}${width}`;
  const desktop = !phone && width >= 1000;
  const cases = [];
  const add = (name, run, options = {}) => cases.push({ name, run, ...options });
  const release = (name) => fs.writeFileSync(path.join(env.control, `release-${name}`), "");
  const reply = async (app, prompt, answer = `ack: ${prompt}`) => {
    await app.sees(answer);
    await core.once(prompt, answer);
  };

  add("start", async (app) => {
    await app.load();
    await app.newSession();
  });
  add("send", async (app) => {
    await app.send(`${tag} hello`);
    await reply(app, `${tag} hello`);
  });
  add("reload keeps the timeline", async (app) => {
    await app.reload();
    if (phone && !(await app.role("button", { name: "Back to Sessions" }).count())) await app.openSession("Check session");
    await app.sees(`ack: ${tag} hello`);
  });
  add("queue", async (app) => {
    await app.newSession();
    await app.send(`hold ${tag}q`);
    await app.sees(`holding ${tag}q`);
    await app.queue(`${tag} queued`);
    await app.until(async () => (await app.text()).includes(`${tag} queued`), "the queued message to be listed");
    release(`${tag}q`);
    await reply(app, `${tag} queued`);
    await core.once(`hold ${tag}q`, `released ${tag}q`);
  });
  add("steer", async (app) => {
    await app.newSession();
    await app.send(`hold ${tag}s`);
    await app.sees(`holding ${tag}s`);
    await app.send(`${tag} steered`);
    await app.until(async () => (await app.text()).includes(`${tag} steered`), "the steer to be listed");
    release(`${tag}s`);
    await reply(app, `${tag} steered`);
    await core.once(`hold ${tag}s`);
  });
  add("interrupt", async (app) => {
    await app.newSession();
    await app.send(`hold ${tag}i`);
    await app.sees(`holding ${tag}i`);
    await app.click("Interrupt");
    await app.until(async () => !(await core.running(`hold ${tag}i`)), "Core to stop the turn");
    await app.box(app.role("button", { name: "Continue", exact: true }), "the Continue button");
  });
  add("continue", async (app) => {
    await app.click("Continue");
    await reply(app, `hold ${tag}i`, `continued ${tag}i`);
  });
  add("new session ten times", async (app) => {
    for (let i = 0; i < 10; i++) {
      await app.newSession();
      await app.send(`${tag} first ${i}`);
      await reply(app, `${tag} first ${i}`);
    }
  });

  // Each of these is a fresh browser: nothing has been drawn or laid out before.
  const cold = async (app, title, prompt) => {
    await core.session(title, prompt);
    await app.load();
    await app.openSession(title);
  };
  for (const kind of ["tagged", "untagged"]) {
    add(`${kind} Mermaid drawn on a cold load`, async (app) => {
      await cold(app, `${tag} ${kind}`, `diagram ${kind}`);
      await app.sees(`End of ${kind}.`);
      const figure = app.role("figure", { name: "Flowchart" });
      const end = Date.now() + 8000;
      let drawn = { ink: 0 };
      // No input while waiting: a diagram must appear by itself, not because something else redrew.
      while (Date.now() < end && drawn.ink < 0.03) {
        if (await figure.count()) drawn = await app.pixels(figure, "the diagram");
        await sleep(300);
      }
      assert.ok(await figure.count(), "the diagram was not drawn: the reply shows no flowchart figure");
      assert.ok(drawn.ink >= 0.03, `the diagram's area is blank (${(drawn.ink * 100).toFixed(1)}% of its pixels drawn)`);
    }, { fresh: true });
  }
  add("highlighted code", async (app) => {
    await cold(app, `${tag} code`, "show code");
    await app.sees("End of code.");
    const block = app.role("group", { name: "python" });
    let drawn = { colored: 0 };
    await app.until(async () => (drawn = await app.pixels(block, "the code block")).colored > 0.003, "the code to be colored", 10)
      .catch(() => assert.fail(`the code is not colored (${(drawn.colored * 100).toFixed(2)}% saturated pixels)`));
  }, { fresh: true });

  add("disk banner from a low reading", async (app) => {
    const flag = path.join(env.control, "disk-low");
    await app.load();
    fs.writeFileSync(flag, "");
    try {
      await app.sees("Low disk space");
    } finally {
      fs.rmSync(flag, { force: true });
    }
  }, { fresh: true });

  const last = () => add("every message ran once", () => core.noRepeats(), { fresh: true });
  if (!desktop) {
    last();
    return cases;
  }

  add("location line in a worktree", async (app) => {
    await core.session("Worktree session", `${tag} in worktree`, { directory: env.worktree });
    await app.load();
    // The worktree has its own entry in the project rail.
    await app.click(/^check-repo-wt /);
    await app.openSession("Worktree session");
    await app.sees(`ack: ${tag} in worktree`);
    await app.box(app.role("button", { name: "Switch branch: check-worktree", exact: true }), "the worktree's branch on the location line");
    await app.sees("check-repo-wt");
  }, { fresh: true });

  add("checks in the reply footer", async (app) => {
    await cold(app, "Checks session", "run checks");
    await app.sees("smoke passed");
  }, { fresh: true });

  add("Needs me: list, open, mark seen", async (app) => {
    const state = async (id) => (await core.attention()).find((row) => row.session_id === id)?.attention.state;
    const asking = await core.session("Needs asking", "ask me", { until: async (id) => (await state(id)) === "waiting" });
    const done = await core.session("Needs opening", `${tag} needs opening`);
    const other = await core.session("Needs marking", `${tag} needs marking`);
    await app.load();
    await app.click(/^\d+ sessions? needs? you$/);
    for (const title of ["Needs asking", "Needs opening", "Needs marking"]) {
      await app.box(app.role("button", { name: new RegExp(`^${title}, `) }), `"${title}" in Needs me`);
    }
    await app.click(/^Needs opening, /);
    await app.sees(`ack: ${tag} needs opening`);
    await app.until(async () => (await state(done.id)) !== "finished", "opening to mark the session seen");
    await app.click(/^\d+ sessions? needs? you$/);
    await app.click("Mark all seen");
    await app.until(async () => !["finished", "failed"].includes(await state(other.id)), "Mark all seen to reach Core");
    assert.equal(await state(asking.id), "waiting", "Mark all seen must not answer a question");
  }, { fresh: true });

  add("Manager call start, app still responds", async (app) => {
    // The voice routes are mocked in the browser: no provider, no microphone service.
    const consent = { provider: "copilot", version: 1, required: false, accepted_at: 1, notice: "" };
    let call = null;
    // Reads made before the start are answered after it, still naming no call: they must not take it away.
    // (The first one is not held: it is what brings the button up.)
    let started;
    const startAnswered = new Promise((resolve) => (started = resolve));
    let reads = 0;
    let held = 0;
    let late = 0;
    await app.page.route(/\/api\/manager(\?.*)?$/, async (route) => {
      const json = { enabled: true, session_id: "mgr", working: false, mode: "duplex", model: "scripted/m", consent, live_consent: consent, call };
      const hold = ++reads > 1 && !call;
      if (hold) {
        held++;
        await startAnswered;
        await sleep(500);
      }
      await route.fulfill({ json });
      if (hold) late++;
    });
    await app.page.route(/\/api\/manager\/.+/, async (route) => {
      const { pathname } = new URL(route.request().url());
      if (pathname.endsWith("/manager/start")) {
        call = { call_id: "call1", holder: route.request().postDataJSON().client_id, mode: "duplex", phase: "idle", error: null };
      } else if (pathname.endsWith("/manager/stop")) call = null;
      await route.fulfill({ json: { ...call, rows: [] } });
      if (pathname.endsWith("/manager/start")) started();
    });
    await app.load();
    await app.click("Start Manager call");
    await app.until(() => held > 0 && late === held, "the late status reads to be answered");
    await sleep(500);
    const end = app.role("button", { name: "End Manager call", exact: true });
    assert.ok(await end.count(), "the call did not stay: a status read sent before the start brought Start back");
    const box = await app.box(end, "the call to be running");
    await app.page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    await sleep(1500);
    await app.page.mouse.move(400, 400);
    await sleep(1500);
    await app.click("End Manager call");
    await app.box(app.role("button", { name: "Start Manager call", exact: true }), "Start to be offered again");
    await sleep(1000);
    assert.equal(await end.count(), 0, "the ended call came back");
    await app.newSession();
    await app.send(`${tag} during call`);
    await reply(app, `${tag} during call`);
  }, { fresh: true });

  last();
  return cases;
}
