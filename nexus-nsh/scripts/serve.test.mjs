// Host proxy hardening (`node --test scripts/`): raw requests a browser page or local
// process can send must never crash the host or send the daemon token elsewhere.
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import net from "node:net";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
let daemon, host, port, home, daemonPort;
let finishVoiceStream;
const seen = [];

const listen = (server) => new Promise((r) => server.listen(0, "127.0.0.1", () => r(server.address().port)));

before(async () => {
  daemon = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (chunk) => chunks.push(chunk));
    req.on("end", () => {
      seen.push({ url: req.url, method: req.method, auth: req.headers.authorization, body: Buffer.concat(chunks).toString() });
      if (req.url === "/api/voice/speak") {
        res.writeHead(200, { "content-type": "audio/wav" });
        res.flushHeaders();
        res.write("first audio chunk");
        finishVoiceStream = () => { finishVoiceStream = undefined; res.end("second audio chunk"); };
      } else res.end("{}");
    });
  });
  daemonPort = await listen(daemon);
  home = fs.mkdtempSync(path.join(os.tmpdir(), "nsh-host-"));
  fs.writeFileSync(path.join(home, "daemon.json"), JSON.stringify({ url: `http://127.0.0.1:${daemonPort}`, pid: 1, token: "secret" }));
  const probe = net.createServer();
  port = await listen(probe);
  await new Promise((r) => probe.close(r));
  host = spawn(process.execPath, [path.join(here, "serve.mjs"), "--port", String(port)], {
    env: { ...process.env, NEXUS10_HOME: home, NEXUS_NSH_NO_START: "1" },
    stdio: ["ignore", "pipe", "pipe"],
  });
  await new Promise((r) => host.stdout.once("data", r));
});

after(() => { finishVoiceStream?.(); host?.kill(); daemon?.close(); fs.rmSync(home, { recursive: true, force: true }); });

/** Send a raw HTTP/1.1 request (no client-side normalization) and return the status. */
function raw(target, headers = {}, host = `127.0.0.1:${port}`) {
  return new Promise((resolve, reject) => {
    const sock = net.connect(port, "127.0.0.1");
    let data = "";
    sock.on("data", (c) => { data += c; });
    sock.on("end", () => resolve(Number(data.split(" ")[1])));
    sock.on("error", reject);
    const lines = [`GET ${target} HTTP/1.1`, `Host: ${host}`, "Connection: close", ...Object.entries(headers).map(([k, v]) => `${k}: ${v}`)];
    sock.write(lines.join("\r\n") + "\r\n\r\n");
  });
}

const alive = async () => assert.equal(await raw("/__nexus/host"), 200);

test("Origin: null is refused, not a crash", async () => {
  assert.equal(await raw("/api/info", { Origin: "null" }), 403);
  await alive();
});

test("a malformed percent escape is refused, not a crash", async () => {
  assert.equal(await raw("/%"), 400);
  assert.equal(await raw("/%E0%A4%A"), 400);
  await alive();
});

test("a protocol-relative target never reaches another host", async () => {
  seen.length = 0;
  assert.equal(await raw("//attacker.example/api/x"), 400);
  assert.equal(seen.length, 0);
  await alive();
});

test("/api requests reach the daemon with its token", async () => {
  seen.length = 0;
  assert.equal(await raw("/api/info?x=1"), 200);
  assert.deepEqual(seen, [{ url: "/api/info?x=1", method: "GET", auth: "Bearer secret", body: "" }]);
});

test("the voice speak POST body and streamed WAV pass through the host proxy", async () => {
  seen.length = 0;
  finishVoiceStream = undefined;
  const response = await fetch(`http://127.0.0.1:${port}/api/voice/speak`, {
    method: "POST",
    headers: { "content-type": "application/json", accept: "audio/wav" },
    body: JSON.stringify({ session_id: "ses_voice" }),
  });
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("content-type"), "audio/wav");
  const reader = response.body.getReader();
  const first = await reader.read();
  assert.equal(Buffer.from(first.value).toString(), "first audio chunk");
  finishVoiceStream();
  const second = await reader.read();
  assert.equal(Buffer.from(second.value).toString(), "second audio chunk");
  assert.equal(second.done, false);
  assert.equal((await reader.read()).done, true);
  assert.deepEqual(seen, [{
    url: "/api/voice/speak", method: "POST", auth: "Bearer secret",
    body: JSON.stringify({ session_id: "ses_voice" }),
  }]);
});

test("an anonymous Core (NEXUS_HOST) is proxied without an Authorization header", async () => {
  const anonHome = fs.mkdtempSync(path.join(os.tmpdir(), "nsh-host-anon-"));
  fs.writeFileSync(path.join(anonHome, "daemon.json"), JSON.stringify({ url: `http://127.0.0.1:${daemonPort}`, pid: 1, token: "" }));
  const probe = net.createServer();
  const anonPort = await listen(probe);
  await new Promise((r) => probe.close(r));
  const anonHost = spawn(process.execPath, [path.join(here, "serve.mjs"), "--port", String(anonPort)], {
    env: { ...process.env, NEXUS10_HOME: anonHome, NEXUS_NSH_NO_START: "1" },
    stdio: ["ignore", "pipe", "pipe"],
  });
  try {
    await new Promise((r) => anonHost.stdout.once("data", r));
    seen.length = 0;
    const response = await fetch(`http://127.0.0.1:${anonPort}/api/info`);
    assert.equal(response.status, 200);
    assert.deepEqual(seen, [{ url: "/api/info", method: "GET", auth: undefined, body: "" }]);
  } finally {
    anonHost.kill();
    fs.rmSync(anonHome, { recursive: true, force: true });
  }
});

test("PWA mode serves the service worker and manifest for the installed app, and accepts the configured host", async () => {
  const staticDir = fs.mkdtempSync(path.join(os.tmpdir(), "nsh-pwa-static-"));
  fs.writeFileSync(path.join(staticDir, "index.html"), "<!doctype html><title>Nexus</title>");
  fs.writeFileSync(path.join(staticDir, "sw.js"), "self.addEventListener('install', () => {});\n");
  fs.writeFileSync(path.join(staticDir, "manifest.webmanifest"), "{}\n");
  const probe = net.createServer();
  const pwaPort = await listen(probe);
  await new Promise((r) => probe.close(r));
  const pwaHost = spawn(process.execPath, [path.join(here, "serve.mjs"), "--port", String(pwaPort), "--static", staticDir, "--pwa", "--allow-host", "nexus.example.ts.net:8443"], {
    env: { ...process.env, NEXUS10_HOME: home, NEXUS_NSH_NO_START: "1" },
    stdio: ["ignore", "pipe", "pipe"],
  });
  try {
    await new Promise((r) => pwaHost.stdout.once("data", r));
    const sw = await fetch(`http://127.0.0.1:${pwaPort}/sw.js`);
    assert.equal(sw.status, 200);
    assert.equal(sw.headers.get("content-type"), "text/javascript");
    assert.equal(sw.headers.get("service-worker-allowed"), "/");
    assert.equal(sw.headers.get("cache-control"), "no-cache");
    const manifest = await fetch(`http://127.0.0.1:${pwaPort}/manifest.webmanifest`);
    assert.equal(manifest.status, 200);
    assert.equal(manifest.headers.get("content-type"), "application/manifest+json");
    assert.equal(manifest.headers.get("cache-control"), "no-cache");
    // The Tailscale proxy forwards its own name; anything not configured stays refused.
    const allowed = await new Promise((resolve, reject) => {
      const sock = net.connect(pwaPort, "127.0.0.1");
      let data = "";
      sock.on("data", (c) => { data += c; });
      sock.on("end", () => resolve(Number(data.split(" ")[1])));
      sock.on("error", reject);
      sock.write(`GET / HTTP/1.1\r\nHost: nexus.example.ts.net:8443\r\nConnection: close\r\n\r\n`);
    });
    assert.equal(allowed, 200);
  } finally {
    pwaHost.kill();
    fs.rmSync(staticDir, { recursive: true, force: true });
  }
});

test("static text is served Brotli, gzip or identity as the client offers", async () => {
  const staticDir = fs.mkdtempSync(path.join(os.tmpdir(), "nsh-compress-static-"));
  const body = "console.log('x');\n".repeat(500);
  fs.writeFileSync(path.join(staticDir, "app.js"), body);
  const probe = net.createServer();
  const compressPort = await listen(probe);
  await new Promise((r) => probe.close(r));
  const compressHost = spawn(process.execPath, [path.join(here, "serve.mjs"), "--port", String(compressPort), "--static", staticDir], {
    env: { ...process.env, NEXUS10_HOME: home, NEXUS_NSH_NO_START: "1" },
    stdio: ["ignore", "pipe", "pipe"],
  });
  const get = (encoding) =>
    new Promise((resolve, reject) => {
      http
        .get({ host: "127.0.0.1", port: compressPort, path: "/app.js", headers: { "accept-encoding": encoding } }, (res) => {
          const chunks = [];
          res.on("data", (chunk) => chunks.push(chunk));
          res.on("end", () => resolve({ headers: res.headers, body: Buffer.concat(chunks) }));
        })
        .on("error", reject);
    });
  try {
    await new Promise((r) => compressHost.stdout.once("data", r));
    const br = await get("br");
    assert.equal(br.headers["content-encoding"], "br");
    assert.equal(br.headers.vary, "accept-encoding");
    assert.equal(Number(br.headers["content-length"]), br.body.length);
    assert.ok(br.body.length < body.length / 4);
    const gzip = await get("gzip");
    assert.equal(gzip.headers["content-encoding"], "gzip");
    assert.ok(gzip.body.length < body.length / 3);
    const plain = await get("identity");
    assert.equal(plain.headers["content-encoding"], undefined);
    assert.equal(plain.body.toString(), body);
    const etag = plain.headers.etag;
    const again = await new Promise((resolve, reject) => {
      http
        .get({ host: "127.0.0.1", port: compressPort, path: "/app.js", headers: { "accept-encoding": "identity", "if-none-match": etag } }, (res) => {
          res.resume();
          res.on("end", () => resolve(res.statusCode));
        })
        .on("error", reject);
    });
    assert.equal(again, 304);
  } finally {
    compressHost.kill();
    fs.rmSync(staticDir, { recursive: true, force: true });
  }
});
