// The scratch world of `nexus check-apps`: its own NEXUS10_HOME and HOME, a git repository with a
// worktree, a scripted Core and the Rune web host. Everything lives in one temporary folder.
import { execFileSync, spawn } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
// Another checkout whose built apps are used (a worktree without the client submodules).
export const APPS = process.env.NEXUS_CHECK_APPS_ROOT ? path.resolve(process.env.NEXUS_CHECK_APPS_ROOT) : ROOT;
// The Rust Core to run instead of Python's.
const RUST_CORE = process.env.NEXUS_CHECK_CORE ? path.resolve(process.env.NEXUS_CHECK_CORE) : null;
export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const RESERVED = new Set([4820, 4831, 4832, 4877, 8444]);

async function freePort() {
  for (;;) {
    const port = await new Promise((resolve, reject) => {
      const server = net.createServer().on("error", reject);
      server.listen(0, "127.0.0.1", () => {
        const { port: chosen } = server.address();
        server.close(() => resolve(chosen));
      });
    });
    if (!RESERVED.has(port)) return port;
  }
}

export async function startEnv({ keep = false, logs }) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "nexus-check-apps-"));
  const home = path.join(dir, "home");
  const userHome = path.join(dir, "user");
  const control = path.join(dir, "control");
  const repo = path.join(dir, "check-repo");
  const worktree = path.join(dir, "check-repo-wt");
  for (const folder of [home, userHome, control, path.join(repo, ".nexus")]) fs.mkdirSync(folder, { recursive: true, mode: 0o700 });
  // The first-run tour is marked seen: it covers the apps the cases drive.
  fs.writeFileSync(path.join(home, "config.toml"), '[defaults]\npermission = "allow"\n\n[ui]\nonboarded = true\n');
  fs.writeFileSync(path.join(repo, "README.md"), "# check-apps\n");
  fs.writeFileSync(path.join(repo, ".nexus/config.toml"), '[checks]\nsmoke = "true smoke"\n');
  const git = (...args) => execFileSync("git", ["-C", repo, "-c", "user.name=check", "-c", "user.email=check@example.invalid", ...args], { stdio: "pipe" });
  git("init", "-q", "-b", "main");
  git("add", "-A");
  git("commit", "-qm", "initial");
  git("worktree", "add", "-q", "-b", "check-worktree", worktree);

  // Nothing of the user's environment (keys, homes, proxies) reaches the scratch processes.
  const env = {
    PATH: process.env.PATH, LANG: process.env.LANG ?? "en_US.UTF-8", TMPDIR: os.tmpdir(), USER: process.env.USER ?? "check",
    SHELL: "/bin/bash", HOME: userHome, NEXUS10_HOME: home, CHECK_APPS_CONTROL: control, NEXUS_USAGE_FIXTURE: "1",
  };
  const children = [];
  const launch = (name, command, args, options) => {
    const out = fs.openSync(path.join(logs, `${name}.log`), "w");
    const child = spawn(command, args, { ...options, detached: true, stdio: ["ignore", out, out] });
    fs.closeSync(out);
    children.push(child);
    return child;
  };
  const stop = () => {
    for (const child of children.splice(0)) {
      try { process.kill(-child.pid, "SIGKILL"); } catch { /* already gone */ }
    }
    if (keep) console.log(`kept ${dir}`);
    else fs.rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  };
  process.on("exit", stop);
  for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) process.on(signal, () => process.exit(130));

  const corePort = await freePort();
  const webPort = await freePort();
  launch("core", path.join(ROOT, "nexus-core/.venv/bin/python"), [path.join(ROOT, "scripts/check-apps", RUST_CORE ? "rust_core.py" : "core.py")],
    { cwd: path.join(ROOT, "nexus-core"), env: { ...env, NEXUS_PORT: String(corePort), ...(RUST_CORE && { NEXUS_CHECK_CORE: RUST_CORE }) } });
  launch("serve", process.execPath,
    [path.join(APPS, "nexus-nsh/scripts/serve.mjs"), "--port", String(webPort), "--static", path.join(APPS, "nexus-rune/dist")],
    { cwd: path.join(APPS, "nexus-nsh"), env: { ...env, NEXUS_NSH_NO_START: "1" } });

  let info;
  const api = async (method, route, body) => {
    const response = await fetch(info.url + route, {
      method,
      headers: { authorization: `Bearer ${info.token}`, "content-type": "application/json", "idempotency-key": crypto.randomUUID() },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await response.text();
    if (!response.ok) throw new Error(`${method} ${route}: ${response.status} ${text.slice(0, 300)}`);
    return text ? JSON.parse(text) : null;
  };
  const url = `http://127.0.0.1:${webPort}`;
  for (let attempt = 0; ; attempt++) {
    try {
      info = JSON.parse(fs.readFileSync(path.join(home, "daemon.json"), "utf8"));
      await api("GET", "/api/info");
      if ((await fetch(url)).ok) break;
    } catch (error) {
      if (attempt > 150) throw new Error(`the scratch Core or web host did not start (see ${logs}): ${error.message}`);
    }
    await sleep(200);
  }
  const project = await api("POST", "/api/project", { path: repo, name: "check-repo" });
  return { dir, repo, worktree, env, url, api, project, control, stop };
}
