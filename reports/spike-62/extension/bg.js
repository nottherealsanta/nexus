const URL = 'http://127.0.0.1:8791/ping';
async function probe() {
  try {
    const r = await fetch(URL, {cache: 'no-store'});
    const body = (await r.text()).trim();
    await chrome.storage.local.set({loopback: body, at: Date.now()});
    const tabs = await chrome.tabs.query({});
    for (const t of tabs) {
      if (t.id != null) {
        chrome.tabs.sendMessage(t.id, {type: 'loopback', body}).catch(() => {});
      }
    }
    await chrome.action.setBadgeText({text: 'OK'});
    await chrome.action.setTitle({title: 'Nexus spike: ' + body});
    return body;
  } catch (e) {
    await chrome.storage.local.set({loopback: 'ERROR ' + e, at: Date.now()});
    await chrome.action.setBadgeText({text: 'ERR'});
    return 'ERROR ' + e;
  }
}
chrome.runtime.onInstalled.addListener(probe);
chrome.runtime.onStartup.addListener(probe);
probe();
chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (msg && msg.type === 'probe') probe().then(sendResponse);
  return true;
});
