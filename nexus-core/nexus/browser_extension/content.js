// Nexus extension content script (plans 62.4-62.5): the agent overlay and point-and-comment.
//
// It shows something only on a page a Nexus session owns (the service worker says so, from the browser's own tab ->
// target mapping). Everything lives in a closed shadow root under a fixed, pointer-events:none host, so it takes no
// part in the page's layout and never intercepts the agent's clicks. The top bar's buttons are hit-tested by
// hand and ignored while the agent is acting. Page scripts can dispatch `nexus-agent` events
// themselves; the worst that does is draw a cursor, and no event carries a secret or can make Core do anything.
(() => {
  if (window.top !== window) return;

  const CSS_TEXT = `
    :host { all: initial; --n-accent: #818cf8; --n-accent-strong: #6366f1; --n-accent-deep: #4f46e5;
      --n-text: #f4f4f5; --n-muted: #a1a1aa; --n-border: rgba(255,255,255,.12);
      --n-surface: rgba(20,20,24,.86); --n-radius: 12px; --n-ease-out: cubic-bezier(.23,1,.32,1); }
    * { box-sizing: border-box; font: 12px/1.35 system-ui, -apple-system, "Segoe UI", sans-serif; letter-spacing: 0;
      -webkit-font-smoothing: antialiased; }
    button { font: inherit; color: inherit; border: 0; background: none; padding: 0; cursor: pointer; }
    button:focus-visible { outline: 2px solid var(--n-accent); outline-offset: 2px; }

    /* viewport edge glow while the agent is working */
    .edge { position: fixed; inset: 0; pointer-events: none; opacity: 0; transition: opacity .35s ease; }
    .edge::before { content: ""; position: absolute; inset: 0;
      box-shadow: inset 0 0 0 2px rgba(129,140,248,.9), inset 0 0 44px rgba(99,102,241,.3); }
    .edge.on { opacity: 1; }
    .edge.on::before { animation: edgebreath 4.6s ease-in-out infinite; }

    /* compact floating bar */
    .topbar { position: fixed; top: 8px; left: 50%; transform: translate(-50%, -6px); display: flex; align-items: center;
      height: 38px; max-width: calc(100vw - 24px); padding: 0 7px 0 12px; border-radius: 12px;
      border: 1px solid rgba(255,255,255,.08); background: rgba(18,18,22,.93);
      -webkit-backdrop-filter: blur(20px) saturate(1.4); backdrop-filter: blur(20px) saturate(1.4);
      color: var(--n-text); box-shadow: 0 1px 0 rgba(255,255,255,.04) inset, 0 10px 30px rgba(0,0,0,.35),
        0 2px 8px rgba(0,0,0,.22); opacity: 0; white-space: nowrap; pointer-events: none;
      font-size: clamp(13px, .18vw + 11px, 15px); will-change: transform, opacity;
      transition: opacity 180ms var(--n-ease-out), transform 180ms var(--n-ease-out), width 180ms var(--n-ease-out); }
    .topbar.on { opacity: 1; transform: translate(-50%, 0); }
    .topbar * { font: inherit; }
    .inner { display: flex; align-items: center; gap: 8px; min-width: 0; overflow: hidden;
      transition: opacity 100ms ease; }
    .topbar.swapping .inner { opacity: 0; }
    .glyph { flex: none; width: 16px; height: 16px; color: #a5b4fc; }
    .dot { flex: none; position: relative; width: 6px; height: 6px; border-radius: 50%; background: #71717a; }
    .topbar.working .dot { background: var(--n-accent); }
    .topbar.working .dot::after { content: ""; position: absolute; inset: -3px; border-radius: 50%;
      border: 1px solid rgba(129,140,248,.6); animation: dotring 2.2s ease-out infinite; }
    .topbar.wants .dot { background: #f59e0b; }
    .topbar.mine .glyph { color: var(--n-muted); }
    .ident { flex: none; font-weight: 500; color: var(--n-text); }
    .divider { flex: none; width: 1px; height: 14px; background: rgba(255,255,255,.12); }
    .title { min-width: 0; max-width: 32ch; overflow: hidden; text-overflow: ellipsis; color: var(--n-muted); }
    .topbar.hot .title { max-width: none; color: #d4d4d8; }
    .status { flex: none; min-width: 42px; font-size: 11px; color: #8b8b96; font-variant-numeric: tabular-nums; }
    .actions { flex: none; display: flex; align-items: center; gap: 2px; margin-left: 2px; }
    .topbar .btn { display: inline-flex; align-items: center; gap: 5px; height: 28px; padding: 0 8px; border-radius: 8px;
      background: transparent; color: #d4d4d8; font-size: 12px; font-weight: 500; line-height: 1;
      pointer-events: auto; transition: background-color .12s ease, color .12s ease, transform .12s var(--n-ease-out); }
    .topbar .btn svg { width: 14px; height: 14px; flex: none; }
    @media (hover: hover) and (pointer: fine) {
      .topbar .btn:hover { background: rgba(255,255,255,.08); color: #fff; }
      .topbar .btn.primary:hover { background: var(--n-accent-deep); }
    }
    .topbar .btn:active { transform: scale(.97); }
    .topbar .btn.primary { background: var(--n-accent-strong); color: #fff; }
    .topbar .btn .kbd { margin-left: 1px; padding: 1px 4px; font-size: 9px; color: #a1a1aa;
      border-color: rgba(255,255,255,.08); background: rgba(255,255,255,.06); }
    .kbd { flex: none; padding: 2px 5px; border-radius: 5px; border: 1px solid rgba(255,255,255,.1);
      background: rgba(255,255,255,.05); color: var(--n-muted); font-size: 10px; line-height: 1.2; }

    /* agent cursor and ripples (unchanged behaviour) */
    .cursor { position: fixed; left: 0; top: 0; width: 22px; height: 22px; opacity: 0; transform: translate(-60px,-60px);
      transition: transform .26s cubic-bezier(.22,.8,.3,1), opacity .35s; filter: drop-shadow(0 1px 2px rgba(0,0,0,.4)); }
    .cursor.on { opacity: 1; }
    .ripple { position: fixed; width: 36px; height: 36px; margin: -18px 0 0 -18px; border-radius: 50%;
      border: 2px solid var(--n-accent); background: rgba(129,140,248,.18); animation: ripple .6s ease-out forwards; }
    .ripple.key { width: 22px; height: 22px; margin: -11px 0 0 -11px; border-color: #34d399; background: rgba(52,211,153,.18); }

    /* hover highlight, drag region and pins */
    .hoverbox { position: fixed; left: 0; top: 0; border: 1.5px solid rgba(129,140,248,.95); border-radius: 8px;
      background: rgba(99,102,241,.1); box-shadow: 0 0 0 1px rgba(129,140,248,.18) inset, 0 6px 20px rgba(79,70,229,.18);
      opacity: 0; pointer-events: none; transition: transform 140ms var(--n-ease-out), width 140ms var(--n-ease-out),
        height 140ms var(--n-ease-out), opacity 120ms ease; }
    .hoverbox.on { opacity: 1; }
    .hoverbox.instant { transition: none !important; }
    .tag { position: absolute; left: 0; bottom: calc(100% + 6px); max-width: min(320px, 60vw); padding: 4px 8px;
      border-radius: 7px; border: 1px solid var(--n-border); background: rgba(20,20,24,.92); color: #e4e4e7;
      box-shadow: 0 4px 14px rgba(0,0,0,.28); font-size: 11px; font-weight: 500; line-height: 1.2;
      white-space: nowrap; overflow: hidden; text-overflow: ellipsis; pointer-events: none; }
    .hoverbox.tag-below .tag { bottom: auto; top: calc(100% + 6px); }
    .hoverbox.tag-right .tag { left: auto; right: 0; }
    .dragbox { position: fixed; left: 0; top: 0; display: none; border: 1.5px dashed rgba(129,140,248,.95);
      border-radius: 8px; background: rgba(99,102,241,.08); pointer-events: none; }
    .pin { position: fixed; left: 0; top: 0; border: 1.5px solid rgba(129,140,248,.95); border-radius: 8px;
      background: rgba(99,102,241,.08); pointer-events: none; transition: border-color .14s ease, box-shadow .14s ease; }
    .pin.active { border-color: #c7d2fe; box-shadow: 0 0 0 3px rgba(99,102,241,.2); }
    .badge { position: absolute; left: -10px; top: -10px; width: 24px; height: 24px; border-radius: 8px;
      display: flex; align-items: center; justify-content: center; background: var(--n-accent-strong); color: #fff;
      font-size: 11px; font-weight: 700; line-height: 1; border: 1px solid rgba(255,255,255,.25);
      box-shadow: 0 4px 12px rgba(0,0,0,.3); pointer-events: auto; cursor: pointer;
      transition: background-color .12s ease, transform .12s var(--n-ease-out); }
    @media (hover: hover) and (pointer: fine) { .badge:hover { background: var(--n-accent-deep); } }
    .badge:active { transform: scale(.94); }

    /* comment popover, anchored to its pin */
    .popover { position: fixed; left: 0; top: 0; width: min(380px, calc(100vw - 24px)); max-height: min(60vh, 420px);
      display: flex; flex-direction: column; gap: 10px; padding: 12px; border-radius: var(--n-radius); overflow: auto;
      border: 1px solid var(--n-border); background: rgba(20,20,24,.9);
      -webkit-backdrop-filter: blur(18px) saturate(1.25); backdrop-filter: blur(18px) saturate(1.25);
      color: var(--n-text); box-shadow: 0 1px 0 rgba(255,255,255,.06) inset, 0 18px 44px rgba(0,0,0,.42),
        0 4px 12px rgba(0,0,0,.28); opacity: 0; visibility: hidden;
      transform: translate(var(--enter-x, 0), var(--enter-y, 0)) scale(.96);
      transform-origin: top center; pointer-events: none;
      transition: opacity 90ms ease, transform 90ms ease, visibility 0s linear 90ms; }
    .popover.open { opacity: 1; visibility: visible; transform: none; pointer-events: auto;
      transition: opacity 150ms var(--n-ease-out), transform 150ms var(--n-ease-out), visibility 0s; }
    .popover[data-side="bottom"] { --enter-y: -4px; transform-origin: top center; }
    .popover[data-side="top"] { --enter-y: 4px; transform-origin: bottom center; }
    .popover[data-side="right"] { --enter-x: -4px; transform-origin: left center; }
    .popover[data-side="left"] { --enter-x: 4px; transform-origin: right center; }
    .pop-head { display: flex; align-items: center; gap: 8px; min-width: 0; }
    .pop-num { flex: none; min-width: 22px; height: 22px; padding: 0 6px; border-radius: 7px; background: var(--n-accent-strong);
      color: #fff; font-size: 11px; font-weight: 700; display: flex; align-items: center; justify-content: center; }
    .pop-label { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
      font-size: 12px; font-weight: 600; color: #e4e4e7; }
    .pop-remove { flex: none; width: 26px; height: 26px; border-radius: 8px; display: flex; align-items: center;
      justify-content: center; color: var(--n-muted); font-size: 16px; line-height: 1;
      transition: background-color .12s ease, color .12s ease, transform .12s var(--n-ease-out); }
    @media (hover: hover) and (pointer: fine) { .pop-remove:hover { background: rgba(255,255,255,.1); color: #fff; } }
    .pop-remove:active { transform: scale(.94); }
    .voice { display: none; align-items: center; gap: 8px; padding: 7px 9px; border-radius: 8px;
      border: 1px solid rgba(129,140,248,.22); background: rgba(99,102,241,.12); color: #c7d2fe; font-size: 11px; }
    .voice.on { display: flex; }
    .voice-icon { flex: none; width: 14px; height: 14px; }
    .voice-text { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
    .voice-bars { flex: none; display: flex; align-items: flex-end; gap: 2px; height: 12px; }
    .voice-bars span { width: 2px; height: 100%; border-radius: 1px; background: currentColor; transform-origin: bottom;
      animation: voicebar 1s ease-in-out infinite; }
    .voice-bars span:nth-child(2) { animation-delay: .15s; }
    .voice-bars span:nth-child(3) { animation-delay: .3s; }
    .voice.transcribing .voice-bars span { animation-duration: .75s; opacity: .72; }
    .voice.empty { border-color: rgba(245,158,11,.3); background: rgba(245,158,11,.12); color: #fbbf24; }
    .voice.empty .voice-bars { display: none; }
    .pop-input { width: 100%; min-height: 72px; padding: 9px 11px; border-radius: 9px; resize: none;
      border: 1px solid var(--n-border); background: rgba(0,0,0,.28); color: var(--n-text);
      font-size: 13px; line-height: 1.45; outline: none;
      transition: border-color .12s ease, box-shadow .12s ease; }
    .pop-input::placeholder { color: #71717a; }
    .pop-input:focus { border-color: rgba(129,140,248,.8); box-shadow: 0 0 0 3px rgba(99,102,241,.22); }
    .pop-foot { display: flex; align-items: center; justify-content: space-between; gap: 10px; }
    .pop-hint { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
      font-size: 11px; color: var(--n-muted); }
    .pop-actions { flex: none; display: flex; align-items: center; gap: 6px; }
    .pop-send, .pop-stack { flex: none; padding: 7px 14px; border-radius: 9px; border: 1px solid rgba(255,255,255,.16);
      font-size: 12px; font-weight: 600;
      transition: background-color .12s ease, opacity .12s ease, transform .12s var(--n-ease-out); }
    .pop-send { background: var(--n-accent-strong); color: #fff; }
    @media (hover: hover) and (pointer: fine) { .pop-send:hover { background: var(--n-accent-deep); } }
    .pop-send:active { transform: scale(.97); }
    .pop-send[disabled] { opacity: .45; cursor: default; transform: none; }
    .pop-stack { padding: 7px 12px; background: rgba(255,255,255,.06); color: #e4e4e7; }
    @media (hover: hover) and (pointer: fine) { .pop-stack:hover { background: rgba(255,255,255,.13); } }
    .pop-stack:active { transform: scale(.97); }
    .pop-stack[disabled] { opacity: .45; cursor: default; transform: none; }

    .toast { position: fixed; left: 50%; top: 64px; transform: translateX(-50%); display: flex; align-items: center;
      gap: 10px; padding: 7px 12px; border-radius: 10px; border: 1px solid var(--n-border);
      background: rgba(20,20,24,.92); color: var(--n-text); -webkit-backdrop-filter: blur(16px); backdrop-filter: blur(16px);
      box-shadow: 0 12px 32px rgba(0,0,0,.32); font-size: 12px; white-space: nowrap; pointer-events: auto; }
    .toast.err { background: #7f1d1d; }
    .toast-retry { flex: none; padding: 3px 8px; border-radius: 6px; background: rgba(255,255,255,.16); color: #fff;
      font-size: 11px; font-weight: 600; transition: background-color .12s ease, transform .12s var(--n-ease-out); }
    @media (hover: hover) and (pointer: fine) { .toast-retry:hover { background: rgba(255,255,255,.26); } }
    .toast-retry:active { transform: scale(.97); }
    @keyframes dotring { 0% { transform: scale(.65); opacity: .8; } 70%, 100% { transform: scale(1.9); opacity: 0; } }
    @keyframes voicebar { 0%, 100% { transform: scaleY(.35); } 50% { transform: scaleY(1); } }
    @keyframes edgebreath { 0%, 100% { opacity: .72; } 50% { opacity: 1; } }
    @keyframes ripple { from { transform: scale(.3); opacity: 1; } to { transform: scale(1.5); opacity: 0; } }
    @media (prefers-reduced-motion: reduce) {
      *, *::before, *::after { animation: none !important; transition: none !important; }
    }
  `;

  let view = { owned: false };
  let host = null;
  let root = null;
  let els = {};
  let agentUntil = 0;
  let fadeTimer = 0;
  let inspect = false;
  let pins = [];
  let down = null;
  let drag = false;
  let frame = 0;
  let moveFrame = 0;
  let pointer = null;
  let hoverTarget = null;
  let hoverRect = null;
  let hoverVisible = false;
  let popPin = null;
  let popBaseline = '';
  let popSize = null;
  let popPos = { left: null, top: null };
  let barKey = '';
  let barTimer = 0;
  let barWidthTimer = 0;
  let barState = null;
  let sendSeq = 0;
  const sends = new Map();
  let sendHides = 0;
  let agentHidden = false;
  let voice = null;
  let voiceEmptyTimer = 0;
  let spaceHold = null;
  let spaceTimer = 0;

  const MAX_PINS = 20; // Core refuses a comment with more pins
  const MOD_KEY = /Mac|iPhone|iPad/.test(navigator.platform || '') ? '⌘' : 'Ctrl+';

  const el = (tag, cls, text) => {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text != null) node.textContent = text;
    return node;
  };
  const svgIcon = (d, filled) => {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('aria-hidden', 'true');
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    path.setAttribute('d', d);
    if (filled) path.setAttribute('fill', 'currentColor');
    else {
      path.setAttribute('fill', 'none');
      path.setAttribute('stroke', 'currentColor');
      path.setAttribute('stroke-width', '1.6');
      path.setAttribute('stroke-linecap', 'round');
      path.setAttribute('stroke-linejoin', 'round');
    }
    svg.appendChild(path);
    return svg;
  };
  const ICON = {
    sparkle: 'M12 2.7l1.9 6a2.2 2.2 0 0 0 1.4 1.4l6 1.9-6 1.9a2.2 2.2 0 0 0-1.4 1.4l-1.9 6-1.9-6a2.2 2.2 0 0 0-1.4-1.4l-6-1.9 6-1.9a2.2 2.2 0 0 0 1.4-1.4z',
    comment: 'M20 11.5a7.5 7.5 0 0 1-11 6.6L4.5 19.5l1.4-4.4A7.5 7.5 0 1 1 20 11.5z',
    cursor: 'M5 3.5l6.2 16 2.2-6.1 6.1-2.2z',
    back: 'M9 14l-5-5 5-5M4 9h9.5a5.5 5.5 0 0 1 5.5 5.5V17',
    check: 'M5 12.5l4.5 4.5L19 7.5',
    mic: 'M12 3a3 3 0 0 0-3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3zM5 11a7 7 0 0 0 14 0M12 18v3M9 21h6',
  };
  const IS_MAC = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent || '');
  const COMMAND_KEY = IS_MAC ? '⌥⇧C' : 'Alt+Shift+C';
  const inHost = (e) => !!host && e.composedPath().includes(host);
  const agentActive = () => Date.now() < agentUntil;

  // -- the overlay -----------------------------------------------------------------------------------------------

  function ensure() {
    if (host && host.isConnected) return;
    host = document.createElement('nexus-overlay');
    host.style.cssText = 'all:initial;position:fixed;inset:0;z-index:2147483647;pointer-events:none;display:block;contain:layout style;';
    root = host.attachShadow({ mode: 'closed' });
    try {
      const sheet = new CSSStyleSheet(); // adopted sheets are not subject to the page's style-src
      sheet.replaceSync(CSS_TEXT);
      root.adoptedStyleSheets = [sheet];
    } catch (_) {
      root.appendChild(el('style', null, CSS_TEXT));
    }
    const mkBtn = (cls, d, label, filled) => {
      const b = el('button', cls);
      b.type = 'button';
      b.append(svgIcon(d, filled), el('span', null, label));
      return b;
    };
    const glyph = svgIcon(ICON.sparkle, true);
    glyph.classList.add('glyph');
    els = {
      bar: el('div', 'topbar'), inner: el('div', 'inner'),
      ident: el('span', 'ident'), dot: el('span', 'dot'), divider: el('span', 'divider'),
      title: el('span', 'title'), status: el('span', 'status'), actions: el('div', 'actions'),
      btn: mkBtn('btn', ICON.comment, 'Comment'), take: mkBtn('btn', ICON.cursor, 'Take control'),
      handback: mkBtn('btn primary', ICON.back, 'Hand back'), done: mkBtn('btn', ICON.check, 'Done'),
      kbd: el('span', 'kbd', 'Esc'), shortcut: el('span', 'kbd shortcut', 'C'),
      cursor: el('div', 'cursor'), layer: el('div'), edge: el('div', 'edge'),
    };
    els.btn.title = `Comment (${COMMAND_KEY})`;
    els.shortcut.title = `Press C to comment; Chrome command ${COMMAND_KEY}`;
    els.btn.appendChild(els.shortcut);
    els.btn.addEventListener('click', (e) => {
      if (!e.isTrusted || !view.owned || agentActive()) return;
      e.stopPropagation();
      (inspect ? stopInspect : startInspect)();
    });
    els.take.addEventListener('click', (e) => {
      if (!e.isTrusted || !view.owned || agentActive()) return;
      e.stopPropagation();
      control('take');
    });
    els.handback.addEventListener('click', (e) => {
      if (!e.isTrusted || !view.owned) return;
      e.stopPropagation();
      control('release');
    });
    els.done.addEventListener('click', (e) => {
      if (!e.isTrusted) return;
      e.stopPropagation();
      stopInspect();
    });
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('viewBox', '0 0 24 24');
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    path.setAttribute('d', 'M3 2l7 18 2.5-7.5L20 10z');
    path.setAttribute('fill', '#6366f1');
    path.setAttribute('stroke', '#fff');
    path.setAttribute('stroke-width', '1.5');
    svg.appendChild(path);
    els.cursor.appendChild(svg);
    els.actions.append(els.btn, els.take, els.handback, els.kbd, els.done);
    els.inner.append(glyph, els.dot, els.ident, els.divider, els.title, els.status, els.actions);
    els.bar.append(els.inner);
    root.append(els.layer, els.cursor, els.edge, els.bar);
    document.documentElement.appendChild(host);
    requestAnimationFrame(() => { if (els.bar) els.bar.classList.add('on'); });
  }

  function destroy() {
    stopInspect();
    clearTimeout(barTimer);
    clearTimeout(barWidthTimer);
    barTimer = barWidthTimer = 0;
    barKey = '';
    barState = null;
    if (host) host.remove();
    host = root = null;
    els = {};
  }

  function render() {
    if (!view.owned) { destroy(); return; }
    ensure();
    const title = (view.title || 'session').slice(0, 60);
    const control = view.control;
    const user = !!control && control.controller === 'user';
    const wants = user && !!control.wants;
    const working = !!view.working && !user;
    const mode = inspect ? 'inspect' : user ? (wants ? 'wants' : 'mine') : (working ? 'working' : 'idle');
    barState = { mode, title, working, wants, countdown: control ? control.countdown : null };
    els.edge.classList.toggle('on', working);
    els.bar.classList.toggle('working', working);
    els.bar.classList.toggle('hot', inspect);
    els.bar.classList.toggle('mine', user);
    els.bar.classList.toggle('wants', wants);
    const key = `${mode}|${title}`;
    if (!barKey) { barKey = key; applyBar(); return; }
    if (key === barKey) { if (!barTimer) applyBar(); return; }
    barKey = key;
    animateBarChange();
  }

  function applyBar() {
    const s = barState;
    if (!s || !els.ident) return;
    const inspecting = s.mode === 'inspect';
    const mine = s.mode === 'mine';
    const wants = s.mode === 'wants';
    els.ident.textContent = inspecting ? 'Comment' : mine ? "You're in control" : wants ? 'Agent wants control' : 'Nexus agent';
    els.title.textContent = inspecting ? 'Click an element or drag a region' : s.title;
    els.dot.style.display = inspecting ? 'none' : '';
    els.dot.title = wants ? 'The agent wants control back' : mine ? 'You are in control' : (s.working ? 'The agent is working' : 'The agent is idle');
    els.status.style.display = mine || inspecting ? 'none' : '';
    els.status.textContent = inspecting
      ? ''
      : wants ? (s.countdown != null ? `back in ${s.countdown}s` : 'waiting') : (s.working ? 'working' : 'idle');
    els.btn.style.display = inspecting || mine || wants ? 'none' : '';
    els.take.style.display = inspecting || mine || wants ? 'none' : '';
    els.handback.style.display = mine || wants ? '' : 'none';
    els.kbd.style.display = inspecting ? '' : 'none';
    els.done.style.display = inspecting ? '' : 'none';
  }

  function animateBarChange() {
    if (!els.bar) return;
    clearTimeout(barTimer);
    clearTimeout(barWidthTimer);
    els.bar.classList.add('swapping');
    barTimer = setTimeout(() => {
      barTimer = 0;
      if (!els.bar) return;
      const oldW = els.bar.offsetWidth;
      els.bar.style.width = oldW + 'px';
      applyBar();
      els.bar.style.width = 'auto';
      const natural = els.bar.offsetWidth;
      els.bar.style.width = oldW + 'px';
      void els.bar.offsetWidth;
      els.bar.style.width = natural + 'px';
      els.bar.classList.remove('swapping');
      barWidthTimer = setTimeout(() => { if (els.bar) els.bar.style.width = ''; }, 200);
    }, 80);
  }

  function moveCursor(x, y) {
    els.cursor.style.transform = `translate(${x}px, ${y}px)`;
    els.cursor.classList.add('on');
    clearTimeout(fadeTimer);
    fadeTimer = setTimeout(() => els.cursor && els.cursor.classList.remove('on'), 2600);
  }

  function ripple(x, y, key) {
    const r = el('div', key ? 'ripple key' : 'ripple');
    r.style.left = x + 'px';
    r.style.top = y + 'px';
    r.addEventListener('animationend', () => r.remove());
    els.layer.appendChild(r);
  }

  function focusPoint(selector) {
    let target = null;
    try { if (selector) target = document.querySelector(selector); } catch (_) {}
    target = target || document.activeElement;
    if (target && target !== document.body && target !== document.documentElement) {
      const r = target.getBoundingClientRect();
      return { x: r.left + Math.min(r.width / 2, 120), y: r.top + r.height / 2 };
    }
    return null;
  }

  window.addEventListener('nexus-agent', (e) => {
    let d;
    try { d = JSON.parse(e.detail); } catch (_) { return; }
    if (!d || typeof d.k !== 'string' || !host) return;
    if (d.k === 'hide') { agentHidden = true; host.style.visibility = 'hidden'; return; }
    if (d.k === 'show') { agentHidden = false; if (!sendHides) host.style.visibility = 'visible'; return; }
    if (!view.owned) return;
    if (view.control && view.control.controller === 'user') { e.preventDefault(); return; } // the wrapper refuses the action
    agentUntil = Date.now() + 1500;
    let at = null;
    if ((d.k === 'click' || d.k === 'scroll') && Number.isFinite(d.x) && Number.isFinite(d.y)) at = { x: d.x, y: d.y };
    else at = focusPoint(d.sel);
    if (!at) at = { x: innerWidth / 2, y: innerHeight / 2 };
    moveCursor(at.x, at.y);
    if (d.k === 'click') setTimeout(() => host && ripple(at.x, at.y, false), 220);
    else if (d.k === 'type' || d.k === 'key' || d.k === 'fill') setTimeout(() => host && ripple(at.x, at.y, true), 220);
  }, true);

  function control(action) {
    chrome.runtime.sendMessage({ type: 'control', action }).catch(() => {});
  }

  // While the user controls this tab their input is reported (at most once a second): idle for a minute hands it back.
  let lastInput = 0;
  for (const type of ['mousemove', 'mousedown', 'keydown', 'wheel', 'touchstart']) {
    window.addEventListener(type, (e) => {
      if (!e.isTrusted || !view.owned || !view.control || view.control.controller !== 'user' || Date.now() - lastInput < 1000) return;
      lastInput = Date.now();
      chrome.runtime.sendMessage({ type: 'input' }).catch(() => {});
    }, { capture: true, passive: true });
  }
  window.addEventListener('keydown', (e) => {
    if (!e.isTrusted || !view.owned || e.repeat) return;
    if ((e.key !== 'c' && e.key !== 'C') || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    if (focusKind().editable) return; // typing C in any field wins
    e.preventDefault();
    e.stopPropagation();
    e.stopImmediatePropagation();
    if (inspect) stopInspect(); else startInspect();
  }, true);

  // -- point and comment -----------------------------------------------------------------------------------------

  const clip = (text, n) => {
    const t = String(text == null ? '' : text).replace(/\s+/g, ' ').trim();
    return t.length > n ? t.slice(0, n - 1) + '…' : t;
  };

  function selectorFor(node) {
    const unique = (s) => { try { return document.querySelectorAll(s).length === 1; } catch (_) { return false; } };
    const esc = (s) => CSS.escape(s);
    if (node.id && unique('#' + esc(node.id))) return '#' + esc(node.id);
    const tag = node.localName;
    for (const a of ['data-testid', 'data-test', 'data-cy', 'name', 'aria-label', 'placeholder', 'alt', 'title']) {
      const v = node.getAttribute(a);
      if (v && v.length <= 60) {
        const s = `${tag}[${a}="${v.replace(/["\\]/g, '\\$&')}"]`;
        if (unique(s)) return s;
      }
    }
    const parts = [];
    let cur = node;
    while (cur && cur.nodeType === 1 && cur !== document.documentElement && parts.length < 6) {
      if (cur.id && unique('#' + esc(cur.id))) { parts.unshift('#' + esc(cur.id)); break; }
      let part = cur.localName;
      const cls = [...cur.classList].filter((c) => /^[A-Za-z][\w-]{0,30}$/.test(c) && !/\d{3,}/.test(c)).slice(0, 2);
      if (cls.length) part += '.' + cls.map(esc).join('.');
      const parent = cur.parentElement;
      if (parent) {
        const same = [...parent.children].filter((c) => c.localName === cur.localName);
        if (same.length > 1) part += `:nth-of-type(${[...parent.children].filter((c) => c.localName === cur.localName).indexOf(cur) + 1})`;
      }
      parts.unshift(part);
      if (unique(parts.join(' > '))) break;
      cur = parent;
    }
    return parts.join(' > ');
  }

  const ROLES = { a: 'link', button: 'button', select: 'combobox', textarea: 'textbox', img: 'img', nav: 'navigation', main: 'main',
    ul: 'list', ol: 'list', li: 'listitem', table: 'table', form: 'form', header: 'banner', footer: 'contentinfo', aside: 'complementary',
    h1: 'heading', h2: 'heading', h3: 'heading', h4: 'heading', h5: 'heading', h6: 'heading', p: 'paragraph', dialog: 'dialog' };
  function roleOf(node) {
    const explicit = node.getAttribute('role');
    if (explicit) return explicit.split(/\s+/)[0];
    if (node.localName === 'input') {
      const t = (node.getAttribute('type') || 'text').toLowerCase();
      return { checkbox: 'checkbox', radio: 'radio', button: 'button', submit: 'button', reset: 'button', range: 'slider', search: 'searchbox' }[t] || 'textbox';
    }
    if (node.localName === 'a' && !node.hasAttribute('href')) return 'generic';
    return ROLES[node.localName] || 'generic';
  }
  function htmlFor(node) {
    if (!node || node.nodeType !== 1 || node.localName === 'script' || node.localName === 'style') return '';
    let copy;
    try { copy = node.cloneNode(true); } catch (_) { return ''; }
    const secret = (el) => /password|passwd|secret|token/i.test(
      `${el.getAttribute('type') || ''} ${el.getAttribute('name') || ''} ${el.getAttribute('id') || ''} ${el.getAttribute('autocomplete') || ''}`);
    copy.querySelectorAll('script, style').forEach((el) => el.remove());
    const fields = copy.matches('input, textarea') ? [copy, ...copy.querySelectorAll('input, textarea')]
      : [...copy.querySelectorAll('input, textarea')];
    fields.forEach((el) => {
      el.removeAttribute('value');
      if (el.localName === 'textarea') el.textContent = '';
      if (secret(el)) [...el.attributes].forEach((a) => { if (/^(name|id|value|placeholder)$/i.test(a.name)) el.removeAttribute(a.name); });
    });
    return clip(copy.outerHTML, 300);
  }

  function nameOf(node) {
    const byId = (node.getAttribute('aria-labelledby') || '').split(/\s+/).map((id) => id && document.getElementById(id)).filter(Boolean)
      .map((n) => n.textContent).join(' ');
    const label = node.labels && node.labels[0] ? node.labels[0].textContent : '';
    const value = node.localName === 'input' && /^(button|submit|reset)$/i.test(node.type) ? node.value : '';
    const secret = node.localName === 'input' && node.type === 'password';
    return clip(node.getAttribute('aria-label') || byId || label || node.getAttribute('alt') || node.getAttribute('title') || value
      || (secret ? '' : node.getAttribute('placeholder')) || (secret ? '' : node.innerText || node.textContent), 80);
  }

  function pinRect(pin) {
    if (pin.node) {
      const r = pin.node.getBoundingClientRect();
      return { x: r.left, y: r.top, w: r.width, h: r.height };
    }
    return { x: pin.page.x - scrollX, y: pin.page.y - scrollY, w: pin.page.w, h: pin.page.h };
  }

  const rectOf = (node) => {
    const r = node.getBoundingClientRect();
    return { x: r.left, y: r.top, w: r.width, h: r.height };
  };

  const sameRect = (a, b, tol) => !!a && !!b && Math.abs(a.x - b.x) <= tol && Math.abs(a.y - b.y) <= tol
    && Math.abs(a.w - b.w) <= tol && Math.abs(a.h - b.h) <= tol;

  // One persistent box: translate + size. CSS retargets it from where it is, so it never restarts from zero.
  function setBox(node, r) {
    if (!node) return;
    const key = `${r.x}|${r.y}|${r.w}|${r.h}`;
    if (node._nr === key) return;
    node._nr = key;
    node.style.transform = `translate3d(${r.x}px, ${r.y}px, 0)`;
    node.style.width = Math.max(0, r.w) + 'px';
    node.style.height = Math.max(0, r.h) + 'px';
  }

  function tagOf(node) {
    const role = roleOf(node);
    const name = nameOf(node);
    return name ? `${role} · ${name}` : role;
  }

  function pointTarget(x, y) {
    const t = document.elementFromPoint(x, y);
    return t && t !== document.documentElement && t !== host ? t : null;
  }

  // Ignore slivers, and keep the outer target when a child has effectively the same bounds. That is the
  // hysteresis that stops sub-pixel pop-in/pop-out from bouncing the box.
  function hitTest(x, y) {
    const t = pointTarget(x, y);
    if (!t) return null;
    const r = rectOf(t);
    if (r.w < 3 || r.h < 3) return hoverTarget && hoverTarget.contains(t) ? hoverTarget : null;
    if (hoverTarget && hoverTarget !== t && hoverRect && sameRect(r, hoverRect, 1.5)
        && (t.contains(hoverTarget) || hoverTarget.contains(t))) return hoverTarget;
    return t;
  }

  function updateHover(t) {
    if (!t) {
      if (els.hoverBox) els.hoverBox.classList.remove('on');
      hoverVisible = false;
      hoverTarget = null;
      hoverRect = null;
      return;
    }
    const r = rectOf(t);
    const first = !hoverVisible;
    if (first) els.hoverBox.classList.add('instant');
    setBox(els.hoverBox, r);
    els.hoverTag.textContent = tagOf(t);
    els.hoverBox.classList.toggle('tag-below', r.y < 42);
    els.hoverBox.classList.toggle('tag-right', r.x + r.w / 2 > innerWidth / 2);
    els.hoverBox.classList.add('on');
    hoverVisible = true;
    hoverTarget = t;
    hoverRect = r;
    if (first) requestAnimationFrame(() => els.hoverBox && els.hoverBox.classList.remove('instant'));
  }

  function layoutPins() {
    frame = 0;
    if (!inspect || !els.pins) return;
    pins.forEach((pin, i) => {
      setBox(pin.box, pinRect(pin));
      const n = String(i + 1);
      if (pin.badge.textContent !== n) pin.badge.textContent = n;
    });
    if (popPin && els.pop && els.pop.classList.contains('open')) positionPopover();
    frame = requestAnimationFrame(layoutPins);
  }

  function buildInspectUI() {
    els.pins = el('div');
    els.hoverBox = el('div', 'hoverbox');
    els.hoverTag = el('span', 'tag');
    els.hoverBox.appendChild(els.hoverTag);
    els.dragBox = el('div', 'dragbox');
    els.layer.append(els.pins, els.hoverBox, els.dragBox);
    buildPopover();
  }

  function buildPopover() {
    const pop = el('div', 'popover');
    pop.dataset.side = 'bottom';
    const head = el('div', 'pop-head');
    els.popNum = el('span', 'pop-num', '1');
    els.popLabel = el('span', 'pop-label');
    const remove = el('button', 'pop-remove', '×');
    remove.type = 'button';
    remove.setAttribute('aria-label', 'Remove pin');
    remove.title = 'Remove pin';
    els.voice = el('div', 'voice');
    els.voiceIcon = svgIcon(ICON.mic, false);
    els.voiceIcon.classList.add('voice-icon');
    els.voiceText = el('span', 'voice-text');
    const voiceBars = el('span', 'voice-bars');
    voiceBars.append(el('span'), el('span'), el('span'));
    els.voice.append(els.voiceIcon, els.voiceText, voiceBars);
    els.popInput = document.createElement('textarea');
    els.popInput.className = 'pop-input';
    els.popInput.rows = 3;
    els.popInput.placeholder = 'What about this?';
    els.popInput.spellcheck = false;
    const foot = el('div', 'pop-foot');
    const hint = el('span', 'pop-hint', 'Enter sends · Shift+Enter newline · Hold Space to talk');
    const actions = el('div', 'pop-actions');
    els.popStack = el('button', 'pop-stack', 'Stack');
    els.popStack.type = 'button';
    els.popStack.disabled = true;
    els.popSend = el('button', 'pop-send', 'Send');
    els.popSend.type = 'button';
    els.popSend.disabled = true;
    head.append(els.popNum, els.popLabel, remove);
    actions.append(els.popStack, els.popSend);
    foot.append(hint, actions);
    pop.append(head, els.voice, els.popInput, foot);
    for (const type of ['keydown', 'keyup', 'keypress', 'mousedown', 'mouseup', 'click', 'pointerdown', 'pointerup', 'wheel']) {
      pop.addEventListener(type, (e) => e.stopPropagation()); // the page's own listeners never see typing or clicks here
    }
    els.popInput.addEventListener('input', () => {
      if (!popPin) return;
      popPin.comment = els.popInput.value;
      refreshActions();
    });
    els.popInput.addEventListener('keydown', (e) => {
      if (e.key !== 'Enter' || e.shiftKey) return;
      e.preventDefault();
      if (e.metaKey || e.ctrlKey) stack();
      else if (!els.popSend.disabled) send();
    });
    remove.addEventListener('click', (e) => {
      if (!e.isTrusted) return;
      e.stopPropagation();
      if (popPin) removePin(popPin);
    });
    els.popSend.addEventListener('click', (e) => {
      if (!e.isTrusted) return;
      e.stopPropagation();
      send();
    });
    els.popStack.addEventListener('click', (e) => {
      if (!e.isTrusted) return;
      e.stopPropagation();
      stack();
    });
    els.pop = pop;
    els.layer.appendChild(pop);
  }

  function pinDescription(pin) {
    if (pin.region) return 'Region';
    return pin.name ? `${pin.role || 'element'} · ${pin.name}` : (pin.role || 'element');
  }

  function refreshActions() {
    if (els.popSend) {
      const n = pins.filter((p) => p.comment.trim()).length;
      els.popSend.disabled = !n;
      els.popSend.textContent = n > 1 ? `Send ${n} comments` : 'Send';
    }
    if (els.popStack) {
      const full = pins.length >= MAX_PINS;
      els.popStack.disabled = full || !popPin || !popPin.comment.trim();
      els.popStack.title = full
        ? `Stack (${MAX_PINS}-pin limit reached)`
        : `Stack this comment and pin another (${MOD_KEY}Enter)`;
    }
  }

  // Save the current comment on its pin, close the editor and stay in inspect mode for the next pin.
  function stack() {
    if (!els.popStack || els.popStack.disabled || !popPin) return;
    if (voice && voice.pin === popPin) cancelVoice();
    popPin.fresh = false;
    closePopover();
    refreshActions();
  }

  function renumber() {
    pins.forEach((p, i) => {
      p.badge.textContent = String(i + 1);
      if (p === popPin) els.popNum.textContent = String(i + 1);
    });
  }

  function attachPin(pin) {
    pin.box = el('div', 'pin');
    pin.badge = el('button', 'badge');
    pin.badge.type = 'button';
    pin.badge.setAttribute('aria-label', 'Edit this pin’s comment');
    pin.box.appendChild(pin.badge);
    els.pins.appendChild(pin.box);
    pin.badge.addEventListener('click', (e) => {
      if (!e.isTrusted) return;
      e.preventDefault();
      e.stopPropagation();
      openPopover(pin);
    });
    setBox(pin.box, pinRect(pin));
  }

  function addPin(pin) {
    if (pins.length >= MAX_PINS) {
      toast(`Up to ${MAX_PINS} pins per comment. Send or remove one to keep going.`);
      return;
    }
    pins.forEach((p) => { p.fresh = false; });
    pin.comment = '';
    pin.fresh = true;
    pins.push(pin);
    attachPin(pin);
    renumber();
    refreshActions();
    openPopover(pin);
  }

  function removePin(pin) {
    if (voice && voice.pin === pin) cancelVoice();
    pins = pins.filter((p) => p !== pin);
    pin.box.remove();
    if (popPin === pin) closePopover();
    renumber();
    refreshActions();
  }

  // A failed send keeps the exact pins and comments: put the inspect UI back with the draft intact.
  function restoreDraft(draft) {
    if (!draft || !draft.pins.length || !view.owned) return false;
    if (inspect) stopInspect();
    startInspect();
    pins = draft.pins.slice();
    pins.forEach((pin) => { pin.fresh = false; attachPin(pin); });
    renumber();
    refreshActions();
    const target = draft.popPin && pins.includes(draft.popPin) ? draft.popPin : pins[pins.length - 1];
    if (target) openPopover(target);
    render();
    return true;
  }

  function measurePopover() {
    popSize = { w: els.pop.offsetWidth, h: els.pop.offsetHeight };
  }

  function positionPopover() {
    if (!popPin || !els.pop) return;
    if (!popSize) measurePopover();
    const { w, h } = popSize;
    const r = pinRect(popPin);
    const margin = 12;
    const gap = 10;
    const topBound = Math.max(margin, (els.bar ? els.bar.getBoundingClientRect().bottom : 0) + 8);
    const bottomBound = innerHeight - margin;
    const leftBound = margin;
    const rightBound = innerWidth - margin;
    const below = bottomBound - (r.y + r.h) - gap;
    const above = r.y - topBound - gap;
    let side;
    let left = r.x;
    let top;
    if (below >= h) {
      side = 'bottom';
      top = r.y + r.h + gap;
    } else if (above >= h) {
      side = 'top';
      top = r.y - h - gap;
    } else {
      const right = rightBound - (r.x + r.w) - gap;
      const leftSpace = r.x - leftBound - gap;
      if (right >= w) {
        side = 'right';
        left = r.x + r.w + gap;
        top = r.y + r.h / 2 - h / 2;
      } else if (leftSpace >= w) {
        side = 'left';
        left = r.x - w - gap;
        top = r.y + r.h / 2 - h / 2;
      } else {
        side = below >= above ? 'bottom' : 'top';
        top = side === 'bottom' ? r.y + r.h + gap : r.y - h - gap;
      }
    }
    left = Math.max(leftBound, Math.min(left, rightBound - w));
    top = Math.max(topBound, Math.min(top, bottomBound - h));
    if (els.pop.dataset.side !== side) els.pop.dataset.side = side;
    if (popPos.left !== left || popPos.top !== top) {
      popPos.left = left;
      popPos.top = top;
      els.pop.style.left = left + 'px';
      els.pop.style.top = top + 'px';
    }
  }

  function openPopover(pin) {
    if (!els.pop) return;
    if (voice && voice.pin !== pin) cancelVoice();
    if (popPin && popPin !== pin) popPin.fresh = false;
    const wasOpen = els.pop.classList.contains('open');
    popPin = pin;
    popBaseline = pin.comment || '';
    els.popInput.value = pin.comment || '';
    els.popLabel.textContent = pinDescription(pin);
    els.popNum.textContent = String(pins.indexOf(pin) + 1);
    pins.forEach((p) => p.box.classList.toggle('active', p === pin));
    refreshActions();
    popSize = null;
    measurePopover();
    positionPopover();
    if (!wasOpen) {
      els.pop.classList.add('open');
      requestAnimationFrame(() => {
        if (!els.popInput) return;
        els.popInput.focus({ preventScroll: true });
        const end = els.popInput.value.length;
        els.popInput.setSelectionRange(end, end);
      });
    } else {
      els.popInput.focus({ preventScroll: true });
    }
  }

  function closePopover() {
    if (!els.pop) return;
    els.pop.classList.remove('open');
    popPin = null;
    popBaseline = '';
    if (els.pins) pins.forEach((p) => p.box.classList.remove('active'));
  }

  function cancelPopover() {
    if (!popPin) return;
    if (voice) cancelVoice();
    const pin = popPin;
    if (pin.fresh) {
      removePin(pin);
    } else {
      pin.comment = popBaseline;
      els.popInput.value = popBaseline;
      closePopover();
      refreshActions();
    }
  }

  // -- push to talk -----------------------------------------------------------------------------------------------

  function mergeText(base, text) {
    const left = String(base || '').replace(/\s+$/, '');
    const right = String(text || '').replace(/^\s+/, '');
    if (!left) return String(text || '');
    if (!right) return base;
    return left + ' ' + right;
  }

  function showVoice(kind, text) {
    if (!els.voice) return;
    clearTimeout(voiceEmptyTimer);
    voiceEmptyTimer = 0;
    els.voice.className = 'voice on' + (kind ? ' ' + kind : '');
    els.voiceText.textContent = text || '';
  }

  function hideVoice() {
    clearTimeout(voiceEmptyTimer);
    voiceEmptyTimer = 0;
    if (els.voice) { els.voice.className = 'voice'; els.voiceText.textContent = ''; }
  }

  function setVoiceText(text) {
    if (!voice || !els.popInput) return;
    const value = mergeText(voice.base, text);
    els.popInput.value = value;
    voice.pin.comment = value;
    refreshActions();
    try { els.popInput.setSelectionRange(value.length, value.length); } catch (_) {}
  }

  function startVoice(pin) {
    if (voice || !pin) return;
    const id = (crypto.randomUUID && crypto.randomUUID()) || `v-${Date.now()}-${Math.random().toString(36).slice(2)}`;
    voice = { id, pin, base: pin.comment || '', phase: 'starting', acked: false, timer: 0, finalTimer: 0 };
    showVoice('listening', 'Listening…');
    voice.timer = setTimeout(() => voiceUnavailable(id), 8000);
    chrome.runtime.sendMessage({ type: 'voice-start', id }).catch(() => voiceUnavailable(id, "Voice isn't available: the Nexus extension did not respond"));
  }

  function stopVoice() {
    if (!voice || voice.phase === 'transcribing') return;
    clearTimeout(voice.timer);
    voice.timer = 0;
    voice.phase = 'transcribing';
    showVoice('transcribing', 'Transcribing…');
    chrome.runtime.sendMessage({ type: 'voice-stop', id: voice.id }).catch(() => {});
    clearTimeout(voice.finalTimer);
    voice.finalTimer = setTimeout(() => {
      if (voice) voiceError(voice.id, 'Voice didn’t finish.', 'failed');
    }, 12000);
  }

  function cancelVoice() {
    if (!voice) return;
    const v = voice;
    voice = null;
    clearTimeout(v.timer);
    clearTimeout(v.finalTimer);
    hideVoice();
    chrome.runtime.sendMessage({ type: 'voice-cancel', id: v.id }).catch(() => {});
    if (els.popInput && popPin === v.pin) {
      v.pin.comment = v.base;
      els.popInput.value = v.base;
      refreshActions();
    }
  }

  function voiceUnavailable(id, detail) {
    if (!voice || voice.id !== id) return;
    const v = voice;
    voice = null;
    clearTimeout(v.timer);
    clearTimeout(v.finalTimer);
    hideVoice();
    chrome.runtime.sendMessage({ type: 'voice-cancel', id: v.id }).catch(() => {});
    if (els.popInput && popPin === v.pin) {
      v.pin.comment = v.base;
      els.popInput.value = v.base;
      refreshActions();
    }
    toast(detail || "Voice isn't available: the microphone did not start", { bad: true, ttl: 5000 });
  }

  function voiceError(id, error, code) {
    if (!voice || voice.id !== id) return;
    const v = voice;
    voice = null;
    clearTimeout(v.timer);
    clearTimeout(v.finalTimer);
    hideVoice();
    const text = code === 'no_model' ? 'Voice needs the speech model: Settings > Voice'
      : code === 'mic_denied' ? (error || 'Microphone blocked for Nexus Browser')
        : code === 'unavailable' ? (error || "Voice isn't available")
          : (error || 'Voice transcription failed');
    toast(text, { bad: true, ttl: 6000 });
  }

  function handleVoiceRecording(id) {
    if (!voice || voice.id !== id) return;
    voice.acked = true;
    clearTimeout(voice.timer);
    voice.timer = 0;
    if (voice.phase !== 'transcribing') {
      voice.phase = 'listening';
      showVoice('listening', 'Listening…');
    }
  }

  function handleVoicePartial(id, text) {
    if (!voice || voice.id !== id) return;
    voice.acked = true;
    clearTimeout(voice.timer);
    voice.timer = 0;
    if (voice.phase !== 'transcribing') {
      voice.phase = 'listening';
      showVoice('listening', 'Listening…');
    }
    setVoiceText(text || '');
  }

  function handleVoiceFinal(id, text) {
    if (!voice || voice.id !== id) return;
    const v = voice;
    clearTimeout(v.timer);
    clearTimeout(v.finalTimer);
    const final = String(text || '').trim();
    if (!final) {
      voice = null;
      hideVoice();
      if (els.popInput && popPin === v.pin) {
        v.pin.comment = v.base;
        els.popInput.value = v.base;
        refreshActions();
      }
      showVoice('empty', "Didn't catch that");
      voiceEmptyTimer = setTimeout(() => { if (!voice) hideVoice(); }, 2200);
      return;
    }
    // The transcript lands in the textarea for review; the user edits it and sends with Enter or Send.
    setVoiceText(final);
    voice = null;
    hideVoice();
    if (els.popInput && popPin === v.pin) {
      try { els.popInput.focus({ preventScroll: true }); } catch (_) {}
    }
  }

  function handleVoiceError(id, error, code) {
    voiceError(id, error, code);
  }

  function focusKind() {
    let active = document.activeElement;
    while (active && active.shadowRoot && active.shadowRoot.activeElement) active = active.shadowRoot.activeElement;
    if (root && root.activeElement) active = root.activeElement;
    const inOurInput = !!(els.popInput && active === els.popInput);
    const editable = !!active && (active.localName === 'input' || active.localName === 'textarea' || active.isContentEditable);
    return { active, inOurInput, editable, pageEditable: editable && !inOurInput };
  }

  function insertSpace() {
    if (!els.popInput || !popPin) return;
    const input = els.popInput;
    const start = input.selectionStart == null ? input.value.length : input.selectionStart;
    const end = input.selectionEnd == null ? start : input.selectionEnd;
    input.value = input.value.slice(0, start) + ' ' + input.value.slice(end);
    input.selectionStart = input.selectionEnd = start + 1;
    popPin.comment = input.value;
    refreshActions();
  }

  function beginSpaceVoice() {
    const hold = spaceHold;
    if (!hold || voice) return;
    let pin = popPin;
    if (!pin) {
      let target = hoverTarget;
      if (!target && pointer) target = pointTarget(pointer.x, pointer.y);
      if (!target) target = pointTarget(innerWidth / 2, innerHeight / 2);
      if (!target) return;
      pin = { node: target, selector: selectorFor(target), role: roleOf(target), name: nameOf(target), region: false };
      addPin(pin);
    }
    startVoice(pin);
  }

  function onSpaceDown(e) {
    if (!e.isTrusted) return;
    if (voice) { e.preventDefault(); e.stopPropagation(); return; }
    if (spaceHold || e.repeat || e.altKey || e.ctrlKey || e.metaKey) {
      if (e.repeat) { e.preventDefault(); e.stopPropagation(); }
      return;
    }
    const focus = focusKind();
    if (focus.pageEditable) return;
    e.preventDefault();
    e.stopPropagation();
    spaceHold = { at: performance.now(), inTextarea: focus.inOurInput, pin: popPin };
    clearTimeout(spaceTimer);
    spaceTimer = setTimeout(() => { spaceTimer = 0; beginSpaceVoice(); }, 250);
  }

  function onSpaceUp(e) {
    if (!e.isTrusted) return;
    if (spaceTimer) { clearTimeout(spaceTimer); spaceTimer = 0; }
    const hold = spaceHold;
    spaceHold = null;
    if (voice) {
      e.preventDefault();
      e.stopPropagation();
      stopVoice();
      return;
    }
    if (!hold) return;
    e.preventDefault();
    e.stopPropagation();
    if (hold.inTextarea) insertSpace();
  }

  function onWindowBlur() {
    clearTimeout(spaceTimer);
    spaceTimer = 0;
    spaceHold = null;
    if (voice) stopVoice();
  }

  function onMove(e) {
    if (!e.isTrusted || inHost(e)) return;
    pointer = { x: e.clientX, y: e.clientY };
    if (!moveFrame) moveFrame = requestAnimationFrame(processMove);
  }

  function processMove() {
    moveFrame = 0;
    if (!pointer || !inspect) return;
    const { x, y } = pointer;
    if (down && !drag && Math.hypot(x - down.x, y - down.y) > 6) drag = true;
    if (drag && down) {
      if (els.hoverBox) els.hoverBox.classList.remove('on');
      hoverVisible = false;
      els.dragBox.style.display = 'block';
      setBox(els.dragBox, { x: Math.min(down.x, x), y: Math.min(down.y, y), w: Math.abs(x - down.x), h: Math.abs(y - down.y) });
      return;
    }
    els.dragBox.style.display = 'none';
    updateHover(hitTest(x, y));
  }

  // Scroll and resize only re-run the hover hit test here; the pin/popover layout loop is already rAF-driven.
  function onViewport() {
    if (pointer && !moveFrame) moveFrame = requestAnimationFrame(processMove);
  }

  // Pointer events are stopped but not cancelled: cancelling pointerdown would suppress the mouse events that follow it.
  function swallow(e) {
    if (!e.isTrusted || inHost(e) || agentActive()) return;
    if (!/^(pointer|touch)/.test(e.type)) e.preventDefault();
    e.stopImmediatePropagation();
  }

  function onDown(e) {
    if (!e.isTrusted || inHost(e) || agentActive()) return;
    swallow(e);
    if (e.button === 0 && e.type === 'mousedown') { down = { x: e.clientX, y: e.clientY }; drag = false; }
  }

  function onUp(e) {
    if (!e.isTrusted || inHost(e) || agentActive()) return;
    swallow(e);
    if (e.type !== 'mouseup' || !down) return;
    const start = down;
    down = null;
    els.dragBox.style.display = 'none';
    if (drag) {
      drag = false;
      const w = Math.abs(e.clientX - start.x);
      const h = Math.abs(e.clientY - start.y);
      if (w < 3 || h < 3) return;
      addPin({ node: null, page: { x: Math.min(start.x, e.clientX) + scrollX, y: Math.min(start.y, e.clientY) + scrollY, w, h },
        selector: '', role: '', name: '', region: true });
      return;
    }
    const t = pointTarget(e.clientX, e.clientY);
    if (t) addPin({ node: t, selector: selectorFor(t), role: roleOf(t), name: nameOf(t), region: false });
  }

  function onKey(e) {
    if (!e.isTrusted) return;
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopImmediatePropagation();
      if (voice) cancelVoice();
      else if (popPin) cancelPopover();
      else stopInspect();
      return;
    }
    if (e.code === 'Space' || e.key === ' ' || e.key === 'Spacebar') onSpaceDown(e);
  }

  function onKeyUp(e) {
    if (!e.isTrusted) return;
    if (e.code === 'Space' || e.key === ' ' || e.key === 'Spacebar') onSpaceUp(e);
  }

  const MOUSE_TYPES = ['click', 'dblclick', 'auxclick', 'contextmenu', 'pointerdown', 'pointerup', 'touchstart', 'touchend'];

  function startInspect() {
    if (inspect || !view.owned) return;
    ensure();
    inspect = true;
    pins = [];
    down = null;
    drag = false;
    hoverTarget = null;
    hoverRect = null;
    hoverVisible = false;
    pointer = null;
    popPin = null;
    popBaseline = '';
    popSize = null;
    popPos = { left: null, top: null };
    voice = null;
    spaceHold = null;
    clearTimeout(spaceTimer);
    spaceTimer = 0;
    buildInspectUI();
    chrome.runtime.sendMessage({ type: 'inspect-start' }).catch(() => {}); // Core resets a page-size emulation left by an agent
    window.addEventListener('mousemove', onMove, true);
    window.addEventListener('mousedown', onDown, true);
    window.addEventListener('mouseup', onUp, true);
    window.addEventListener('keydown', onKey, true);
    window.addEventListener('keyup', onKeyUp, true);
    window.addEventListener('blur', onWindowBlur, true);
    window.addEventListener('scroll', onViewport, true);
    window.addEventListener('resize', onViewport);
    for (const type of MOUSE_TYPES) window.addEventListener(type, swallow, true);
    render();
    frame = requestAnimationFrame(layoutPins);
  }

  function stopInspect() {
    if (!inspect) return;
    inspect = false;
    cancelAnimationFrame(frame);
    frame = 0;
    cancelAnimationFrame(moveFrame);
    moveFrame = 0;
    window.removeEventListener('mousemove', onMove, true);
    window.removeEventListener('mousedown', onDown, true);
    window.removeEventListener('mouseup', onUp, true);
    window.removeEventListener('keydown', onKey, true);
    window.removeEventListener('keyup', onKeyUp, true);
    window.removeEventListener('blur', onWindowBlur, true);
    window.removeEventListener('scroll', onViewport, true);
    window.removeEventListener('resize', onViewport);
    for (const type of MOUSE_TYPES) window.removeEventListener(type, swallow, true);
    clearTimeout(spaceTimer);
    spaceTimer = 0;
    spaceHold = null;
    cancelVoice();
    clearTimeout(voiceEmptyTimer);
    voiceEmptyTimer = 0;
    closePopover();
    for (const key of ['pins', 'hoverBox', 'dragBox', 'pop']) if (els[key]) els[key].remove();
    els.pins = els.hoverBox = els.dragBox = els.pop = null;
    els.hoverTag = els.popInput = els.popSend = els.popStack = els.popNum = els.popLabel = null;
    els.voice = els.voiceIcon = els.voiceText = null;
    pins = [];
    hoverTarget = hoverRect = pointer = popPin = null;
    popSize = null;
    hoverVisible = false;
    down = null;
    drag = false;
    if (host) render();
  }

  function toast(text, { bad = false, ttl = 3200, retry = null } = {}) {
    if (!root) return null;
    const t = el('div', bad ? 'toast err' : 'toast');
    t.appendChild(el('span', 'toast-text', text));
    if (retry) {
      const b = el('button', 'toast-retry', 'Retry');
      b.type = 'button';
      b.addEventListener('click', (e) => {
        if (!e.isTrusted) return;
        e.stopPropagation();
        t.remove();
        retry();
      });
      t.appendChild(b);
    }
    root.appendChild(t);
    if (ttl > 0) setTimeout(() => t.remove(), ttl);
    return t;
  }

  function releaseSendHide(id) {
    const s = sends.get(id);
    if (!s || !s.hidden) return;
    s.hidden = false;
    sendHides = Math.max(0, sendHides - 1);
    clearTimeout(s.safety);
    s.safety = 0;
    if (host && sendHides === 0) host.style.visibility = agentHidden ? 'hidden' : 'visible';
  }

  function commentData(list = pins) {
    return list.map((p) => {
      const r = pinRect(p);
      return { selector: p.selector, role: p.role, name: p.name, region: p.region, comment: p.comment.trim(),
        html: p.node ? htmlFor(p.node) : '', x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.w), h: Math.round(r.h) };
    });
  }

  function send() {
    if (!els.popSend || els.popSend.disabled) return;
    const data = commentData();
    if (!data.length) return;
    const draft = { pins: pins.slice(), popPin, data };
    stopInspect(); // close the popover and pins now; the capture and POST continue below
    sendData(data, draft);
  }

  function sendData(data, draft, opts = {}) {
    const id = ++sendSeq;
    const entry = { id, draft, opts, sentToast: null, hidden: true, safety: 0 };
    sends.set(id, entry);
    sendHides++;
    if (host) host.style.visibility = 'hidden'; // hide the bar, glow and every pin for the capture frame
    entry.sentToast = toast('Sent', { ttl: 1500 });
    entry.safety = setTimeout(() => { if (sends.has(id)) releaseSendHide(id); }, 1500);
    // One frame after hiding, the compositor has the clean frame; ask the worker to capture and post.
    requestAnimationFrame(() => {
      let pending;
      try {
        pending = chrome.runtime.sendMessage({ type: 'comment', pins: data, vw: innerWidth, vh: innerHeight, id });
      } catch (e) {
        pending = Promise.reject(e);
      }
      pending.then((reply) => handleSendReply(id, data, draft, reply),
        () => handleSendReply(id, data, draft, { ok: false, error: 'The Nexus extension could not reach Core.' }));
    });
  }

  function handleSendReply(id, data, draft, reply) {
    const entry = sends.get(id);
    if (!entry) return;
    releaseSendHide(id);
    sends.delete(id);
    if (reply && reply.ok) {
      if (entry.opts.onSuccess) entry.opts.onSuccess();
      return; // the optimistic "Sent" toast already covered it
    }
    if (entry.sentToast) entry.sentToast.remove();
    const error = (reply && reply.error) || 'Could not send the comment.';
    if (entry.opts.onFail) entry.opts.onFail(); else restoreDraft(draft);
    const retry = entry.opts.retry || (() => {
      if (inspect && pins.length) send();
      else sendData(draft.data, draft);
    });
    toast(error, { bad: true, ttl: 8000, retry });
  }
  // -- the worker's messages ---------------------------------------------------------------------------------------

  chrome.runtime.onMessage.addListener((msg) => {
    if (!msg) return;
    if (msg.type === 'view') { view = msg.view || { owned: false }; render(); }
    else if (msg.type === 'comment-captured') {
      releaseSendHide(msg.id);
    } else if (msg.type === 'voice-recording') {
      handleVoiceRecording(msg.id);
    } else if (msg.type === 'voice-partial') {
      handleVoicePartial(msg.id, msg.text);
    } else if (msg.type === 'voice-final') {
      handleVoiceFinal(msg.id, msg.text);
    } else if (msg.type === 'voice-error') {
      handleVoiceError(msg.id, msg.error, msg.code);
    } else if (msg.type === 'inspect' && view.owned) {
      const on = typeof msg.on === 'boolean' ? msg.on : !inspect;
      if (on && !inspect) startInspect();
      else if (!on && inspect) stopInspect();
    }
  });
  setInterval(() => { if (view.owned && host && !host.isConnected) { host = null; render(); } }, 2000);
  chrome.runtime.sendMessage({ type: 'hello' }).then((reply) => {
    if (reply && reply.view) { view = reply.view; render(); }
  }).catch(() => {});
})();
