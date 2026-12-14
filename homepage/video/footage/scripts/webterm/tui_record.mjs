#!/usr/bin/env node
// Record the REAL nexus-tui (a PTY child of the harness) rendered by xterm.js in headless Chromium, as an MP4.
//
//   node tui_record.mjs --home <NEXUS10_HOME> --out clip.mp4 --duration 14 [--steps steps.json]
//        [--width 1920 --height 1080 --font 22 --fps 60 --bin <nexus-tui> --open <session title or id>]
//
// steps.json: [{"t": 1.0, "keys": ["ctrl+k", "type:Fix the flaky", "Enter"]}, {"t": 2, "run": ["python3", "drive.py", ...]}]
// `t` is seconds after recording starts. Keys are Playwright key names; `type:<text>` types text (with a per-key delay).
// Frames come from CDP Page.startScreencast (PNG, timestamped, only when pixels change); they are re-timed to a
// constant 60 fps with ffmpeg (concat demuxer + fps filter), so motion keeps its real wall-clock timing.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync, spawn } from "node:child_process";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "./server.js";

const here = path.dirname(fileURLToPath(import.meta.url));
const arg = (n, d) => { const i = process.argv.indexOf(`--${n}`); return i > 0 ? process.argv[i + 1] : d; };
const home = arg("home"), out = arg("out");
const duration = Number(arg("duration", "14"));
const W = Number(arg("width", "1920")), H = Number(arg("height", "1080"));
const font = Number(arg("font", "16"));
const dsf = Number(arg("dsf", "2")); // device scale factor: output is (W*dsf)x(H*dsf)
const fps = Number(arg("fps", "60"));
const bin = path.resolve(arg("bin", path.join(here, "../../../../../nexus-tui/target/debug/nexus-tui")));
const steps = arg("steps") ? JSON.parse(fs.readFileSync(arg("steps"), "utf8")) : [];
const openTitle = arg("open", "");
const lead = Number(arg("lead", "1.5")); // seconds of settled UI recorded before t=0 is trimmed away
if (!home || !out) { console.error("usage: tui_record.mjs --home H --out clip.mp4 [--duration s] [--steps f.json]"); process.exit(2); }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const BG = "#0B0B0B", FG = "#e6e7e8";
const server = createServer();
const port = await server.listen(0);
fs.rmSync(path.join(home, "tui.json"), { force: true });
server.profiles.set("tui", {
  file: bin, args: ["--dark"], cwd: arg("cwd", process.cwd()),
  env: { NEXUS10_HOME: home, ...(arg("user-home") ? { HOME: arg("user-home") } : {}), NEXUS_TUI_NO_START: "1", LANG: "en_US.UTF-8" },
});
const chrome = process.env.CHROMIUM ?? (fs.existsSync(chromium.executablePath()) ? undefined : fs.globSync(os.homedir() + "/Library/Caches/ms-playwright/chromium-*/chrome-mac-arm64/*.app/Contents/MacOS/*").pop());
const browser = await chromium.launch({ executablePath: chrome });
const page = await (await browser.newContext({ viewport: { width: W, height: H }, deviceScaleFactor: dsf })).newPage();
// measure the cell size at this font to fill the viewport exactly
await page.goto(`http://127.0.0.1:${port}/?profile=none&cols=20&rows=5&font=${font}&canvas=${dsf > 1 ? 0 : 1}&bg=${encodeURIComponent(BG)}&fg=${encodeURIComponent(FG)}`);
await page.waitForFunction(() => window.term);
const cell = await page.evaluate(() => { const r = document.querySelector(".xterm-screen").getBoundingClientRect(); return { w: r.width / 20, h: r.height / 5 }; });
const cols = Math.floor(W / cell.w), rows = Math.floor(H / cell.h);
console.log(`cell ${cell.w.toFixed(2)}x${cell.h.toFixed(2)} -> ${cols}x${rows} cells`);
await page.goto(`http://127.0.0.1:${port}/?profile=tui&cols=${cols}&rows=${rows}&font=${font}&canvas=${dsf > 1 ? 0 : 1}&bg=${encodeURIComponent(BG)}&fg=${encodeURIComponent(FG)}`);
await page.waitForFunction(() => window.term);
await page.evaluate(() => document.fonts.ready);
await page.addStyleTag({ content: "html,body{overflow:hidden} .xterm-screen{margin:0}" });

const press = async (k) => {
  if (k.startsWith("type:")) await page.keyboard.type(k.slice(5), { delay: 70 });
  else if (k.startsWith("click:")) {
    const [x, y] = k.slice(6).split(",").map(Number);
    await page.mouse.click(x, y);
  }
  else await page.keyboard.press(k);
};
// bring the TUI to the wanted session before recording
await page.evaluate(() => window.__idle(800));
if (openTitle) {
  // wait until the TUI has drawn the session list (typing before that sends the title to the composer and starts a duplicate session)
  await page.waitForFunction((t) => { const b = window.term.buffer.active; let x = ""; for (let i = 0; i < b.length; i++) x += (b.getLine(i)?.translateToString(true) ?? "") + "\n"; return x.includes(t.slice(0, 12)); }, openTitle, { timeout: 20000 });
  await sleep(800);
  await press("Control+k"); await sleep(900);
  await page.keyboard.type(openTitle, { delay: 20 }); await sleep(600);
  await press("Enter"); await sleep(1500);
}
await page.evaluate(() => window.__idle(500));

const client = await page.context().newCDPSession(page);
const frames = [];
client.on("Page.screencastFrame", (f) => {
  frames.push({ ts: f.metadata.timestamp, data: f.data });
  client.send("Page.screencastFrameAck", { sessionId: f.sessionId }).catch(() => {});
});
await client.send("Page.startScreencast", { format: "png", everyNthFrame: 1, maxWidth: W * dsf, maxHeight: H * dsf });
await sleep(lead * 1000);
const start = Date.now();
console.log("REC_START", start / 1000);
for (const s of steps) {
  const wait = s.t * 1000 - (Date.now() - start);
  if (wait > 0) await sleep(wait);
  if (s.run) spawn(s.run[0], s.run.slice(1), { stdio: "ignore", detached: true }).unref();
  if (s.keys) for (const k of s.keys) await press(k);
}
const rest = duration * 1000 - (Date.now() - start);
if (rest > 0) await sleep(rest);
await client.send("Page.stopScreencast");
await browser.close();
server.close();

// frames -> timed concat list -> constant-fps mp4. Screencast timestamps are wall-clock seconds, so the window
// [start, start+duration] is cut exactly; the last frame before `start` seeds the first instant.
if (!frames.length) { console.error("no frames captured"); process.exit(1); }
const dir = fs.mkdtempSync(path.join(os.tmpdir(), "tuirec-"));
const a0 = start / 1000, a1 = a0 + duration;
let before = null; const kept = [];
for (const f of frames) { if (f.ts <= a0) before = f; else if (f.ts < a1) kept.push(f); }
if (before) kept.unshift({ ...before, ts: a0 });
let list = "";
for (let i = 0; i < kept.length; i++) {
  const f = `${dir}/${String(i).padStart(5, "0")}.png`;
  fs.writeFileSync(f, Buffer.from(kept[i].data, "base64"));
  const next = i + 1 < kept.length ? kept[i + 1].ts : a1;
  list += `file '${f}'\nduration ${Math.max(next - kept[i].ts, 0.001).toFixed(4)}\n`;
}
list += `file '${dir}/${String(kept.length - 1).padStart(5, "0")}.png'\n`;
fs.writeFileSync(`${dir}/list.txt`, list);
execFileSync("ffmpeg", ["-v", "error", "-y", "-f", "concat", "-safe", "0", "-i", `${dir}/list.txt`,
  "-vf", `fps=${fps},scale=${W * dsf}:${H * dsf}:flags=neighbor,format=yuv420p`, "-t", String(duration),
  "-c:v", "libx264", "-preset", "medium", "-crf", "16", "-movflags", "+faststart", out], { stdio: "inherit" });
console.log(`${kept.length} screencast frames in ${duration}s (${(kept.length / duration).toFixed(1)} changes/s) -> ${out}`);
fs.rmSync(dir, { recursive: true, force: true });
