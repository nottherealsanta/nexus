// Main-world half of "Pause animations" (plan 68 D4). Evaluated by browser_pause.py as `(<this function>)(action)`;
// state lives on the window under a Symbol key, so a navigation (new window) drops it. CSS and Web Animations are
// frozen by Core over CDP; this covers what CDP cannot: rAF and timer callbacks, SVG SMIL, media and GIFs.
(function (action) {
  const KEY = Symbol.for('nexus.animation-pause');
  const totals = {timers: 0, svg: 0, media: 0, images: 0, frames: 0};

  const run = (win, depth) => {
    const doc = win.document;
    const st = win[KEY] || (win[KEY] = {paused: false});
    if (action === 'state') return !!st.paused;
    if (action === 'pause') {
      if (st.paused) return true;
      st.paused = true;
      const orig = {
        raf: win.requestAnimationFrame, caf: win.cancelAnimationFrame, st: win.setTimeout, ct: win.clearTimeout,
        si: win.setInterval, play: win.HTMLMediaElement.prototype.play,
      };
      st.orig = orig;
      st.rafQueue = new Map();
      st.held = new Map();
      st.nextRaf = 0x40000000;
      st.media = [];
      st.svg = [];
      st.images = [];
      win.requestAnimationFrame = function (cb) { const id = ++st.nextRaf; st.rafQueue.set(id, cb); return id; };
      win.cancelAnimationFrame = function (id) {
        if (st.rafQueue.delete(id)) return;
        return orig.caf.call(win, id);
      };
      win.setTimeout = function (handler, delay, ...args) {
        if (typeof handler !== 'function') return orig.st.call(win, handler, delay);
        const id = orig.st.call(win, function () {
          if (st.paused) st.held.set(id, () => handler.apply(this, args));
          else handler.apply(this, args);
        }, delay);
        return id;
      };
      win.clearTimeout = function (id) { st.held.delete(id); return orig.ct.call(win, id); };
      win.setInterval = function (handler, delay, ...args) {
        if (typeof handler !== 'function') return orig.si.call(win, handler, delay);
        return orig.si.call(win, function () { if (!st.paused) handler.apply(this, args); }, delay);
      };
      win.HTMLMediaElement.prototype.play = function () {
        if (st.paused) { if (!st.media.includes(this)) st.media.push(this); return Promise.resolve(); }
        return orig.play.apply(this, arguments);
      };
      for (const m of doc.querySelectorAll('video,audio')) {
        if (!m.paused) { try { m.pause(); st.media.push(m); } catch (_) {} }
      }
      for (const svg of doc.querySelectorAll('svg')) {
        try { if (!svg.animationsPaused()) { svg.pauseAnimations(); st.svg.push(svg); } } catch (_) {}
      }
      for (const img of doc.querySelectorAll('img')) {
        try {
          const src = img.currentSrc || img.src || '';
          if (!/\.gif(?:[?#]|$)|^data:image\/gif/i.test(src) || !img.complete || !img.naturalWidth) continue;
          const box = img.getBoundingClientRect();
          const canvas = doc.createElement('canvas');
          canvas.width = img.naturalWidth;
          canvas.height = img.naturalHeight;
          canvas.getContext('2d').drawImage(img, 0, 0);
          const style = win.getComputedStyle(img);
          canvas.className = img.className;
          canvas.style.cssText = `width:${box.width}px;height:${box.height}px;object-fit:${style.objectFit};` +
            `object-position:${style.objectPosition};display:${style.display === 'inline' ? 'inline-block' : style.display}`;
          st.images.push({img, canvas, display: img.style.getPropertyValue('display'),
            priority: img.style.getPropertyPriority('display')});
          img.parentNode.insertBefore(canvas, img);
          img.style.setProperty('display', 'none', 'important');
        } catch (_) {}
      }
      totals.media += st.media.length;
      totals.svg += st.svg.length;
      totals.images += st.images.length;
    } else {
      if (!st.paused) return false;
      st.paused = false;
      const orig = st.orig;
      win.requestAnimationFrame = orig.raf;
      win.cancelAnimationFrame = orig.caf;
      win.setTimeout = orig.st;
      win.clearTimeout = orig.ct;
      win.setInterval = orig.si;
      win.HTMLMediaElement.prototype.play = orig.play;
      for (const {img, canvas, display, priority} of st.images) {
        canvas.remove();
        if (display) img.style.setProperty('display', display, priority); else img.style.removeProperty('display');
      }
      for (const svg of st.svg) { try { svg.unpauseAnimations(); } catch (_) {} }
      for (const m of st.media) { try { orig.play.call(m).catch(() => {}); } catch (_) {} }
      for (const cb of st.rafQueue.values()) { try { orig.raf.call(win, cb); } catch (_) {} }
      for (const fn of st.held.values()) { orig.st.call(win, fn, 0); }
      totals.timers += st.rafQueue.size + st.held.size;
      st.rafQueue = st.held = null;
    }
    if (depth < 3) {
      for (const frame of doc.querySelectorAll('iframe,frame')) {
        try {
          if (frame.contentWindow && frame.contentWindow.document) { totals.frames++; run(frame.contentWindow, depth + 1); }
        } catch (_) { /* cross-origin frames are out of reach */ }
      }
    }
    return !!st.paused;
  };

  const paused = run(window, 0);
  return {paused, ...totals};
})
