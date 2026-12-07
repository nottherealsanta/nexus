(() => {
  if (globalThis.__nexusPicker) return;
  let mode = 'off', start = null, hover = null, next = 1;
  const pins = new Map();
  const host = document.createElement('div');
  const root = host.attachShadow({mode: 'closed'});
  const style = document.createElement('style');
  style.textContent = ':host{all:initial;position:fixed;inset:0;z-index:2147483647;pointer-events:none}.box{position:fixed;box-sizing:border-box;border:2px solid #6366f1;background:#6366f126;pointer-events:none}.badge{position:absolute;top:-12px;left:-12px;border-radius:50%;background:#4f46e5;color:white;font:12px sans-serif;padding:3px 6px}';
  root.appendChild(style);
  const highlight = document.createElement('div');
  highlight.className = 'box';
  highlight.style.display = 'none';
  root.appendChild(highlight);
  const ensure = () => { if (!host.isConnected && document.documentElement) document.documentElement.appendChild(host); };
  const rect = node => { const r = node.getBoundingClientRect(); return {x:r.left,y:r.top,w:r.width,h:r.height}; };
  const draw = (box, r) => { Object.assign(box.style, {left:r.x+'px',top:r.y+'px',width:Math.max(0,r.w)+'px',height:Math.max(0,r.h)+'px'}); };
  const clip = (s,n) => { s=String(s || '').replace(/\s+/g,' ').trim(); return s.length>n?s.slice(0,n-1)+'…':s; };
  const selector = node => {
    const unique = s => { try { return document.querySelectorAll(s).length === 1; } catch (_) { return false; } };
    if (node.id && unique('#'+CSS.escape(node.id))) return '#'+CSS.escape(node.id);
    for (const a of ['data-testid','data-test','data-cy','name','aria-label','placeholder','alt','title']) {
      const v=node.getAttribute(a); if (v && v.length<=60) { const s=`${node.localName}[${a}="${v.replace(/["\\]/g,'\\$&')}"]`; if(unique(s)) return s; }
    }
    const parts=[]; let cur=node;
    while(cur && cur.nodeType===1 && cur!==document.documentElement && parts.length<6) {
      if(cur.id && unique('#'+CSS.escape(cur.id))) { parts.unshift('#'+CSS.escape(cur.id)); break; }
      let p=cur.localName; const cls=[...cur.classList].filter(c=>/^[A-Za-z][\w-]{0,30}$/.test(c)&&!/\d{3,}/.test(c)).slice(0,2);
      if(cls.length) p+='.'+cls.map(CSS.escape).join('.');
      if(cur.parentElement) { const same=[...cur.parentElement.children].filter(c=>c.localName===cur.localName); if(same.length>1) p+=`:nth-of-type(${same.indexOf(cur)+1})`; }
      parts.unshift(p); if(unique(parts.join(' > '))) break; cur=cur.parentElement;
    }
    return parts.join(' > ');
  };
  const roles={a:'link',button:'button',select:'combobox',textarea:'textbox',img:'img',nav:'navigation',main:'main',ul:'list',ol:'list',li:'listitem',table:'table',form:'form',header:'banner',footer:'contentinfo',aside:'complementary',h1:'heading',h2:'heading',h3:'heading',h4:'heading',h5:'heading',h6:'heading',p:'paragraph',dialog:'dialog'};
  const role = n => n.getAttribute('role')?.split(/\s+/)[0] || (n.localName==='input' ? ({checkbox:'checkbox',radio:'radio',button:'button',submit:'button',reset:'button',range:'slider',search:'searchbox'}[(n.getAttribute('type')||'text').toLowerCase()] || 'textbox') : n.localName==='a'&&!n.hasAttribute('href')?'generic':roles[n.localName]||'generic');
  const name = n => { const ids=(n.getAttribute('aria-labelledby')||'').split(/\s+/).map(id=>document.getElementById(id)).filter(Boolean).map(x=>x.textContent).join(' '); const secret=n.localName==='input'&&n.type==='password'; const value=n.localName==='input'&&/^(button|submit|reset)$/i.test(n.type)?n.value:''; return clip(n.getAttribute('aria-label')||ids||n.labels?.[0]?.textContent||n.getAttribute('alt')||n.getAttribute('title')||value||(secret?'':n.getAttribute('placeholder'))||(secret?'':n.innerText||n.textContent),80); };
  const html = n => { if(!n || ['script','style'].includes(n.localName)) return ''; const c=n.cloneNode(true); c.querySelectorAll('script,style').forEach(x=>x.remove()); const fields=[...(c.matches('input,textarea')?[c]:[]),...c.querySelectorAll('input,textarea')]; for(const f of fields) { const secret=/password|passwd|secret|token/i.test(`${f.getAttribute('type')||''} ${f.getAttribute('name')||''} ${f.getAttribute('id')||''} ${f.getAttribute('autocomplete')||''}`); f.removeAttribute('value'); if(f.localName==='textarea') f.textContent=''; if(secret) for(const a of ['name','id','value','placeholder']) f.removeAttribute(a); } return clip(c.outerHTML,300); };
  const emit = data => { try { globalThis.__nexusPick(JSON.stringify(data)); } catch (_) {} };
  const bounds = p => p.node ? rect(p.node) : {x:p.page.x-scrollX,y:p.page.y-scrollY,w:p.page.w,h:p.page.h};
  function add(node, r, region) {
    if(pins.size>=20) return;
    const n=next++, box=document.createElement('div'), badge=document.createElement('span');
    box.className='box'; badge.className='badge'; badge.textContent=String(n); box.appendChild(badge); root.appendChild(box);
    const p={node, page:region?{x:r.x+scrollX,y:r.y+scrollY,w:r.w,h:r.h}:null,box,last:r}; pins.set(n,p); draw(box,r);
    emit({kind:'pick',pin:{n,...r,selector:region?'':selector(node),role:region?'':role(node),name:region?'':name(node),html:region?'':html(node),region}});
  }
  globalThis.__nexusPicker = command => {
    ensure();
    if(command.action==='visibility') host.style.visibility=command.visible?'visible':'hidden';
    if(command.mode) { mode=command.mode; start=null; highlight.style.display='none'; }
    if(command.action==='clear') { for(const p of pins.values()) p.box.remove(); pins.clear(); next=1; }
    if(command.action==='remove') { const p=pins.get(command.pin); if(p) p.box.remove(); pins.delete(command.pin); }
  };
  // As in the extension: in element mode a click pins the element and a drag of more than 6 px marks a region;
  // region mode always marks a region.
  const dragged = e => start && Math.hypot(e.clientX-start.x, e.clientY-start.y) > 6;
  const box = e => ({x:Math.min(start.x,e.clientX),y:Math.min(start.y,e.clientY),w:Math.abs(e.clientX-start.x),h:Math.abs(e.clientY-start.y)});
  addEventListener('mousemove', e => { if(!e.isTrusted || mode==='off') return; ensure(); if(start && (mode!=='element' || dragged(e))) { draw(highlight,box(e)); highlight.style.display='block'; } else if(mode==='element') { hover=document.elementFromPoint(e.clientX,e.clientY); if(hover && hover!==host) { draw(highlight,rect(hover)); highlight.style.display='block'; } } },true);
  addEventListener('mousedown',e=>{ if(!e.isTrusted || mode==='off') return; e.preventDefault(); e.stopImmediatePropagation(); start={x:e.clientX,y:e.clientY}; },true);
  addEventListener('mouseup',e=>{ if(!e.isTrusted || mode==='off'||!start) return; e.preventDefault(); e.stopImmediatePropagation(); if(mode==='element' && !dragged(e)) { const node=document.elementFromPoint(e.clientX,e.clientY); if(node && node!==host) add(node,rect(node),false); } else { const r=box(e); if(r.w>=3&&r.h>=3) add(null,r,true); } start=null; highlight.style.display='none'; },true);
  addEventListener('click',e=>{if(e.isTrusted && mode!=='off'){e.preventDefault();e.stopImmediatePropagation();}},true);
  addEventListener('keydown',e=>{if(e.isTrusted&&mode!=='off'&&e.key==='Escape'){mode='off';highlight.style.display='none';e.preventDefault();e.stopImmediatePropagation();emit({kind:'cancel'});}},true);
  let scheduled=false; const update=()=>{if(scheduled)return;scheduled=true;requestAnimationFrame(()=>{scheduled=false;ensure();for(const [n,p] of pins){const r=bounds(p);draw(p.box,r);if(Object.keys(r).some(k=>Math.abs(r[k]-p.last[k])>0.5)){p.last=r;emit({kind:'pin_moved',n,...r});}}});};
  addEventListener('scroll',update,true); addEventListener('resize',update,true);
  ensure();
})();
