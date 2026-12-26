// `nexus check-apps` (scripts/nexus builds first): drives the built apps against a scratch Core with a
// scripted model and prints one line per case. Screenshots and logs go to reports/check-apps/<time>.
import { execFileSync, spawn } from "node:child_process";
import fs from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { createInterface } from "node:readline";
import { coreChecks, viewportCases } from "./cases.mjs";
import { APPS, ROOT, sleep, startEnv } from "./env.mjs";
import { openApp } from "./web.mjs";

const usage = "usage: nexus check-apps [--web|--phone|--tui] [--browser chromium|webkit] [--no-build] [--keep]";
const only = [];
let chosen = null;
let keep = false;
const args = process.argv.slice(2);
while (args.length) {
  const arg = args.shift();
  if (["--web", "--phone", "--tui"].includes(arg)) only.push(arg.slice(2));
  else if (arg === "--browser") chosen = args.shift();
  else if (arg === "--keep") keep = true;
  else if (arg !== "--no-build") fail(`unknown argument ${arg}\n${usage}`);
}
if (chosen !== null && !["chromium", "webkit"].includes(chosen)) fail(usage);
const surfaces = only.length ? only : ["web", "phone", "tui"];

function fail(message) {
  console.error(`check-apps: ${message}`);
  process.exit(2);
}

// The Playwright nexus-nsh already depends on, from this checkout or (in a worktree) the main one.
let playwrightCli = "nexus-nsh/node_modules/playwright/cli.js";
function playwright() {
  // A newer WebKit comes with a newer Playwright than nexus-nsh's; this names another installed `playwright` package.
  const named = process.env.NEXUS_CHECK_PLAYWRIGHT;
  if (named) {
    playwrightCli = path.join(path.resolve(named), "cli.js");
    return createRequire(import.meta.url)(path.resolve(named));
  }
  const main = path.dirname(execFileSync("git", ["-C", ROOT, "rev-parse", "--path-format=absolute", "--git-common-dir"], { encoding: "utf8" }).trim());
  for (const root of [ROOT, APPS, main]) {
    try {
      const require = createRequire(path.join(root, "nexus-nsh/package.json"));
      const library = require("playwright");
      playwrightCli = path.join(path.dirname(require.resolve("playwright/package.json")), "cli.js");
      return library;
    } catch (error) {
      if (error.code !== "MODULE_NOT_FOUND") throw error;
    }
  }
  return fail(`Playwright is not installed; run: (cd ${path.join(ROOT, "nexus-nsh")} && npm ci)`);
}

async function launch(library, name) {
  try {
    if (name === "webkit") return await library.webkit.launch();
    // The installed Chrome, else Playwright's own Chromium.
    return await library.chromium.launch({ channel: "chrome", args: ["--enable-unsafe-webgpu"] })
      .catch(() => library.chromium.launch({ args: ["--enable-unsafe-webgpu"] }));
  } catch (error) {
    const folder = process.env.PLAYWRIGHT_BROWSERS_PATH;
    const where = folder ? `Browsers are looked for in PLAYWRIGHT_BROWSERS_PATH (${folder}).` : "If its browsers are in another folder, set PLAYWRIGHT_BROWSERS_PATH to it.";
    return fail(`${name} could not start. Install it with: node ${playwrightCli} install ${name}\n${where}\n${error.message.split("\n")[0]}`);
  }
}

const needed = [
  ...(surfaces.some((s) => s !== "tui") ? [["nexus-rune/dist/app_bg.wasm", "the Rune web build"]] : []),
  ...(surfaces.includes("tui") ? [["nexus-tui/target/debug/nexus-tui", "the TUI build"]] : []),
  ["nexus-core/.venv/bin/python", "Core's environment"],
];
for (const [file, what] of needed) if (!fs.existsSync(path.join(file.startsWith("nexus-core") ? ROOT : APPS, file))) fail(`${what} is missing (${file}); run without --no-build`);

// Browsers start before anything else so that a missing one fails at once.
const engines = new Map();
const plan = [];
if (surfaces.includes("web")) for (const width of [1440, 600]) plan.push({ surface: "web", width, engine: chosen ?? "chromium" });
if (surfaces.includes("phone")) plan.push({ surface: "phone", width: 390, engine: chosen ?? "webkit" });
if (plan.length) {
  const library = playwright();
  for (const { engine } of plan) if (!engines.has(engine)) engines.set(engine, await launch(library, engine));
  // The web build needs JavaScript Promise Integration: without it the page stays blank.
  for (const [name, engine] of engines) {
    const page = await engine.newPage();
    const supported = await page.evaluate(() => typeof WebAssembly.Suspending === "function");
    await page.close();
    if (!supported) {
      fail(`${name} ${engine.version()} has no WebAssembly.Suspending, so the Rune web app cannot start in it. Use a newer one: `
        + `npm install --prefix ~/.cache/check-apps playwright@1.66.1 && node ~/.cache/check-apps/node_modules/playwright/cli.js install ${name} && `
        + "export NEXUS_CHECK_PLAYWRIGHT=~/.cache/check-apps/node_modules/playwright");
    }
  }
}

const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
const shots = path.join(ROOT, "reports/check-apps", stamp);
fs.mkdirSync(shots, { recursive: true });
const began = Date.now();
let passed = 0;
let failed = 0;
function line(name, seconds, error) {
  error ? failed++ : passed++;
  console.log(`${error ? "FAIL" : "ok  "} ${name.padEnd(58)} ${seconds.toFixed(1).padStart(6)}s${error ? `  ${error.replace(/\s*\n\s*/g, " | ").slice(0, 600)}` : ""}`);
}

// One scratch world per viewport, so no surface sees another's sessions.
for (const { surface, width, engine } of plan) {
  const logs = path.join(shots, `${surface}${width}-logs`);
  fs.mkdirSync(logs);
  const env = await startEnv({ keep, logs });
  const phone = surface === "phone";
  const cases = viewportCases({ env, core: coreChecks(env), width, phone });
  const options = { width, height: phone ? 844 : 900, phone };
  let shared = null;
  for (const [index, item] of cases.entries()) {
    const name = `${surface} ${width} ${engine}: ${item.name}`;
    const started = Date.now();
    let app = null;
    let error = null;
    try {
      app = item.fresh ? await openApp(engines.get(engine), env, options) : (shared ??= await openApp(engines.get(engine), env, options));
      await item.run(app);
      await sleep(300);
      if (app.errors.length) throw new Error(`console: ${app.errors.join(" | ")}`);
    } catch (caught) {
      error = caught.message;
      const panic = app?.errors.find((e) => e.includes("panicked at") || e.startsWith("page error"));
      if (panic && !error.includes(panic)) error = `${error} | console: ${panic}`;
    }
    if (app) {
      const file = path.join(shots, `${surface}${width}-${String(index + 1).padStart(2, "0")}-${item.name.replace(/\W+/g, "-")}`);
      await app.page.screenshot({ path: `${file}.png` }).catch(() => {});
      if (error) fs.writeFileSync(`${file}.txt`, `${error}\n\n${app.errors.join("\n")}\n\n${await app.text()}`);
      app.errors.length = 0;
      if (item.fresh) await app.context.close();
      // A failed shared page may be stuck or dead: the next case starts from a new one.
      else if (error) {
        await app.context.close().catch(() => {});
        shared = await openApp(engines.get(engine), env, options);
        await shared.load().catch(() => {});
      }
    }
    line(name, (Date.now() - started) / 1000, error);
  }
  await shared?.context.close();
  env.stop();
}
for (const engine of engines.values()) await engine.close();

if (surfaces.includes("tui")) {
  const logs = path.join(shots, "tui-logs");
  fs.mkdirSync(logs);
  const env = await startEnv({ keep, logs });
  const child = spawn(path.join(ROOT, "nexus-core/.venv/bin/python"),
    [path.join(ROOT, "scripts/check-apps/tui.py"), path.join(APPS, "nexus-tui/target/debug/nexus-tui"), env.repo, shots],
    { env: env.env, stdio: ["ignore", "pipe", "pipe"] });
  let stderr = "";
  child.stderr.on("data", (data) => (stderr += data));
  const closed = new Promise((resolve) => child.on("close", resolve));
  let count = 0;
  for await (const text of createInterface({ input: child.stdout })) {
    const result = JSON.parse(text);
    count++;
    line(result.case, result.seconds, result.error);
  }
  const code = await closed;
  if (!count || (code && !failed)) line("tui", 0, `the driver exited with ${code}: ${stderr.slice(-500)}`);
  env.stop();
}

console.log(`\n${passed} passed, ${failed} failed in ${((Date.now() - began) / 1000).toFixed(0)}s · screenshots: ${shots}`);
process.exit(failed ? 1 : 0);
