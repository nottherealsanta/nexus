document.documentElement.dataset.nexusSpike = 'content-loaded';
const box = document.createElement('div');
box.id = 'nexus-spike-box';
box.textContent = 'Nexus spike extension loaded';
box.style.cssText = 'position:fixed;right:8px;bottom:8px;z-index:2147483647;background:#111;color:#0f0;padding:4px 8px;font:12px monospace;border-radius:4px';
(document.body || document.documentElement).appendChild(box);

chrome.storage.local.get('loopback').then(({loopback}) => {
  if (loopback) document.documentElement.dataset.nexusLoopback = loopback;
});
chrome.runtime.onMessage.addListener((msg) => {
  if (msg && msg.type === 'loopback') {
    document.documentElement.dataset.nexusLoopback = msg.body;
    const el = document.getElementById('nexus-spike-box');
    if (el) el.textContent = 'Nexus spike: ' + msg.body;
  }
});
