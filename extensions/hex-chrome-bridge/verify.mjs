import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';

assert.equal(process.platform, 'darwin', 'The fixture uses the macOS sandbox and native host');
assert.equal(process.argv.length, 4, 'Usage: node verify.mjs <Chrome for Testing binary> <hex binary>');
const chrome = fs.realpathSync(process.argv[2]);
const hex = fs.realpathSync(process.argv[3]);
const source = fs.realpathSync(path.dirname(fileURLToPath(import.meta.url)));
const fallback = process.env.FORCE_FALLBACK === '1';

const fixture = `<!doctype html>
<html data-site-rev="12">
<meta charset="utf-8">
<title>Hex browser fixture</title>
<style>
  body { min-height: 3000px; margin: 0; }
  textarea, [contenteditable] { display: block; }
  #container { overflow: auto; height: 40px; }
  #container > div { height: 600px; }
  #kpi-spread { position: fixed; left: 20px; top: 200px; width: 180px; height: 60px; }
  [data-site-draft-badge] { position: fixed; left: 20px; top: 200px; width: 40px; height: 40px; z-index: 9999; }
</style>
<textarea id="edit">Hello selected 😀 world</textarea>
<input id="line" value="Line selected text">
<div id="rich" contenteditable="true">Rich <b>selected</b> text</div>
<input id="secret" type="password" value="fixture-secret">
<input id="delete-text" value="keep remove">
<button id="focus-delete">Focus delete input</button>
<button id="observe">Observe</button>
<div id="container"><div></div></div>
<div id="kpi-spread"><span>SPREAD</span><strong> +500 bps</strong></div>
<div data-site-draft-badge="true">Slippy HUD</div>
<script>
  const edit = document.querySelector('#edit');
  const line = document.querySelector('#line');
  const rich = document.querySelector('#rich');
  const secret = document.querySelector('#secret');
  const deleteText = document.querySelector('#delete-text');
  let count = 0;
  const selectInput = (input, start, end) => {
    input.focus();
    input.setSelectionRange(start, end);
  };
  selectInput(edit, 6, 17);
  edit.addEventListener('input', () => selectInput(line, 5, 13));
  line.addEventListener('input', () => {
    rich.focus();
    const range = new Range();
    range.selectNodeContents(rich.querySelector('b'));
    getSelection().removeAllRanges();
    getSelection().addRange(range);
  });
  rich.addEventListener('input', () => {
    secret.focus();
    secret.select();
  });
  document.querySelector('#focus-delete').onclick = () => selectInput(deleteText, 4, 11);
  document.querySelector('#observe').onclick = () => {
    fetch('/observed', { method: 'POST', body: JSON.stringify({
      count: ++count, value: edit.value, line: line.value, rich: rich.textContent,
      deleteText: deleteText.value,
    }) });
  };
  if (location.pathname === '/main') window.open('/second', '_blank');
</script>`;

process.umask(0o077);
const runtime = fs.mkdtempSync('/private/tmp/hex-chrome-bridge-');
const profile = path.join(runtime, 'profile');
const home = path.join(runtime, 'home');
const socket = path.join(runtime, 'host.sock');
const extension = fallback ? path.join(runtime, 'extension') : source;
const log = path.join(runtime, 'chrome.log');
const server = net.createServer();
const observations = [];
const web = http.createServer((request, response) => {
  if (request.method === 'POST' && request.url === '/observed') {
    request.setEncoding('utf8');
    let body = '';
    request.on('data', chunk => { body += chunk; });
    request.on('end', () => {
      observations.push(JSON.parse(body));
      response.writeHead(204).end();
    });
    return;
  }
  response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' }).end(fixture);
});

let peer;
let browser;
let logFd;

async function within(promise, ms, message) {
  const cancel = new AbortController();
  try {
    return await Promise.race([
      promise,
      delay(ms, undefined, { signal: cancel.signal }).then(() => { throw new Error(message); }),
    ]);
  } finally {
    cancel.abort();
  }
}

async function poll(check, message) {
  for (let attempt = 0; attempt < 60; attempt++) {
    const result = await check();
    if (result) return result;
    await delay(100);
  }
  throw new Error(message);
}

function requestsTo(peer) {
  const limit = 1024 * 1024;
  const pending = new Map();
  let id = 0;
  let received = Buffer.alloc(0);

  peer.on('data', chunk => {
    received = Buffer.concat([received, chunk]);
    while (received.length >= 4) {
      const length = received.readUInt32LE();
      assert.ok(length > 0 && length <= limit);
      if (received.length < 4 + length) return;
      const response = JSON.parse(received.subarray(4, 4 + length).toString('utf8'));
      received = received.subarray(4 + length);
      pending.get(response.id)?.resolve(response);
    }
  });
  peer.on('error', error => {
    for (const { reject } of pending.values()) reject(error);
  });
  peer.on('close', () => {
    for (const { reject } of pending.values()) reject(new Error('Native host disconnected'));
  });

  return async function ask(op, fields = {}) {
    const requestId = ++id;
    const body = Buffer.from(JSON.stringify({ id: requestId, op, ...fields }), 'utf8');
    const header = Buffer.alloc(4);
    header.writeUInt32LE(body.length);
    try {
      const result = new Promise((resolve, reject) => pending.set(requestId, { resolve, reject }));
      peer.write(Buffer.concat([header, body]));
      return await within(result, 2_500, `Chrome timed out on ${op}`);
    } finally {
      pending.delete(requestId);
    }
  };
}

try {
  if (fallback) {
    fs.cpSync(source, extension, { recursive: true });
    const manifestPath = path.join(extension, 'manifest.json');
    const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
    manifest.content_scripts[0].js.unshift('disable-exec-command.js');
    fs.writeFileSync(manifestPath, JSON.stringify(manifest));
    fs.writeFileSync(path.join(extension, 'disable-exec-command.js'), 'document.execCommand = () => false;\n');
  }

  const manifest = JSON.parse(fs.readFileSync(path.join(extension, 'manifest.json'), 'utf8'));
  const idSource = manifest.key ? Buffer.from(manifest.key, 'base64') : Buffer.from(extension, 'utf8');
  const extensionId = createHash('sha256').update(idSource).digest('hex')
    .slice(0, 32).replace(/[0-9a-f]/g, digit => String.fromCharCode(97 + parseInt(digit, 16)));
  assert.equal(extensionId, 'dnlklhplompplhhcekmhocbohfhjmihe', 'Expected deterministic manifest key ID');
  const registration = path.join(profile, 'NativeMessagingHosts');
  fs.mkdirSync(registration, { recursive: true, mode: 0o700 });
  fs.mkdirSync(home, { mode: 0o700 });
  const hostName = 'com.anomaly.hex.chrome_bridge';
  fs.writeFileSync(path.join(registration, `${hostName}.json`), JSON.stringify({
    name: hostName,
    description: 'Hex Chrome bridge fixture',
    type: 'stdio',
    path: hex,
    allowed_origins: [`chrome-extension://${extensionId}/`],
  }));

  server.listen(socket);
  web.listen(0, '127.0.0.1');
  await Promise.all([once(server, 'listening'), once(web, 'listening')]);
  fs.chmodSync(socket, 0o600);

  const google = path.join(os.homedir(), 'Library/Application Support/Google');
  const forbidden = ['Chrome', 'Chrome Beta', 'Chrome Dev', 'Chrome Canary', 'Chrome for Testing']
    .map(name => `(subpath ${JSON.stringify(path.join(google, name))})`)
    .join(' ');
  const policy = `(version 1)(allow default)(deny file-read* file-write* ${forbidden})`;
  const connected = once(server, 'connection');
  logFd = fs.openSync(log, 'w');
  browser = spawn('/usr/bin/sandbox-exec', [
    '-p', policy, chrome, '--headless', '--no-sandbox', '--use-mock-keychain',
    '--no-first-run', '--no-default-browser-check', '--disable-background-networking',
    '--disable-component-update', '--disable-popup-blocking',
    `--user-data-dir=${profile}`, `--disable-extensions-except=${extension}`,
    `--load-extension=${extension}`, `http://127.0.0.1:${web.address().port}/main`,
  ], {
    env: {
      ...process.env,
      HOME: home,
      CFFIXED_USER_HOME: home,
      TMPDIR: runtime,
      HEX_APPLICATION_SUPPORT_DIR: path.join(runtime, 'hex-data'),
      HEX_CHROME_BRIDGE_SOCKET: socket,
    },
    stdio: ['ignore', 'ignore', logFd],
  });
  const prematureExit = once(browser, 'exit').then(([code, signal]) => {
    throw new Error(`Chrome exited before the native host connected (${code ?? signal})`);
  });
  [peer] = await within(Promise.race([connected, prematureExit]), 15_000, 'Chrome did not launch the native host');
  const ask = requestsTo(peer);

  const ping = await ask('ping', { echo: 'Chrome → Hex ✓' });
  assert.equal(ping.status, 'verified');
  assert.ok(ping.pong === 'Chrome → Hex ✓');
  const tabs = await poll(async () => {
    const reply = await ask('list_tabs');
    return reply.tabs?.length === 2 && reply.tabs;
  }, 'Expected two fixture tabs');
  const active = tabs.find(tab => tab.active);
  const background = tabs.find(tab => !tab.active);
  assert.ok(active && background);
  const tab = { tab_id: background.tab_id };
  await poll(async () => (await ask('probe', tab)).status === 'verified', 'Background tab did not answer');
  await poll(async () => {
    const result = await ask('read_selection');
    return result.tab_id === active.tab_id && result.selection === 'selected 😀';
  }, 'Active tab selection was unavailable');

  const original = await ask('read_selection', tab);
  assert.equal(original.tab_id, background.tab_id);
  assert.ok(original.selection === 'selected 😀');
  assert.ok(original.receipt);
  assert.equal((await ask('replace_selection', { ...tab, receipt: 'stale', text: 'wrong' })).status, 'conflict');

  const expectedMethod = fallback ? 'fallback' : 'execCommand';
  async function replace(selection, text) {
    const selected = await ask('read_selection', tab);
    assert.ok(selected.selection === selection);
    assert.ok(selected.receipt);
    const result = await ask('replace_selection', { ...tab, receipt: selected.receipt, text });
    assert.equal(result.status, 'verified');
    assert.equal(result.method, expectedMethod);
    assert.equal((await ask('replace_selection', { ...tab, receipt: selected.receipt, text })).status, 'conflict');
  }

  await replace('selected 😀', 'replaced ✓');
  await replace('selected', 'changed');
  await replace('selected', 'updated');
  const protectedField = await ask('read_selection', tab);
  assert.ok(protectedField.selection === '' && protectedField.receipt === undefined);

  assert.equal((await ask('click', { ...tab, selector: '#focus-delete' })).status, 'unverifiable');
  await replace(' remove', '');
  const viewport = await ask('scroll', { ...tab, dy: 240 });
  assert.equal(viewport.status, 'verified');
  assert.equal(viewport.after - viewport.before, 240);
  const container = await ask('scroll', { ...tab, selector: '#container', dy: 120 });
  assert.equal(container.status, 'verified');
  assert.equal(container.after - container.before, 120);

  const inspected = await ask('inspect_points', {
    ...tab,
    points: [
      { x: 30, y: 215 }, // covered by [data-site-draft-badge]; must hit #kpi-spread underneath
      { x: 10, y: 80 },  // near #secret password field; must never leak value
    ],
  });
  assert.equal(inspected.status, 'verified');
  assert.equal(inspected.site_rev, 12);
  assert.equal(inspected.url, background.url);
  assert.equal(inspected.elements[0]?.selector, '#kpi-spread');
  assert.equal(inspected.elements[0]?.text, 'SPREAD +500 bps');
  assert.ok(!JSON.stringify(inspected).includes('fixture-secret'), 'inspect_points must never leak password values');

  const ratioInspected = await ask('inspect_points', { ...tab, points: [{ rx: 0.1, ry: 0.4 }] });
  assert.equal(ratioInspected.status, 'verified');
  assert.equal(ratioInspected.site_rev, 12);

  assert.equal((await ask('click', { ...tab, selector: '#observe' })).status, 'unverifiable');
  const observed = await poll(() => observations[0], 'The page did not report the click');
  assert.equal(observed.count, 1);
  assert.ok(observed.value === 'Hello replaced ✓ world');
  assert.ok(observed.line === 'Line changed text');
  assert.ok(observed.rich === 'Rich updated text');
  assert.ok(observed.deleteText === 'keep');

  assert.equal((await ask('list_tabs')).tabs.find(tab => tab.active).tab_id, active.tab_id);
  assert.ok((await ask('read_selection')).selection === 'selected 😀');
  assert.equal(fs.existsSync(path.join(profile, 'DevToolsActivePort')), false);
  assert.equal(fs.existsSync(path.join(runtime, 'hex-data')), false);
  console.log(`Chrome to Hex via Native Messaging: textarea, input, contenteditable and delete verified (${expectedMethod})`);
  console.log('Stale and reused receipts rejected, password selection empty, click observed, viewport and container scrolled');
  console.log('Active tab unchanged, DevToolsActivePort absent, Hex application data untouched');
} catch (error) {
  if (fs.existsSync(log)) console.error(fs.readFileSync(log, 'utf8').split('\n').slice(-20).join('\n'));
  throw error;
} finally {
  peer?.destroy();
  if (browser?.exitCode === null && !browser.signalCode && browser.pid) {
    const closed = once(browser, 'close');
    browser.kill();
    await within(closed, 5_000, 'Chrome did not exit').catch(() => browser.kill('SIGKILL'));
  }
  if (logFd !== undefined) fs.closeSync(logFd);
  server.close();
  web.closeAllConnections();
  web.close();
  fs.rmSync(runtime, { recursive: true, force: true });
}
