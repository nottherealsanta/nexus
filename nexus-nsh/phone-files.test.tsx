// The phone's Files list and read-only viewer (user-approved 2026-12-03). Run without `--target` (390x844, "ios").
import { describe, expect, test } from "nsh/test";
import { open } from "./open-bundle";
import { readFailure } from "./src/ui/mobile/files";
import { shareName, touchedFiles, workspacePath } from "./src/ui/mobile/files-logic";
import { ApiError } from "./src/core/transport";

const connected = `event: server.connected\ndata: {"generation":"log_t","head":0,"head_cursor":"log_t:0","floor":0}\n\n`;
const session = { model: "scripted/m", permission: "ask", effort: null, agent: "build", parent_id: null, archived: 0, revision: 1, disabled_tools: "[]", id: "ses_1", project_id: "prj_1", directory: "/work/demo", title: "Migration plan", created: 1, updated: 2 };
const project = { id: "prj_1", path: "/work/demo", name: "demo", created: 1, updated: 2, revision: 1 };
const empty = { turns: [], more_before: false, more_after: false, floor: null, usage: { since: null, models: {} } };
const msg = (id: string, seq: number, role: string, parts: any[]) => ({ id, session_id: "ses_1", seq, role, parts, created: seq });
const call = (id: string, name: string, args: Record<string, unknown>) => ({ type: "tool_call", id, name, arguments: JSON.stringify(args) });
const result = (id: string, is_error = false) => ({ type: "tool_result", call_id: id, output: "ok", is_error });
const patch = "*** Begin Patch\n*** Add File: docs/new.md\n+hi\n*** Update File: old.ts\n*** Move to: moved.ts\n@@\n-a\n+b\n*** Delete File: gone.txt\n*** End Patch";
const messages = [
  msg("m1", 1, "user", [{ type: "text", text: "go" }]),
  msg("m2", 2, "assistant", [call("c1", "edit", { path: "src/a.ts", old_string: "x", new_string: "y" }), call("c2", "write", { path: "/work/demo/b.txt", content: "b" }),
    call("c3", "read", { path: "read-only.ts" }), call("c4", "edit", { path: "failed.ts" }), call("c5", "patch", { patch }), call("c6", "edit", { path: "/etc/hosts" }), call("c7", "edit", { path: "pending.ts" })]),
  msg("m3", 3, "tool", [result("c1"), result("c2"), result("c3"), result("c4", true), result("c5"), result("c6")]),
];

describe("touched files", () => {
  test("counts edit, write and patch that succeeded, newest first, once each", () => {
    const files = touchedFiles(messages as any, "/work/demo");
    expect(files.map((f) => `${f.path}:${f.kind}`)).toEqual(["/etc/hosts:edited", "gone.txt:deleted", "moved.ts:moved", "old.ts:deleted", "docs/new.md:added", "b.txt:written", "src/a.ts:edited"]);
    expect(files.find((f) => f.path === "/etc/hosts")?.outside).toBe(true);
    expect(files.some((f) => ["read-only.ts", "failed.ts", "pending.ts"].includes(f.path))).toBe(false);
  });
  test("normalizes paths and names", () => {
    expect(workspacePath("./src//a.ts", "/work/demo")).toEqual({ path: "src//a.ts", outside: false });
    expect(workspacePath("/work/demo/x.ts", "/work/demo/")).toEqual({ path: "x.ts", outside: false });
    expect(workspacePath("../x", "/work/demo").outside).toBe(true);
    expect(shareName("a/b/c:d.ts")).toBe("c_d.ts");
    expect(readFailure(new ApiError(415, "no", "not_text"), false)).toContain("binary");
    expect(readFailure(new ApiError(404, "no"), false)).toContain("deleted");
  });
});

const listings: Record<string, any[]> = {
  "": [{ name: "README.md", kind: "file" }, { name: "src", kind: "directory" }, { name: "docs", kind: "directory" }, { name: "gone", kind: "directory" }, { name: "b.txt", kind: "file" }],
  src: [{ name: "a.ts", kind: "file" }, { name: "util.ts", kind: "file" }],
  docs: [],
};
const list = (req: any) => {
  const path = new URL(req.url).searchParams.get("path") ?? "";
  return path in listings ? { body: { path, entries: listings[path] } } : { status: 404, body: { error: "gone" } };
};
const search = (req: any) => ({ body: { query: new URL(req.url).searchParams.get("q"), paths: ["src/util.ts", "lib/deep/util.js"] } });

function network(file: any) {
  return {
    "GET */__nexus/host": { body: { host: "test", canStart: false } },
    "GET */api/info": { body: { name: "nexus", version: "0.10.0.dev0", pid: 1 } },
    "GET */api/config": { body: { revision: "test", values: { defaults: { model: "", effort: "", agent: "", permission: "ask" }, tools: { disabled: [] }, ui: { detail: "medium", reduced_motion: true } } } },
    "GET */api/snapshot*": { body: { watermark: { generation: "log_t", head: 0, floor: 0, head_cursor: "log_t:0" }, projects: [project], sessions: [session], running: [], approvals: [], questions: [], selected: null } },
    "GET */api/event*": () => ({ body: connected, headers: { "content-type": "text/event-stream" } }),
    "GET */api/provider": { body: [] }, "GET */api/model/last*": { body: { model: "scripted/m" } }, "GET */api/model*": { body: { source: "t", models: [], model: "scripted/m" } },
    "GET */api/agent*": { body: { agents: [], problems: [] } }, "GET */api/skill*": { body: { skills: [], problems: [] } }, "GET */api/mcp*": { body: { servers: [] } }, "GET */api/search*": { body: { hits: [] } },
    "GET */api/session/ses_1/message*": { body: messages },
    "GET */api/session/ses_1/snapshot": { body: null },
    "GET */api/session/ses_1/context": { body: { used: 0, window: null, exact: false } },
    "GET */api/session/ses_1/turn*": { body: empty },
    "GET */api/session/ses_1/worktrees": { body: { worktrees: [] } },
    "GET */api/session/ses_1/input": { body: { held: false, inputs: [] } },
    "GET */api/session/ses_1": { body: session },
    "GET */api/project/prj_1/files/search*": search,
    "GET */api/project/prj_1/files?*": list,
    "GET */api/project/prj_1/file?*": file,
    "GET */api/session/*": { body: session },
  } as Record<string, any>;
}

async function openFiles(file: any) {
  const app = await open("./App.tsx", { network: network(file), width: 390, height: 844, platform: "ios", storage: { "nexus.core": "http://nexus.invalid:4747" } });
  await app.waitFor("id:splash", { state: "gone" });
  await app.waitFor("id:session-ses_1");
  await app.press("id:session-ses_1");
  await app.waitFor("id:phone-files-button");
  return app;
}

describe("phone files", () => {
  test("browses folders first, drills in, goes up, opens a file, marks touched files, and Share works", async () => {
    const app = await openFiles({ body: { path: "src/a.ts", content: "const a = 1;\nconst b = 2;\n", revision: "sha256:x" } });
    await app.press("id:phone-files-button");
    await app.waitFor("id:phone-file-README.md");
    const texts = app.texts();
    expect(texts.indexOf("src")).toBeLessThan(texts.indexOf("README.md"));
    expect(texts.indexOf("docs")).toBeLessThan(texts.indexOf("b.txt"));
    const root = app.requests().find((r: any) => r.url.includes("/api/project/prj_1/files?"))!;
    expect(root.url).toContain("session=ses_1");
    expect(app.shows("id:phone-dir-src")).toBe(true);
    expect(app.shows("id:phone-file-touched")).toBe(true);
    await app.press("id:phone-dir-docs");
    await app.waitFor("id:phone-files-empty");
    await app.press("id:phone-files-back");
    await app.waitFor("id:phone-dir-src");
    await app.press("id:phone-dir-src");
    await app.waitFor("id:phone-file-src/a.ts");
    expect(app.shows("id:phone-file-src/util.ts")).toBe(true);
    expect(app.texts()).toContain("src");
    await app.press("id:phone-file-src/a.ts");
    await app.waitFor("id:phone-file-text");
    expect(app.shows("id:phone-file-share")).toBe(true);
    const asked = app.requests().find((r: any) => r.url.includes("/api/project/prj_1/file?") && r.url.includes("a.ts"))!;
    expect(asked.url).toContain("session=ses_1");
    expect(asked.url).toContain("path=src%2Fa.ts");
    await app.press("id:phone-files-back");
    await app.waitFor("id:phone-file-src/a.ts");
    await app.press("id:phone-files-back");
    await app.waitFor("id:phone-dir-src");
    await app.press("id:phone-files-back");
    await app.waitFor("id:phone-session-title");
    expect(app.shows("id:phone-files-surface")).toBe(false);
  });
  test("search finds files by path through the search endpoint and opens one", async () => {
    const app = await openFiles({ body: { path: "src/util.ts", content: "x", revision: "sha256:x" } });
    await app.press("id:phone-files-button");
    await app.waitFor("id:phone-dir-src");
    await app.type("id:phone-files-search", "util");
    await app.waitFor("id:phone-file-lib/deep/util.js");
    const asked = app.requests().filter((r: any) => r.url.includes("/files/search")).pop()!;
    expect(asked.url).toContain("q=util");
    expect(asked.url).toContain("session=ses_1");
    expect(app.shows("id:phone-dir-src")).toBe(false);
    await app.press("id:phone-file-src/util.ts");
    await app.waitFor("id:phone-file-text");
  });
  test("a failing listing shows its error", async () => {
    const app = await openFiles({ body: {} });
    await app.press("id:phone-files-button");
    await app.press("id:phone-dir-gone");
    await app.waitFor("id:phone-files-error");
    await app.press("id:phone-files-back");
    await app.waitFor("id:phone-dir-src");
  });
  test("a binary or missing file shows a message and no Share", async () => {
    const app = await openFiles({ status: 415, body: { error: "file is binary", code: "not_text" } });
    await app.press("id:phone-files-button");
    await app.press("id:phone-file-README.md");
    await app.waitFor("id:phone-file-error");
    expect(app.shows("id:phone-file-share")).toBe(false);
  });
});
