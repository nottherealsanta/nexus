#!/usr/bin/env node
// Make the packaged NSH web build installable as the phone PWA (plans/63-pwa-experiment.md).
//
//   node scripts/pwa-assets.mjs [dist-pwa]
//
// Run after `nsh package App.tsx --target web --out dist-pwa`. It writes manifest.webmanifest, sw.js, stable
// 192/512/180 icons and the iOS standalone meta tags into dist-pwa/Nexus/. The service worker never intercepts /api/*
// (the event stream) and only caches shell responses network-first.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");
const out = process.argv[2] ?? "dist-pwa";
const appDir = path.join(root, out, "Nexus");
const iconsDir = path.join(appDir, "icons");
const brand = path.join(root, "..", "interface", "brand");
const theme = JSON.parse(fs.readFileSync(path.join(root, "gen", "theme.json"), "utf8")).cssVars;
const dark = theme.dark.background;
const light = theme.light.background;

if (!fs.existsSync(path.join(appDir, "index.html"))) {
  console.error(`pwa-assets: ${appDir}/index.html is missing (run the PWA build first)`);
  process.exit(1);
}

fs.mkdirSync(iconsDir, { recursive: true });
for (const [from, to] of [["nexus-192.png", "pwa-192.png"], ["nexus-512.png", "pwa-512.png"], ["nexus-180.png", "pwa-180.png"]]) {
  fs.copyFileSync(path.join(brand, from), path.join(iconsDir, to));
}

const manifest = {
  id: "./",
  name: "Nexus",
  short_name: "Nexus",
  description: "Nexus on your phone.",
  start_url: "./",
  scope: "./",
  display: "standalone",
  background_color: dark,
  theme_color: dark,
  icons: [
    { src: "icons/pwa-192.png", sizes: "192x192", type: "image/png", purpose: "any" },
    { src: "icons/pwa-512.png", sizes: "512x512", type: "image/png", purpose: "any" },
    { src: "icons/pwa-512.png", sizes: "512x512", type: "image/png", purpose: "maskable" },
  ],
};
fs.writeFileSync(path.join(appDir, "manifest.webmanifest"), JSON.stringify(manifest, null, 2) + "\n");

const sw = `// Nexus phone PWA service worker (plans/63-pwa-experiment.md).
// /api/* is the Core event stream and every Core request: never intercepted, never cached.
const SHELL = "nexus-pwa-v4";

self.addEventListener("install", (event) => {
  event.waitUntil(caches.open(SHELL).then((cache) => cache.addAll(["./", "./manifest.webmanifest"])).catch(() => {}).then(() => self.skipWaiting()));
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(keys.filter((key) => key !== SHELL).map((key) => caches.delete(key))))
      .then(() => self.clients.claim()),
  );
});

// Network first, so a running Core and a new build are never served stale; the shell is the only fallback.
self.addEventListener("fetch", (event) => {
  const request = event.request;
  const url = new URL(request.url);
  if (request.method !== "GET" || url.origin !== self.location.origin) return;
  if (url.pathname === "/api" || url.pathname.startsWith("/api/") || url.pathname === "/inspector") return;
  if (request.mode !== "navigate" && !/\\/(nsh|app|nsh-start|nsh-prefetch)[^/]*\\.(js|css|wasm)$/.test(url.pathname)) return;
  event.respondWith(
    fetch(request)
      .then((response) => {
        if (response.ok) caches.open(SHELL).then((cache) => cache.put(request, response.clone())).catch(() => {});
        return response;
      })
      .catch(() => caches.match(request).then((cached) => cached ?? caches.match("./"))),
  );
});

self.addEventListener("push", (event) => {
  let data = {};
  try { data = event.data ? event.data.json() : {}; } catch { data = { body: event.data ? event.data.text() : "" }; }
  const title = data.title || "Nexus";
  const body = data.body || "";
  event.waitUntil(self.registration.showNotification(title, {
    body,
    tag: data.tag || undefined,
    data: { sessionId: data.sessionId ?? null, kind: data.kind ?? null },
    icon: "icons/pwa-192.png",
    badge: "icons/pwa-192.png",
  }));
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const sessionId = event.notification.data?.sessionId ?? null;
  const target = sessionId ? "/?session=" + encodeURIComponent(sessionId) : "/";
  event.waitUntil((async () => {
    const clients = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
    for (const client of clients) {
      await client.focus();
      client.postMessage({ type: "nexus.open-session", sessionId });
      return;
    }
    await self.clients.openWindow(target);
  })());
});
`;
fs.writeFileSync(path.join(appDir, "sw.js"), sw);

let html = fs.readFileSync(path.join(appDir, "index.html"), "utf8");
// The generated head is close; make the standalone bits explicit and pin the colours to the phone's canvas.
html = html.replace(/<meta name="theme-color"[^>]*>\n?/g, "");
html = html.replace(/<link rel="manifest"[^>]*>\n?/g, "");
html = html.replace(/<link rel="apple-touch-icon"[^>]*>\n?/g, "");
html = html.replace(/(<meta name="viewport" content="[^"]*)"/, (all, head) => `${head.includes("viewport-fit=cover") ? head : `${head}, viewport-fit=cover`}"`);
const standalone = `
(function(){
  if(navigator.standalone!==true)return;
  document.documentElement.classList.add("nexus-pwa-standalone");
})();`;

// iOS 26/27 draws its scroll-edge blur over the status bar unless a full-width fixed element at the top declares an
// opaque colour (WebKit's "fixed container edge"). This 11px strip paints nothing (its background is clipped to no
// text) but gives WebKit the app's canvas colour, so the status bar becomes a solid band and the header stays sharp.
const topEdge = `
(function(){
  function tune(){
    var fields=document.querySelectorAll("textarea.nsh-field,input.nsh-field");
    for(var i=0;i<fields.length;i++){
      var f=fields[i];
      f.setAttribute("autocomplete","off");
      f.setAttribute("data-form-type","other");
      f.setAttribute("data-1p-ignore","true");
      f.setAttribute("data-lpignore","true");
      if(!f.getAttribute("name"))f.setAttribute("name","nexus-message");
    }
  }
  new MutationObserver(tune).observe(document.documentElement,{childList:true,subtree:true});
  document.addEventListener("DOMContentLoaded",tune);
  tune();
})();`;

const edgeStyle = `html.nexus-pwa-standalone #nexus-pwa-top-edge{position:fixed;top:0;left:0;right:0;height:11px;z-index:2147483647;pointer-events:none;background-color:${light};-webkit-background-clip:text;background-clip:text}
@media (prefers-color-scheme:dark){html.nexus-pwa-standalone #nexus-pwa-top-edge{background-color:${dark}}}
html.nexus-pwa-standalone:has(.nsh-root:not(.nsh-dark)) #nexus-pwa-top-edge{background-color:${light}}
html.nexus-pwa-standalone:has(.nsh-root.nsh-dark) #nexus-pwa-top-edge{background-color:${dark}}
html.nexus-pwa-standalone{overscroll-behavior-y:none}`;

const head = [
  `<link rel="manifest" href="manifest.webmanifest">`,
  `<link rel="apple-touch-icon" href="icons/pwa-180.png">`,
  `<meta name="theme-color" content="${light}" media="(prefers-color-scheme: light)">`,
  `<meta name="theme-color" content="${dark}" media="(prefers-color-scheme: dark)">`,
  `<meta name="apple-mobile-web-app-capable" content="yes">`,
  `<meta name="mobile-web-app-capable" content="yes">`,
  `<meta name="apple-mobile-web-app-status-bar-style" content="default">`,
  `<meta name="apple-mobile-web-app-title" content="Nexus">`,
  `<style>html,body{height:100%}@supports (height:100dvh){html,body{height:100dvh}}input,textarea,select{font-size:16px !important}${edgeStyle}</style>`,
  `<script>${standalone}</script>`,
  `<script>${topEdge}</script>`,
  `<script>if("serviceWorker" in navigator)navigator.serviceWorker.register("/sw.js",{scope:"/"}).catch(()=>{})</script>`,
].join("\n");
html = html.replace("<body>", '<body>\n<div id="nexus-pwa-top-edge" aria-hidden="true"></div>');
html = html.replace("</head>", `${head}\n</head>`);
fs.writeFileSync(path.join(appDir, "index.html"), html);

console.log(`pwa-assets: manifest.webmanifest, sw.js and icons written to ${appDir}`);
