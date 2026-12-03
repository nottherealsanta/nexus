// Nexus extension content script (plans 62.4-62.5): the agent overlay and point-and-comment.
//
// It shows something only on a page a Nexus session owns (the service worker says so, from the browser's own tab ->
// target mapping). Everything lives in a closed shadow root under a fixed, pointer-events:none host, so it takes no
// part in the page's layout and never intercepts the agent's clicks. The one clickable bit of the label is
// hit-tested by hand and ignored while the agent is acting. Page scripts can dispatch `nexus-agent` events
// themselves; the worst that does is draw a cursor, and no event carries a secret or can make Core do anything.
(() => {
  if (window.top !== window) return;

  const CSS_TEXT = `
    :host { all: initial; }
    * { box-sizing: border-box; font: 12px/1.35 system-ui, -apple-system, "Segoe UI", sans-serif; letter-spacing: 0; }
    .label { position: fixed; right: 12px; bottom: 12px; display: flex; gap: 8px; align-items: center; max-width: min(520px, 76vw);
      padding: 4px 10px; border-radius: 999px; background: rgba(24,24,27,.84); color: #f4f4f5; opacity: .62;
      transition: opacity .2s; white-space: nowrap; pointer-events: none; }
    .label.working, .label.hot { opacity: .96; }
    .dot { flex: none; width: 7px; height: 7px; border-radius: 50%; background: #71717a; }
    .working .dot { background: #34d399; animation: pulse 1.2s ease-in-out infinite; }
    .txt { overflow: hidden; text-overflow: ellipsis; }
    .btn { flex: none; padding: 1px 8px; border-radius: 999px; background: rgba(255,255,255,.14); }
    .hot .btn { background: rgba(129,140,248,.6); }
    .cursor { position: fixed; left: 0; top: 0; width: 22px; height: 22px; opacity: 0; transform: translate(-60px,-60px);
      transition: transform .26s cubic-bezier(.22,.8,.3,1), opacity .35s; filter: drop-shadow(0 1px 2px rgba(0,0,0,.4)); }
    .cursor.on { opacity: 1; }
    .ripple { position: fixed; width: 36px; height: 36px; margin: -18px 0 0 -18px; border-radius: 50%;
      border: 2px solid #818cf8; background: rgba(129,140,248,.18); animation: ripple .6s ease-out forwards; }
    .ripple.key { width: 22px; height: 22px; margin: -11px 0 0 -11px; border-color: #34d399; background: rgba(52,211,153,.18); }
    .hover, .pin { position: fixed; border: 2px solid #818cf8; background: rgba(129,140,248,.12); border-radius: 3px; }
    .hover { border-style: dashed; }
    .badge { position: absolute; left: -2px; top: -20px; min-width: 18px; padding: 1px 5px; border-radius: 9px; background: #6366f1;
      color: #fff; text-align: center; font-weight: 600; }
    .panel { position: fixed; left: 50%; bottom: 16px; transform: translateX(-50%); width: min(560px, 94vw); max-height: 60vh;
      overflow: auto; padding: 10px; border-radius: 12px; background: rgba(24,24,27,.96); color: #f4f4f5; pointer-events: auto;
      box-shadow: 0 8px 30px rgba(0,0,0,.45); }
    .panel .hint { color: #a1a1aa; margin-bottom: 6px; }
    .row { display: flex; gap: 6px; align-items: center; margin: 4px 0; }
    .row .n { flex: none; min-width: 18px; padding: 1px 5px; border-radius: 9px; background: #6366f1; text-align: center; font-weight: 600; }
    .row .sel { flex: none; max-width: 150px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: #a1a1aa; }
    .row input { flex: 1; min-width: 0; padding: 4px 8px; border-radius: 6px; border: 1px solid #3f3f46; background: #18181b; color: #f4f4f5; outline: none; }
    .row input:focus { border-color: #818cf8; }
    .x { flex: none; cursor: pointer; padding: 0 6px; color: #a1a1aa; }
    .bar { display: flex; justify-content: flex-end; gap: 8px; margin-top: 8px; }
    button { cursor: pointer; padding: 4px 12px; border-radius: 6px; border: 0; background: #3f3f46; color: #f4f4f5; }
    button.go { background: #6366f1; }
    button[disabled] { opacity: .45; cursor: default; }
    .toast { position: fixed; left: 50%; top: 16px; transform: translateX(-50%); padding: 6px 12px; border-radius: 8px;
      background: rgba(24,24,27,.94); color: #f4f4f5; }
    .toast.err { background: #7f1d1d; }
    .banner { position: fixed; left: 50%; top: 0; transform: translateX(-50%); display: flex; gap: 10px; align-items: center;
      padding: 4px 6px 4px 14px; border-radius: 0 0 8px 8px; background: #b45309; color: #fff; white-space: nowrap; }
    .banner .btn { background: rgba(255,255,255,.25); }
    @keyframes pulse { 50% { opacity: .35; } }
    @keyframes ripple { from { transform: scale(.3); opacity: 1; } to { transform: scale(1.5); opacity: 0; } }
    @media (prefers-reduced-motion: reduce) { .cursor { transition: none; } .working .dot { animation: none; } }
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
  let drag = null;
  let frame = 0;

  const el = (tag, cls, text) => {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text != null) node.textContent = text;
    return node;
  };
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
    els = {
      label: el('div', 'label'), dot: el('span', 'dot'), txt: el('span', 'txt'), btn: el('span', 'btn', '✎ Comment'),
      take: el('span', 'btn', 'Take control'), handback: el('span', 'btn', 'Hand back'),
      cursor: el('div', 'cursor'), layer: el('div'), banner: el('div', 'banner'),
    };
    els.banner.style.display = 'none'; // 62.6's take-control banner goes here (view.control)
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('viewBox', '0 0 24 24');
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    path.setAttribute('d', 'M3 2l7 18 2.5-7.5L20 10z');
    path.setAttribute('fill', '#6366f1');
    path.setAttribute('stroke', '#fff');
    path.setAttribute('stroke-width', '1.5');
    svg.appendChild(path);
    els.cursor.appendChild(svg);
    els.label.append(els.dot, els.txt, els.btn, els.take);
    els.bannerText = el('span');
    els.banner.append(els.bannerText, els.handback);
    root.append(els.layer, els.cursor, els.label, els.banner);
    document.documentElement.appendChild(host);
  }

  function destroy() {
    stopInspect();
    if (host) host.remove();
    host = root = null;
    els = {};
  }

  function render() {
    if (!view.owned) { destroy(); return; }
    ensure();
    const title = (view.title || 'session').slice(0, 60);
    els.txt.textContent = `Agent · ${title} · ${view.working ? 'working' : 'idle'}`;
    els.label.classList.toggle('working', !!view.working);
    els.label.classList.toggle('hot', inspect);
    els.btn.textContent = inspect ? '✕ Stop' : '✎ Comment';
    const control = view.control;
    const user = !!control && control.controller === 'user';
    els.label.classList.toggle('mine', user);
    els.take.style.display = user ? 'none' : '';
    if (user) els.txt.textContent = `You have control · ${title}`;
    els.banner.style.display = user ? 'flex' : 'none';
    if (user) {
      const left = control.countdown != null ? ` · back to the agent in ${control.countdown}s` : '';
      els.bannerText.textContent = (control.wants ? 'Agent wants control back' : 'You have control') + left;
    }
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
    if (d.k === 'hide') { host.style.visibility = 'hidden'; return; }
    if (d.k === 'show') { host.style.visibility = 'visible'; return; }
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

  // The label's button is not clickable by the page's hit test (pointer-events:none); a person's click on it is
  // caught here, an agent's (which follows a `nexus-agent` event) is not.
  function onLabelButton(e) {
    if (!e.isTrusted || !view.owned || !els.btn || inspect && inHost(e)) return;
    const user = !!view.control && view.control.controller === 'user';
    const buttons = user ? [[els.handback, () => control('release')]] : [[els.btn, () => (inspect ? stopInspect : startInspect)()], [els.take, () => control('take')]];
    for (const [node, act] of buttons) {
      if (!user && agentActive()) return; // an agent click that follows an overlay event is not a person's
      const r = node.getBoundingClientRect();
      if (!r.width || e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom) continue;
      e.preventDefault();
      e.stopImmediatePropagation();
      if (e.type === 'click') act();
      return;
    }
  }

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
  for (const type of ['pointerdown', 'pointerup', 'mousedown', 'mouseup', 'click']) window.addEventListener(type, onLabelButton, true);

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

  function layoutPins() {
    cancelAnimationFrame(frame);
    if (!inspect || !els.pins) return;
    pins.forEach((pin, i) => {
      const r = pinRect(pin);
      Object.assign(pin.box.style, { left: r.x + 'px', top: r.y + 'px', width: r.w + 'px', height: r.h + 'px' });
      pin.badge.textContent = String(i + 1);
    });
    frame = requestAnimationFrame(layoutPins);
  }

  function buildPanel() {
    els.pins = el('div');
    els.panel = el('div', 'panel');
    els.hint = el('div', 'hint', 'Click an element, or drag to mark a region. Esc cancels.');
    els.list = el('div');
    const bar = el('div', 'bar');
    const cancel = el('button', null, 'Cancel');
    els.send = el('button', 'go', 'Send');
    els.send.disabled = true;
    cancel.addEventListener('click', stopInspect);
    els.send.addEventListener('click', send);
    bar.append(cancel, els.send);
    els.panel.append(els.hint, els.list, bar);
    for (const type of ['keydown', 'keyup', 'keypress', 'mousedown', 'mouseup', 'click', 'pointerdown', 'pointerup', 'wheel']) {
      els.panel.addEventListener(type, (e) => e.stopPropagation()); // the page's own listeners never see typing or clicks here
    }
    els.hover = el('div', 'hover');
    els.hover.style.display = 'none';
    els.drag = el('div', 'hover');
    els.drag.style.display = 'none';
    els.layer.append(els.pins, els.hover, els.drag);
    root.appendChild(els.panel);
  }

  function refreshSend() {
    els.send.disabled = !pins.some((p) => p.comment.trim());
  }

  function addPin(pin) {
    pin.comment = '';
    pin.box = el('div', 'pin');
    pin.badge = el('span', 'badge');
    pin.box.appendChild(pin.badge);
    els.pins.appendChild(pin.box);
    const row = el('div', 'row');
    const input = el('input');
    input.placeholder = 'What about this?';
    input.addEventListener('input', () => { pin.comment = input.value; refreshSend(); });
    input.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && !els.send.disabled) { e.preventDefault(); send(); }
    });
    const gone = el('span', 'x', '×');
    gone.addEventListener('click', () => {
      pins = pins.filter((p) => p !== pin);
      pin.box.remove();
      row.remove();
      refreshSend();
    });
    pin.row = row;
    row.append(el('span', 'n', String(pins.length + 1)), el('span', 'sel', pin.selector || 'region'), input, gone);
    els.list.appendChild(row);
    pins.push(pin);
    input.focus();
    layoutPins();
    renumber();
  }

  function renumber() {
    pins.forEach((p, i) => { p.row.firstChild.textContent = String(i + 1); });
  }

  function pointTarget(e) {
    const t = document.elementFromPoint(e.clientX, e.clientY);
    return t && t !== document.documentElement && t !== host ? t : null;
  }

  function show(box, r) {
    Object.assign(box.style, { display: 'block', left: r.x + 'px', top: r.y + 'px', width: r.w + 'px', height: r.h + 'px' });
  }

  function onMove(e) {
    if (!e.isTrusted || inHost(e)) return;
    if (down && !drag && Math.hypot(e.clientX - down.x, e.clientY - down.y) > 6) drag = true;
    if (drag) {
      show(els.drag, { x: Math.min(down.x, e.clientX), y: Math.min(down.y, e.clientY), w: Math.abs(e.clientX - down.x), h: Math.abs(e.clientY - down.y) });
      els.hover.style.display = 'none';
      return;
    }
    const t = pointTarget(e);
    if (!t) { els.hover.style.display = 'none'; return; }
    const r = t.getBoundingClientRect();
    show(els.hover, { x: r.left, y: r.top, w: r.width, h: r.height });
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
    if (e.button === 0 && e.type === 'mousedown') down = { x: e.clientX, y: e.clientY };
  }

  function onUp(e) {
    if (!e.isTrusted || inHost(e) || agentActive()) return;
    swallow(e);
    if (e.type !== 'mouseup' || !down) return;
    const start = down;
    down = null;
    els.drag.style.display = 'none';
    if (drag) {
      drag = null;
      const x = Math.min(start.x, e.clientX), y = Math.min(start.y, e.clientY);
      addPin({ node: null, page: { x: x + scrollX, y: y + scrollY, w: Math.abs(e.clientX - start.x), h: Math.abs(e.clientY - start.y) },
        selector: '', role: '', name: '', region: true });
      return;
    }
    const t = pointTarget(e);
    if (t) addPin({ node: t, selector: selectorFor(t), role: roleOf(t), name: nameOf(t), region: false });
  }

  function onKey(e) {
    if (e.key === 'Escape' && e.isTrusted) { e.preventDefault(); e.stopImmediatePropagation(); stopInspect(); }
  }

  const MOUSE_TYPES = ['click', 'dblclick', 'auxclick', 'contextmenu', 'pointerdown', 'pointerup', 'touchstart', 'touchend'];

  function startInspect() {
    if (inspect || !view.owned) return;
    ensure();
    inspect = true;
    pins = [];
    down = drag = null;
    buildPanel();
    window.addEventListener('mousemove', onMove, true);
    window.addEventListener('mousedown', onDown, true);
    window.addEventListener('mouseup', onUp, true);
    window.addEventListener('keydown', onKey, true);
    for (const type of MOUSE_TYPES) window.addEventListener(type, swallow, true);
    render();
  }

  function stopInspect() {
    if (!inspect) return;
    inspect = false;
    cancelAnimationFrame(frame);
    window.removeEventListener('mousemove', onMove, true);
    window.removeEventListener('mousedown', onDown, true);
    window.removeEventListener('mouseup', onUp, true);
    window.removeEventListener('keydown', onKey, true);
    for (const type of MOUSE_TYPES) window.removeEventListener(type, swallow, true);
    for (const key of ['pins', 'panel', 'hover', 'drag']) if (els[key]) els[key].remove();
    els.pins = els.panel = els.hover = els.drag = null;
    pins = [];
    if (host) render();
  }

  function toast(text, bad) {
    if (!root) return;
    const t = el('div', bad ? 'toast err' : 'toast', text);
    root.appendChild(t);
    setTimeout(() => t.remove(), 3200);
  }

  const frames = (n) => new Promise((resolve) => {
    const step = () => (n-- > 0 ? requestAnimationFrame(step) : setTimeout(resolve, 60));
    step();
  });

  async function send() {
    const data = pins.map((p) => {
      const r = pinRect(p);
      return { selector: p.selector, role: p.role, name: p.name, region: p.region, comment: p.comment.trim(),
        x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.w), h: Math.round(r.h) };
    });
    if (!data.length || els.send.disabled) return;
    els.panel.style.visibility = 'hidden';
    els.hover.style.display = 'none';
    els.label.style.visibility = 'hidden';
    await frames(2); // the capture must not show the comment box
    let reply;
    try {
      reply = await chrome.runtime.sendMessage({ type: 'comment', pins: data, vw: innerWidth, vh: innerHeight });
    } catch (e) {
      reply = { ok: false, error: 'The Nexus extension could not reach Core.' };
    }
    els.label.style.visibility = '';
    if (els.panel) els.panel.style.visibility = '';
    if (reply && reply.ok) {
      stopInspect();
      toast(`Sent to “${clip(reply.title || 'the session', 40)}”`);
    } else {
      toast((reply && reply.error) || 'Could not send the comment.', true);
    }
  }

  // -- the worker's messages ---------------------------------------------------------------------------------------

  chrome.runtime.onMessage.addListener((msg) => {
    if (!msg) return;
    if (msg.type === 'view') { view = msg.view || { owned: false }; render(); }
    else if (msg.type === 'inspect' && view.owned) (inspect && !msg.on ? stopInspect : startInspect)();
  });
  setInterval(() => { if (view.owned && host && !host.isConnected) { host = null; render(); } }, 2000);
  chrome.runtime.sendMessage({ type: 'hello' }).then((reply) => {
    if (reply && reply.view) { view = reply.view; render(); }
  }).catch(() => {});
})();
