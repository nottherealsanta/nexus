(() => {
  // Isolated-world hit testing for the native comment overlay (plan 68 step 3). No UI is created: Rune draws the
  // hover box, drag rectangle and markers itself and only asks this world what is where.
  if (globalThis.__nexusHitTest) return;
  const MAX_ELEMENTS = 20;
  const MAX_SELECTION = 2000;
  const CONTROL = new Set(['a', 'button', 'input', 'select', 'textarea', 'label', 'summary', 'details']);
  const SKIP = new Set(['html', 'head', 'body', 'script', 'style', 'link', 'meta', 'noscript', 'template', 'br']);
  let paused = null;  // {animations, videos} while paused; lost on navigation with this world

  const now = () => performance.now();
  const clip = (s, n) => { s = String(s == null ? '' : s).replace(/\s+/g, ' ').trim(); return s.length > n ? s.slice(0, n - 1).trimEnd() + '…' : s; };
  const rect = node => { const r = node.getBoundingClientRect(); return {x: r.left, y: r.top, w: r.width, h: r.height}; };
  const r4 = v => Math.round(v * 100) / 100;

  const unique = s => { try { return document.querySelectorAll(s).length === 1; } catch (_) { return false; } };
  const selector = node => {
    if (node.id && unique('#' + CSS.escape(node.id))) return '#' + CSS.escape(node.id);
    for (const a of ['data-testid', 'data-test', 'data-cy', 'name', 'aria-label', 'placeholder', 'alt', 'title']) {
      const v = node.getAttribute(a);
      if (v && v.length <= 60) {
        const s = `${node.localName}[${a}="${v.replace(/["\\]/g, '\\$&')}"]`;
        if (unique(s)) return s;
      }
    }
    const parts = []; let cur = node;
    while (cur && cur.nodeType === 1 && cur !== document.documentElement && parts.length < 6) {
      if (cur.id && unique('#' + CSS.escape(cur.id))) { parts.unshift('#' + CSS.escape(cur.id)); break; }
      let p = cur.localName;
      const cls = [...cur.classList].filter(c => /^[A-Za-z][\w-]{0,30}$/.test(c) && !/\d{3,}/.test(c)).slice(0, 2);
      if (cls.length) p += '.' + cls.map(CSS.escape).join('.');
      if (cur.parentElement) {
        const same = [...cur.parentElement.children].filter(c => c.localName === cur.localName);
        if (same.length > 1) p += `:nth-of-type(${same.indexOf(cur) + 1})`;
      }
      parts.unshift(p);
      if (unique(parts.join(' > '))) break;
      cur = cur.parentElement;
    }
    return parts.join(' > ');
  };

  const roles = {a: 'link', button: 'button', select: 'combobox', textarea: 'textbox', img: 'img', nav: 'navigation',
    main: 'main', ul: 'list', ol: 'list', li: 'listitem', table: 'table', form: 'form', header: 'banner',
    footer: 'contentinfo', aside: 'complementary', h1: 'heading', h2: 'heading', h3: 'heading', h4: 'heading',
    h5: 'heading', h6: 'heading', p: 'paragraph', dialog: 'dialog'};
  const role = n => n.getAttribute('role')?.split(/\s+/)[0]
    || (n.localName === 'input'
      ? ({checkbox: 'checkbox', radio: 'radio', button: 'button', submit: 'button', reset: 'button', range: 'slider',
          search: 'searchbox'}[(n.getAttribute('type') || 'text').toLowerCase()] || 'textbox')
      : n.localName === 'a' && !n.hasAttribute('href') ? 'generic' : roles[n.localName] || 'generic');
  const name = n => {
    const ids = (n.getAttribute('aria-labelledby') || '').split(/\s+/).map(id => document.getElementById(id))
      .filter(Boolean).map(x => x.textContent).join(' ');
    const secret = n.localName === 'input' && n.type === 'password';
    const value = n.localName === 'input' && /^(button|submit|reset)$/i.test(n.type) ? n.value : '';
    return clip(n.getAttribute('aria-label') || ids || n.labels?.[0]?.textContent || n.getAttribute('alt')
      || n.getAttribute('title') || value || (secret ? '' : n.getAttribute('placeholder'))
      || (secret ? '' : n.innerText || n.textContent), 80);
  };
  const html = n => {
    if (!n || ['script', 'style'].includes(n.localName)) return '';
    if (n === document.documentElement || n === document.body) return '';
    if (n.querySelectorAll('*').length > 200) {  // a huge container: the tag with its attributes is enough
      const shallow = n.cloneNode(false);
      shallow.removeAttribute('style');
      return clip(shallow.outerHTML, 300);
    }
    const c = n.cloneNode(true);
    c.querySelectorAll('script,style').forEach(x => x.remove());
    const fields = [...(c.matches('input,textarea') ? [c] : []), ...c.querySelectorAll('input,textarea')];
    for (const f of fields) {
      const secret = /password|passwd|secret|token/i.test(
        `${f.getAttribute('type') || ''} ${f.getAttribute('name') || ''} ${f.getAttribute('id') || ''} ${f.getAttribute('autocomplete') || ''}`);
      f.removeAttribute('value');
      if (f.localName === 'textarea') f.textContent = '';
      if (secret) for (const a of ['name', 'id', 'value', 'placeholder']) f.removeAttribute(a);
    }
    return clip(c.outerHTML, 300);
  };
  const describe = node => {
    const r = rect(node);
    return {selector: selector(node), role: role(node), name: name(node), tag: node.localName, id: node.id || '',
      classes: [...node.classList].slice(0, 8), html: html(node),
      x: r4(r.x), y: r4(r.y), w: r4(r.w), h: r4(r.h)};
  };

  // Chrome exposes caretRangeFromPoint; newer builds also caretPositionFromPoint. Either gives a text position
  // without dispatching a mouse event, so selection works while Rune forwards no input to the page.
  const caretAt = (x, y) => {
    if (document.caretPositionFromPoint) {
      const p = document.caretPositionFromPoint(x, y);
      if (p) return {node: p.offsetNode, offset: p.offset};
    }
    if (document.caretRangeFromPoint) {
      const r = document.caretRangeFromPoint(x, y);
      if (r) return {node: r.startContainer, offset: r.startOffset};
    }
    return null;
  };
  const textAt = (x, y) => {
    const c = caretAt(x, y);
    if (!c) return '';
    let node = c.node, offset = c.offset;
    if (node.nodeType === 1) {
      const child = node.childNodes[Math.min(offset, node.childNodes.length - 1)];
      if (!child || child.nodeType !== 3) return clip(node.innerText || node.textContent, 80);
      node = child; offset = 0;
    }
    if (node.nodeType !== 3) return '';
    const value = node.data;
    const word = ch => /[\p{L}\p{N}_]/u.test(ch);
    let s = offset, e = offset;
    while (s > 0 && word(value[s - 1])) s--;
    while (e < value.length && word(value[e])) e++;
    return clip(value.slice(s, e) || value, 80);
  };

  const point = (x, y) => {
    const t0 = now();
    const node = document.elementFromPoint(x, y);
    const big = node === document.body || node === document.documentElement;
    const result = {element: node ? describe(node) : null, text: node && !big ? textAt(x, y) : ''};
    result.latency_ms = r4(now() - t0);
    return result;
  };

  const mostlyInside = (b, r) => {
    const iw = Math.max(0, Math.min(b.x + b.w, r.x + r.w) - Math.max(b.x, r.x));
    const ih = Math.max(0, Math.min(b.y + b.h, r.y + r.h) - Math.max(b.y, r.y));
    const area = b.w * b.h;
    return area > 0 && (iw * ih) / area >= 0.5;
  };
  const depth = el => { let d = 0; while (el.parentElement) { d++; el = el.parentElement; } return d; };
  const isControl = el => CONTROL.has(el.localName) || !!el.getAttribute('role') || el.isContentEditable;
  const meaningful = el => {
    if (SKIP.has(el.localName) || el.getAttribute('aria-hidden') === 'true') return false;
    if (isControl(el)) return true;
    if (['img', 'svg', 'video', 'canvas', 'picture', 'iframe'].includes(el.localName)) return true;
    for (const child of el.childNodes) if (child.nodeType === 3 && child.textContent.trim()) return true;
    return false;
  };
  // A guard span inside a button (or an image inside a link) is not what the user means: climb to the nearest
  // control or landmark that is still mostly inside the rectangle.
  const promote = (el, r) => {
    let best = el;
    for (let p = el.parentElement; p && p !== document.body && p !== document.documentElement; p = p.parentElement) {
      if (!mostlyInside(rect(p), r)) break;
      if (isControl(p) || role(p) !== 'generic') {
        best = p;
        if (CONTROL.has(p.localName)) break;
      }
    }
    return best;
  };
  const inOrder = (a, b) => a === b ? 0 : (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1);

  const rects = (x, y, w, h) => {
    const t0 = now();
    const x0 = Math.max(0, Math.min(x, innerWidth)), y0 = Math.max(0, Math.min(y, innerHeight));
    const x1 = Math.max(0, Math.min(x + w, innerWidth)), y1 = Math.max(0, Math.min(y + h, innerHeight));
    const r = {x: x0, y: y0, w: Math.max(0, x1 - x0), h: Math.max(0, y1 - y0)};
    const candidates = [];
    for (const el of document.body ? document.body.querySelectorAll('*') : []) {
      if (!meaningful(el)) continue;
      const b = rect(el);
      if (b.w <= 0 || b.h <= 0) continue;
      if (!mostlyInside(b, r)) continue;
      candidates.push({el, b, depth: depth(el)});
    }
    // Deepest first, so an ancestor is dropped when one of its descendants is kept; then promote controls and
    // keep DOM order. The cap is applied after dedupe so 20 is 20 distinct targets.
    candidates.sort((a, b) => b.depth - a.depth || a.b.w * a.b.h - b.b.w * b.b.h);
    const kept = [];
    for (const item of candidates) {
      const el = promote(item.el, r);
      if (kept.some(k => k === el || k.contains(el) || el.contains(k))) continue;
      kept.push(el);
    }
    kept.sort(inOrder);
    const shown = kept.slice(0, MAX_ELEMENTS);
    const elements = shown.map(describe);
    return {elements, count: elements.length, truncated: kept.length > MAX_ELEMENTS, x: r4(r.x), y: r4(r.y),
      w: r4(r.w), h: r4(r.h), latency_ms: r4(now() - t0)};
  };

  const union = list => {
    if (!list.length) return null;
    const x = Math.min(...list.map(r => r.x)), y = Math.min(...list.map(r => r.y));
    return {x, y, w: Math.max(...list.map(r => r.x + r.w)) - x, h: Math.max(...list.map(r => r.y + r.h)) - y};
  };
  const selection = (start, end) => {
    const t0 = now();
    if (start && end) {
      let a = caretAt(start.x, start.y), b = caretAt(end.x, end.y);
      if (!a || !b) return {text: '', element: null, rects: [], x: 0, y: 0, w: 0, h: 0,
        latency_ms: r4(now() - t0)};
      const ra = document.createRange(); ra.setStart(a.node, a.offset);
      const rb = document.createRange(); rb.setStart(b.node, b.offset);
      if (ra.compareBoundaryPoints(Range.START_TO_START, rb) > 0) [a, b] = [b, a];
      const range = document.createRange();
      range.setStart(a.node, a.offset);
      range.setEnd(b.node, b.offset);
      const sel = getSelection();
      sel.removeAllRanges();
      sel.addRange(range);
    }
    const sel = getSelection();
    if (!sel || !sel.rangeCount) {
      return {text: '', element: null, rects: [], x: 0, y: 0, w: 0, h: 0, latency_ms: r4(now() - t0)};
    }
    const range = sel.getRangeAt(0);
    const container = range.commonAncestorContainer.nodeType === 1
      ? range.commonAncestorContainer : range.commonAncestorContainer.parentElement;
    const boxes = [...range.getClientRects()].filter(b => b.width > 0 && b.height > 0)
      .slice(0, 100).map(b => ({x: r4(b.left), y: r4(b.top), w: r4(b.width), h: r4(b.height)}));
    const u = union(boxes) || {x: 0, y: 0, w: 0, h: 0};
    return {text: clip(sel.toString(), MAX_SELECTION), element: container ? describe(container) : null,
      rects: boxes, x: r4(u.x), y: r4(u.y), w: r4(u.w), h: r4(u.h), latency_ms: r4(now() - t0)};
  };

  const animations = action => {
    if (action === 'pause') {
      if (paused) return {paused: true, animations: paused.animations.length, videos: paused.videos.length};
      const running = [], videos = [];
      for (const a of (document.getAnimations ? document.getAnimations() : [])) {
        try { if (a.playState === 'running') { a.pause(); running.push(a); } } catch (_) {}
      }
      for (const v of document.querySelectorAll('video')) {
        if (!v.paused) { try { v.pause(); videos.push(v); } catch (_) {} }
      }
      paused = {animations: running, videos};
      return {paused: true, animations: running.length, videos: videos.length};
    }
    if (action === 'resume') {
      const was = paused || {animations: [], videos: []};
      paused = null;
      for (const a of was.animations) { try { a.play(); } catch (_) {} }
      for (const v of was.videos) { try { v.play().catch(() => {}); } catch (_) {} }
      return {paused: false, animations: was.animations.length, videos: was.videos.length};
    }
    return {paused: !!paused, animations: paused ? paused.animations.length : 0,
      videos: paused ? paused.videos.length : 0};
  };

  globalThis.__nexusHitTest = command => {
    const action = command && command.action;
    if (action === 'point') return point(Number(command.x), Number(command.y));
    if (action === 'rect') return rects(Number(command.x), Number(command.y), Number(command.w), Number(command.h));
    if (action === 'selection') return selection(command.start || null, command.end || null);
    if (action === 'animations') return animations(command.animations || 'state');
    throw new Error('unknown hit-test action');
  };
})();
