// Nexus extension service worker (plans 62.4-62.5).
//
// Core writes config.json ({core, token}) into this extension at each browser launch. The worker keeps a WebSocket to
// Core, receives which pages (CDP target ids) belong to which session, maps its own tab ids to those target ids with
// chrome.debugger.getTargets (never attach: no "is debugging this browser" bar) and tells each content script what to
// show. Page scripts never see the token or talk to Core: only content scripts of this extension reach this worker.
//
// MV3 workers are suspended when idle. An open WebSocket with traffic every 20 s keeps this one alive; the alarm and
// the reconnect timer bring it back if Core restarts or the worker was stopped anyway.

let cfg = null;
let ws = null;
let backoff = 1000;
let ready = false;
let state = { targets: {}, control: null };
let waiters = [];
const sent = new Map(); // tabId -> JSON of the last view delivered to that tab's content script

async function loadConfig() {
  try {
    const res = await fetch(chrome.runtime.getURL('config.json'));
    cfg = await res.json();
  } catch (_) {
    cfg = null;
  }
}

function setReady(value) {
  ready = value;
  if (value) {
    const pending = waiters;
    waiters = [];
    pending.forEach((resolve) => resolve());
  }
}

function connect() {
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) return;
  loadConfig().then(() => {
    if (!cfg || !cfg.core || !cfg.token) return;
    let sock;
    try {
      sock = new WebSocket(cfg.core.replace(/^http/, 'ws') + '/api/browser/ext/connect');
    } catch (_) {
      return;
    }
    ws = sock;
    sock.onopen = () => sock.send(JSON.stringify({ type: 'hello', token: cfg.token }));
    sock.onmessage = (event) => {
      let msg;
      try { msg = JSON.parse(event.data); } catch (_) { return; }
      if (msg && msg.type === 'state') {
        backoff = 1000;
        state = { targets: msg.targets || {}, control: msg.control || null };
        setReady(true);
        broadcast();
      }
    };
    sock.onclose = () => {
      if (ws !== sock) return;
      ws = null;
      state = { targets: {}, control: null };
      setReady(false);
      broadcast();
      setTimeout(connect, backoff);
      backoff = Math.min(backoff * 2, 10000);
    };
    sock.onerror = () => {};
  });
}

setInterval(() => {
  if (ws && ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ type: 'ping' }));
}, 20000);
chrome.alarms.create('nexus-keepalive', { periodInMinutes: 0.5 });
chrome.alarms.onAlarm.addListener(() => connect());
chrome.runtime.onStartup.addListener(connect);
chrome.runtime.onInstalled.addListener(connect);

// tabId -> CDP target id, from the browser itself (a page cannot influence it).
async function tabTargets() {
  const map = new Map();
  try {
    for (const t of await chrome.debugger.getTargets()) {
      if (t.type === 'page' && t.tabId != null) map.set(t.tabId, t.id);
    }
  } catch (_) {}
  return map;
}

function viewFor(tabId, map) {
  const target = map.get(tabId);
  const entry = target && state.targets[target];
  if (!entry) return { owned: false };
  return { owned: true, target, session: entry.session, title: entry.title, working: !!entry.working, control: entry.control || null };
}

async function broadcast() {
  const map = await tabTargets();
  const tabs = await chrome.tabs.query({});
  const alive = new Set();
  for (const tab of tabs) {
    alive.add(tab.id);
    const view = viewFor(tab.id, map);
    const encoded = JSON.stringify(view);
    if (sent.get(tab.id) === encoded) continue;
    if (!sent.has(tab.id) && !view.owned) continue; // unowned tabs are told nothing
    try {
      await chrome.tabs.sendMessage(tab.id, { type: 'view', view });
      sent.set(tab.id, encoded);
    } catch (_) {}
  }
  for (const id of [...sent.keys()]) if (!alive.has(id)) sent.delete(id);
}

function waitReady(ms) {
  if (ready) return Promise.resolve();
  return new Promise((resolve) => {
    waiters.push(resolve);
    setTimeout(resolve, ms);
  });
}

function b64(buffer) {
  const bytes = new Uint8Array(buffer);
  let out = '';
  for (let i = 0; i < bytes.length; i += 0x8000) out += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
  return btoa(out);
}

// The visible tab, cropped to the union of the pins (plus a margin), at most 1600 px on a side.
async function captureCrop(tab, pins, vw, vh) {
  const current = await chrome.tabs.get(tab.id);
  if (!current.active) throw new Error('not the visible tab'); // captureVisibleTab shows the window's active tab only
  const shot = await chrome.tabs.captureVisibleTab(tab.windowId, { format: 'png' });
  const bitmap = await createImageBitmap(await (await fetch(shot)).blob());
  const sx = bitmap.width / vw;
  const sy = bitmap.height / vh;
  let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
  for (const p of pins) {
    x0 = Math.min(x0, p.x); y0 = Math.min(y0, p.y);
    x1 = Math.max(x1, p.x + p.w); y1 = Math.max(y1, p.y + p.h);
  }
  const pad = 24;
  x0 = Math.max(0, x0 - pad); y0 = Math.max(0, y0 - pad);
  x1 = Math.min(vw, x1 + pad); y1 = Math.min(vh, y1 + pad);
  if (!(x1 - x0 > 8 && y1 - y0 > 8)) { x0 = 0; y0 = 0; x1 = vw; y1 = vh; } // pins off screen: the whole view
  const w = (x1 - x0) * sx;
  const h = (y1 - y0) * sy;
  const scale = Math.min(1, 1600 / Math.max(w, h));
  const canvas = new OffscreenCanvas(Math.max(1, Math.round(w * scale)), Math.max(1, Math.round(h * scale)));
  canvas.getContext('2d').drawImage(bitmap, x0 * sx, y0 * sy, w, h, 0, 0, canvas.width, canvas.height);
  let blob = await canvas.convertToBlob({ type: 'image/png' });
  if (blob.size > 6 * 1024 * 1024) blob = await canvas.convertToBlob({ type: 'image/jpeg', quality: 0.85 });
  return { mime: blob.type, data: b64(await blob.arrayBuffer()) };
}

async function sendComment(msg, sender) {
  const tab = sender.tab;
  const map = await tabTargets();
  const target = map.get(tab.id);
  if (!target || !state.targets[target]) return { ok: false, error: 'This tab does not belong to a Nexus session.' };
  if (!cfg) await loadConfig();
  const pins = Array.isArray(msg.pins) ? msg.pins.slice(0, 20) : [];
  let image = null;
  try {
    image = await captureCrop(tab, pins, msg.vw, msg.vh);
  } catch (_) {} // an unreadable tab (minimised, protected): the text still goes
  const res = await fetch(cfg.core + '/api/browser/ext/comment', {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: 'Bearer ' + cfg.token },
    body: JSON.stringify({ target, url: tab.url || '', title: tab.title || '', pins, image }),
  });
  if (!res.ok) {
    let error = 'Nexus refused the comment (' + res.status + ').';
    try { error = (await res.json()).error || error; } catch (_) {}
    return { ok: false, error };
  }
  return { ok: true, title: state.targets[target].title };
}

// Take control / hand back, for the tab the message came from (the worker, not the page, says which target).
async function setControl(action, sender) {
  const target = (await tabTargets()).get(sender.tab.id);
  if (!target || !state.targets[target]) return { ok: false, error: 'This tab does not belong to a Nexus session.' };
  if (!cfg) await loadConfig();
  const res = await fetch(cfg.core + '/api/browser/ext/control', {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: 'Bearer ' + cfg.token },
    body: JSON.stringify({ target, action }),
  });
  return { ok: res.ok };
}

chrome.runtime.onMessage.addListener((msg, sender, respond) => {
  if (sender.id !== chrome.runtime.id || !sender.tab || !msg) return false;
  if (msg.type === 'control' && (msg.action === 'take' || msg.action === 'release')) {
    setControl(msg.action, sender).then(respond, () => respond({ ok: false }));
    return true;
  }
  if (msg.type === 'input') { // the user is working in a controlled tab: keeps control from timing out
    tabTargets().then((map) => {
      const target = map.get(sender.tab.id);
      if (target && ws && ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ type: 'input', target }));
    });
    return false;
  }
  if (msg.type === 'hello') {
    waitReady(3000).then(async () => respond({ view: viewFor(sender.tab.id, await tabTargets()) }));
    return true;
  }
  if (msg.type === 'comment') {
    sendComment(msg, sender).then(respond, (e) => respond({ ok: false, error: String(e && e.message || e) }));
    return true;
  }
  return false;
});

chrome.action.onClicked.addListener((tab) => {
  chrome.tabs.sendMessage(tab.id, { type: 'inspect', toggle: true }).catch(() => {});
});
chrome.tabs.onRemoved.addListener((id) => sent.delete(id));
chrome.tabs.onUpdated.addListener((id, info) => { if (info.status === 'loading') sent.delete(id); });

connect();
