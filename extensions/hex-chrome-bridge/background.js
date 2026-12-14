const HOST = 'com.anomaly.hex.chrome_bridge';
const WEB_ORIGINS = ['http://*/*', 'https://*/*'];
const MAX_FRAME = 1024 * 1024;
const MUTATIONS = new Set(['replace_selection', 'click', 'scroll']);

let connection;
let queue = Promise.resolve();
let lastAttempt = -Infinity;

function unavailable(reason) {
  return { status: 'unavailable', reason };
}

async function dispatch(port, request) {
  if (request.op === 'ping') return { status: 'verified', pong: request.echo };
  if (request.op === 'list_tabs') {
    const tabs = await chrome.tabs.query({ url: WEB_ORIGINS });
    return {
      status: 'verified',
      tabs: tabs.filter(tab => tab.id >= 0).map(({ id, title, url, active }) => ({
        tab_id: id, title: title?.toWellFormed(), url, active,
      })),
    };
  }

  const tab = request.tab_id == null
    ? (await chrome.tabs.query({ active: true, lastFocusedWindow: true }))[0]
    : await chrome.tabs.get(request.tab_id);
  if (tab?.id == null || !/^https?:\/\//.test(tab.url ?? '')) {
    return unavailable('Tab is outside the bridge scope');
  }
  if (connection !== port) return unavailable('Native host disconnected');
  try {
    const result = await chrome.tabs.sendMessage(tab.id, request, { frameId: 0 });
    if (request.op === 'inspect_points' && result?.status === 'verified' &&
        result.url !== tab.url) return unavailable('Page changed during inspection');
    if (result) return { ...result, tab_id: tab.id };
  } catch {
    // Navigation can close the message port after an action takes effect.
  }
  return MUTATIONS.has(request.op)
    ? { status: 'unverifiable', tab_id: tab.id, reason: 'Page did not confirm the action' }
    : unavailable('Page did not answer');
}

function connect() {
  const now = Date.now();
  if (connection || now - lastAttempt < 1_000) return;
  lastAttempt = now;
  const port = chrome.runtime.connectNative(HOST);
  connection = port;
  port.onDisconnect.addListener(() => {
    // Read lastError so Chrome does not report it as an unchecked extension error.
    void chrome.runtime.lastError;
    if (connection === port) connection = undefined;
  });

  port.onMessage.addListener(request => {
    queue = queue.then(async () => {
      if (connection !== port) return;
      let result;
      try {
        result = await dispatch(port, request);
      } catch {
        result = unavailable('Chrome could not reach the requested page');
      }
      if (connection !== port) return;

      let reply = { id: request.id, ...result };
      if (new TextEncoder().encode(JSON.stringify(reply)).length > MAX_FRAME) {
        reply = { id: request.id, ...unavailable('Chrome bridge response exceeds the frame limit') };
      }
      try {
        port.postMessage(reply);
      } catch {
        connection = undefined;
        port.disconnect();
      }
    });
  });
}

chrome.runtime.onInstalled.addListener(connect);
chrome.runtime.onStartup.addListener(connect);
chrome.tabs.onActivated.addListener(connect);
chrome.windows.onFocusChanged.addListener(windowId => {
  if (windowId !== chrome.windows.WINDOW_ID_NONE) connect();
});
chrome.runtime.onMessage.addListener((message, sender) => {
  if (message.ready === true && sender.id === chrome.runtime.id && sender.frameId === 0) connect();
});
