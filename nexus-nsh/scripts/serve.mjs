#!/usr/bin/env node
// Same-origin host for the NSH web build: serves the packaged app and proxies
// /api/* to the Nexus Core daemon, adding the bearer token the browser cannot read.
//
//   node scripts/serve.mjs [--port 4820] [--static dist] [--upstream http://127.0.0.1:8790]
//                          [--allow-host NAME] [--pwa]
//
// Discovery follows the TUI: <home>/daemon.json ({url, pid, token}), re-read on every
// request so a daemon restart (new pid/token) is picked up without restarting this host.
// The token never reaches the browser. Binds 127.0.0.1 only. Zero npm dependencies.
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import zlib from "node:zlib";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const args = {};
const allowHostArgs = [];
for (let i = 0; i < process.argv.length - 2; i++) {
  const a = process.argv[i + 2];
  if (!a.startsWith("--")) continue;
  const value = process.argv[i + 3] && !process.argv[i + 3].startsWith("--") ? process.argv[++i + 2] : "1";
  if (a === "--allow-host") allowHostArgs.push(value);
  else args[a.slice(2)] = value;
}
const here = path.dirname(fileURLToPath(import.meta.url));
const port = Number(args.port ?? process.env.NEXUS_NSH_PORT ?? 4820);
const staticDir = path.resolve(here, "..", args.static ?? "dist/Nexus");
const upstream = args.upstream ? new URL(args.upstream) : null;
const userHome = os.homedir();
const defaultHome = path.join(userHome, ".nexus");
const nexusHome = path.resolve(process.env.NEXUS10_HOME ?? defaultHome);
// ~/.nexus is Nexus 0.10's only once Core has marked it (`nexus migrate`); until then it is old Nexus's,
// or a pre-release ~/.nexus10 is waiting to move in. A machine with neither is fresh: Core creates it.
if ((nexusHome === defaultHome || nexusHome.startsWith(defaultHome + path.sep)) && !fs.existsSync(path.join(defaultHome, ".nexus10-home")) && (fs.existsSync(defaultHome) || fs.existsSync(path.join(userHome, ".nexus10")))) {
  console.error(`${defaultHome} is not set up for Nexus 0.10 (it holds old Nexus or a pre-release home); run \`nexus migrate\``);
  process.exit(2);
}
const coreCmd = (process.env.NEXUS_NSH_CORE_CMD ?? "nexus").split(" ");
const noStart = !!process.env.NEXUS_NSH_NO_START;
// The installable phone client (plans/63) reaches this host through `tailscale serve`, which forwards the ts.net
// name. Everything else stays on loopback; the host never binds beyond 127.0.0.1.
const extraHosts = [...allowHostArgs, ...(process.env.NEXUS_NSH_ALLOW_HOSTS ?? "").split(",")].map((h) => h.trim()).filter(Boolean);
const allowedHosts = new Set([`127.0.0.1:${port}`, `localhost:${port}`, ...extraHosts]);
// PWA mode serves the service worker and manifest with the headers an installed web app needs. Normal `nexus web`
// does not set it, so its behaviour is unchanged.
const pwa = !!args.pwa || process.env.NEXUS_NSH_PWA === "1";

const MIME = { ".html": "text/html; charset=utf-8", ".js": "text/javascript", ".wasm": "application/wasm", ".json": "application/json", ".webmanifest": "application/manifest+json", ".png": "image/png", ".svg": "image/svg+xml", ".bin": "application/octet-stream", ".nshc": "application/octet-stream", ".otf": "font/otf", ".ttf": "font/ttf", ".css": "text/css" };
// Text, wasm and font files compress well; images and the rest are left alone.
const COMPRESSIBLE = new Set([".html", ".js", ".wasm", ".json", ".webmanifest", ".svg", ".otf", ".ttf", ".css"]);
// Compressed variants live for the life of the host, keyed by file and its mtime/size. The first request
// for a large asset pays the compression cost; after that every load is served the cached bytes.
const encoded = new Map();

function negotiateEncoding(header) {
  if (typeof header !== "string") return null;
  const offered = header.toLowerCase().split(",").map((part) => part.trim().split(";")[0]);
  if (offered.includes("br")) return "br";
  if (offered.includes("gzip")) return "gzip";
  return null;
}

function compressed(file, ext, buf, stat) {
  const stamp = `${stat.size}:${stat.mtimeMs}`;
  let entry = encoded.get(file);
  if (!entry || entry.stamp !== stamp) {
    entry = { stamp };
    encoded.set(file, entry);
  }
  return entry;
}

function encode(entry, coding, ext, buf) {
  if (entry[coding]) return entry[coding];
  // Brotli's slowest levels cost seconds on the 16 MB wasm; q5 buys nearly all of the win. Small files
  // can afford q9, which is a little smaller than gzip and fast enough to stay out of the first paint.
  // Each coding is built on first use only, so a Brotli client never pays for the gzip copy.
  const quality = ext === ".wasm" && buf.length > 1024 * 1024 ? 5 : 9;
  entry[coding] =
    coding === "br"
      ? zlib.brotliCompressSync(buf, {
          params: { [zlib.constants.BROTLI_PARAM_QUALITY]: quality, [zlib.constants.BROTLI_PARAM_SIZE_HINT]: buf.length },
        })
      : zlib.gzipSync(buf, { level: 6 });
  return entry[coding];
}

function daemonInfo() {
  try {
    const d = JSON.parse(fs.readFileSync(path.join(nexusHome, "daemon.json"), "utf8"));
    if (typeof d.url === "string" && typeof d.token === "string") return d;
  } catch {}
  return null;
}
const json = (res, status, body) => {
  res.writeHead(status, { "content-type": "application/json", "cache-control": "no-store" });
  res.end(JSON.stringify(body));
};

/** The host of an Origin header; "" for `null` or anything unparsable (refused). */
function originHost(origin) {
  try { return new URL(origin).host; } catch { return ""; }
}

// DNS-rebinding and cross-site request guard: a page on another origin can send requests
// to 127.0.0.1 but cannot read answers; refuse anything that is not this host's own page.
function guard(req, res) {
  if (!allowedHosts.has(req.headers.host ?? "")) return json(res, 403, { error: `bad host ${JSON.stringify(req.headers.host ?? "")}; start with --allow-host ${req.headers.host ?? "<host>"}` }), false;
  // Only origin-form targets ("/path"); "//host/path" would parse as another host.
  if (!req.url?.startsWith("/") || req.url.startsWith("//")) return json(res, 400, { error: "bad request target" }), false;
  const origin = req.headers.origin;
  if (origin && !allowedHosts.has(originHost(origin))) return json(res, 403, { error: "cross-origin request refused" }), false;
  if (req.method !== "GET" && req.method !== "HEAD" && !origin && req.headers["sec-fetch-site"] && req.headers["sec-fetch-site"] !== "same-origin") return json(res, 403, { error: "cross-site request refused" }), false;
  return true;
}

let starting = null;
function startCore() {
  if (starting) return starting;
  starting = new Promise((resolve) => {
    const logDir = path.join(nexusHome, "logs");
    fs.mkdirSync(logDir, { recursive: true, mode: 0o700 });
    const log = fs.openSync(path.join(logDir, "nsh-host.log"), "a");
    const child = spawn(coreCmd[0], [...coreCmd.slice(1), "daemon", "start"], { stdio: ["ignore", log, log], env: process.env });
    child.on("exit", (code) => { starting = null; resolve(code); });
    child.on("error", () => { starting = null; resolve(-1); });
  });
  return starting;
}

function proxyApi(req, res) {
  const d = daemonInfo();
  if (!d) return json(res, 502, { error: "Nexus Core is not running (no daemon.json)", code: "no_daemon" });
  // Path and query only, on the daemon's own origin: the request never picks the host.
  const { pathname, search } = new URL(req.url, "http://x");
  const target = new URL(pathname + search, new URL(d.url).origin);
  const headers = {};
  for (const [k, v] of Object.entries(req.headers)) {
    if (["host", "origin", "referer", "authorization", "cookie", "connection", "sec-fetch-site", "sec-fetch-mode", "sec-fetch-dest"].includes(k)) continue;
    headers[k] = v;
  }
  // A Core bound off loopback (`NEXUS_HOST`) serves without a token.
  if (d.token) headers.authorization = `Bearer ${d.token}`;
  const out = http.request(target, { method: req.method, headers }, (up) => {
    const h = { ...up.headers, "cache-control": "no-store" };
    delete h.connection;
    res.writeHead(up.statusCode ?? 502, h);
    up.pipe(res);
    up.on("error", () => res.destroy());
  });
  out.on("error", (e) => { if (!res.headersSent) json(res, 502, { error: `Nexus Core unreachable: ${e.code ?? e.message}`, code: "unreachable" }); else res.destroy(); });
  res.on("close", () => out.destroy()); // browser aborted (AbortController / reload): drop the SSE upstream
  req.pipe(out);
}

function serveStatic(req, res) {
  if (upstream) {
    const out = http.request({ host: upstream.hostname, port: upstream.port, path: req.url, method: req.method, headers: { ...req.headers, host: upstream.host } }, (up) => { res.writeHead(up.statusCode ?? 502, up.headers); up.pipe(res); });
    out.on("error", () => json(res, 502, { error: "nsh dev server unreachable" }));
    return req.pipe(out);
  }
  let rel;
  try { rel = decodeURIComponent(new URL(req.url, "http://x").pathname); } catch { return json(res, 400, { error: "malformed path" }); }
  if (rel.endsWith("/")) rel += "index.html";
  const file = path.join(staticDir, path.normalize(rel));
  if (!file.startsWith(staticDir + path.sep) && file !== staticDir) return json(res, 403, { error: "forbidden" });
  fs.stat(file, (statErr, stat) => {
    if (statErr) return json(res, 404, { error: "not found (run npm run build)" });
    fs.readFile(file, (err, buf) => {
      if (err) return json(res, 404, { error: "not found (run npm run build)" });
      const ext = path.extname(file);
      const headers = { "content-type": MIME[ext] ?? "application/octet-stream", "cache-control": rel.endsWith("index.html") ? "no-cache" : "public, max-age=3600" };
      headers.etag = `W/"${stat.size.toString(16)}-${Math.floor(stat.mtimeMs).toString(16)}"`;
      headers["last-modified"] = stat.mtime.toUTCString();
      if (pwa && rel === "/sw.js") {
        headers["service-worker-allowed"] = "/";
        headers["cache-control"] = "no-cache";
      } else if (pwa && rel === "/manifest.webmanifest") {
        headers["cache-control"] = "no-cache";
      }
      const compressible = COMPRESSIBLE.has(ext) && buf.length >= 1024;
      if (compressible) headers.vary = "accept-encoding";
      if (req.headers["if-none-match"] === headers.etag) {
        res.writeHead(304, headers);
        return res.end();
      }
      let body = buf;
      const coding = compressible ? negotiateEncoding(req.headers["accept-encoding"]) : null;
      if (coding) {
        const variants = compressed(file, ext, buf, stat);
        body = encode(variants, coding, ext, buf);
        headers["content-encoding"] = coding;
      }
      headers["content-length"] = body.length;
      res.writeHead(200, headers);
      res.end(req.method === "HEAD" ? undefined : body);
    });
  });
}

const server = http.createServer((req, res) => {
  try { route(req, res); } catch (e) {
    console.error("request failed:", e);
    if (!res.headersSent) json(res, 500, { error: "host error" }); else res.destroy();
  }
});
// WebSockets: the Manager's call audio only (the rest of the API is plain HTTP). The browser cannot hold the daemon's
// token, so the host adds it, as it does for `proxyApi`. With a dev `--upstream`, any path goes to that upstream instead.
const AUDIO_SOCKET = "/api/manager/live/audio";
server.on("upgrade", (req, socket, head) => {
  if (!allowedHosts.has(req.headers.host ?? "") || !allowedHosts.has(originHost(req.headers.origin ?? "")) || !req.url?.startsWith("/") || req.url.startsWith("//")) return socket.destroy();
  let target;
  const headers = { ...req.headers };
  for (const k of ["authorization", "cookie", "referer"]) delete headers[k];
  if (upstream) {
    target = { host: upstream.hostname, port: upstream.port, path: req.url };
    Object.assign(headers, { host: upstream.host, origin: upstream.origin });
  } else {
    const d = daemonInfo();
    const { pathname, searchParams } = new URL(req.url, "http://x");
    if (!d || pathname !== AUDIO_SOCKET) return socket.destroy();
    const origin = new URL(d.url);
    if (d.token) searchParams.set("token", d.token);
    target = { host: origin.hostname, port: origin.port, path: `${pathname}?${searchParams}` };
    Object.assign(headers, { host: origin.host, origin: origin.origin });
  }
  const out = http.request({ ...target, headers });
  out.on("upgrade", (res, peer, extra) => {
    socket.write(`HTTP/1.1 ${res.statusCode} ${res.statusMessage}\r\n${res.rawHeaders.reduce((s, h, i) => s + (i % 2 ? `${h}\r\n` : `${h}: `), "")}\r\n`);
    if (head.length) peer.write(head);
    if (extra.length) socket.write(extra);
    peer.pipe(socket).pipe(peer);
  });
  out.on("error", () => socket.destroy());
  out.on("response", () => socket.destroy());
  out.end();
});
server.listen(port, "127.0.0.1", () => console.log(`nexus-nsh host on http://127.0.0.1:${port}  home=${nexusHome}  ${upstream ? "upstream=" + upstream.href : "static=" + staticDir}`));

function route(req, res) {
  if (!guard(req, res)) return;
  const url = new URL(req.url, "http://x");
  if (url.pathname === "/__nexus/host") {
    const d = daemonInfo();
    return json(res, 200, { host: "nexus-nsh proxy", home: nexusHome, userHome: os.homedir(), daemon: d ? { url: d.url, pid: d.pid } : null, canStart: !noStart, startCommand: `${coreCmd.join(" ")} daemon start` });
  }
  if (url.pathname === "/__nexus/start" && req.method === "POST") {
    if (noStart) return json(res, 403, { error: "starting Core is disabled (NEXUS_NSH_NO_START)" });
    return startCore().then((code) => json(res, code === 0 ? 200 : 500, { exit: code }));
  }
  if (url.pathname === "/api" || url.pathname.startsWith("/api/") || url.pathname === "/inspector") return proxyApi(req, res);
  serveStatic(req, res);
}
