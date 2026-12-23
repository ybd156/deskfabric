// Desktop-browser smoke test for the iOS controller spike page.
//
// What it proves (on desktop Chrome, NOT on iOS Safari):
//   - the page loads with zero console errors / exceptions (CSP included)
//   - local mock host -> FrameRenderer decodes frames and paints the canvas
//   - pointer gestures (tap, double tap, drag, right click, two-finger scroll,
//     wheel) and keyboard / text / sticky-modifier / TV d-pad input map to the
//     protocol action shapes
//   - remote path: Node "host" -> mock-relay -> page (RD 24-byte v1.1 frame
//     header + JPEG) and controller input is forwarded back to the host
//
// Usage: node scripts/smoke-browser.mjs
// Requires a local Chrome/Edge (CHROME_PATH overrides discovery).

import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { startMockRelay } from '../mock-relay.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, '..');
const shotDir = path.join(root, 'screenshots');

const CHROME_CANDIDATES = [
  process.env.CHROME_PATH,
  'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
  'C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe',
  path.join(process.env.LOCALAPPDATA || '', 'Google\\Chrome\\Application\\chrome.exe'),
  'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
  'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/usr/bin/google-chrome',
  '/usr/bin/chromium',
  '/usr/bin/chromium-browser',
].filter(Boolean);

const results = [];
let failed = 0;
function check(label, cond, detail = '') {
  const ok = !!cond;
  results.push({ label, ok, detail });
  if (!ok) failed++;
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${label}${detail ? '  — ' + detail : ''}`);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function freePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.once('error', reject);
    srv.listen(0, '127.0.0.1', () => {
      const port = srv.address().port;
      srv.close(() => resolve(port));
    });
  });
}

async function waitFor(fn, { timeout = 10000, interval = 100, label = 'condition' } = {}) {
  const t0 = Date.now();
  let last;
  while (Date.now() - t0 < timeout) {
    try {
      last = await fn();
      if (last) return last;
    } catch (err) {
      last = err;
    }
    await sleep(interval);
  }
  throw new Error(`timeout waiting for ${label} (last=${last instanceof Error ? last.message : JSON.stringify(last)})`);
}

// ---------------------------------------------------------------------------
// Minimal CDP client over the built-in WebSocket (Node >= 22).
// ---------------------------------------------------------------------------
class Cdp {
  constructor(ws) {
    this.ws = ws;
    this.nextId = 1;
    this.pending = new Map();
    this.handlers = new Map();
    ws.addEventListener('message', (ev) => this._onMessage(ev.data));
    ws.addEventListener('close', () => {
      for (const p of this.pending.values()) p.reject(new Error('CDP socket closed'));
      this.pending.clear();
    });
  }

  static async connect(url) {
    const ws = new WebSocket(url);
    await new Promise((resolve, reject) => {
      ws.addEventListener('open', resolve, { once: true });
      ws.addEventListener('error', () => reject(new Error('CDP connect failed: ' + url)), { once: true });
    });
    return new Cdp(ws);
  }

  on(method, fn) {
    if (!this.handlers.has(method)) this.handlers.set(method, []);
    this.handlers.get(method).push(fn);
  }

  send(method, params = {}, sessionId) {
    const id = this.nextId++;
    const msg = { id, method, params };
    if (sessionId) msg.sessionId = sessionId;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject, method });
      this.ws.send(JSON.stringify(msg));
    });
  }

  _onMessage(raw) {
    let msg;
    try {
      msg = JSON.parse(raw);
    } catch {
      return;
    }
    if (msg.id) {
      const p = this.pending.get(msg.id);
      if (!p) return;
      this.pending.delete(msg.id);
      if (msg.error) p.reject(new Error(`${p.method}: ${msg.error.message}`));
      else p.resolve(msg.result);
      return;
    }
    const list = this.handlers.get(msg.method);
    if (list) for (const fn of list) fn(msg.params, msg.sessionId);
  }
}

class Page {
  constructor(cdp, sessionId) {
    this.cdp = cdp;
    this.sessionId = sessionId;
  }
  send(method, params) {
    return this.cdp.send(method, params, this.sessionId);
  }
  async eval(expression, { awaitPromise = true } = {}) {
    const r = await this.send('Runtime.evaluate', {
      expression,
      awaitPromise,
      returnByValue: true,
      userGesture: true,
    });
    if (r.exceptionDetails) {
      const d = r.exceptionDetails;
      throw new Error('page eval failed: ' + (d.exception?.description || d.text || 'unknown'));
    }
    return r.result?.value;
  }
  async rect(selector) {
    const json = await this.eval(
      `(() => { const el = document.querySelector(${JSON.stringify(selector)}); if (!el) return 'null'; const r = el.getBoundingClientRect(); return JSON.stringify({ x: r.left, y: r.top, w: r.width, h: r.height }); })()`,
    );
    if (json === 'null') throw new Error('element not found: ' + selector);
    return JSON.parse(json);
  }
  async mouse(type, x, y, { button = 'left', clickCount = 1, buttons, deltaY, deltaX } = {}) {
    const params = { type, x, y, button, clickCount };
    if (buttons !== undefined) params.buttons = buttons;
    if (deltaY !== undefined) params.deltaY = deltaY;
    if (deltaX !== undefined) params.deltaX = deltaX;
    await this.send('Input.dispatchMouseEvent', params);
  }
  async key(type, key, code, { text, modifiers = 0, vk } = {}) {
    const params = { type, key, code, modifiers, windowsVirtualKeyCode: vk ?? 0, nativeVirtualKeyCode: vk ?? 0 };
    if (text !== undefined) params.text = text;
    await this.send('Input.dispatchKeyEvent', params);
  }
  async screenshot(file) {
    const r = await this.send('Page.captureScreenshot', { format: 'png' });
    const buf = Buffer.from(r.data, 'base64');
    mkdirSync(path.dirname(file), { recursive: true });
    writeFileSync(file, buf);
    return buf.length;
  }
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------
async function main() {
  const exe = CHROME_CANDIDATES.find((p) => existsSync(p));
  if (!exe) throw new Error('no Chrome/Edge found; set CHROME_PATH');

  const relay = await startMockRelay({ port: 0, quiet: true, serveStatic: true });
  const origin = relay.url.replace(/\/$/, '');
  console.log(`relay: ${origin}`);

  const tmp = mkdtempSync(path.join(os.tmpdir(), 'rd-ios-smoke-'));
  const debugPort = await freePort();
  const chrome = spawn(
    exe,
    [
      '--headless=new',
      '--disable-gpu',
      '--no-first-run',
      '--no-default-browser-check',
      '--disable-extensions',
      '--disable-background-networking',
      '--disable-component-update',
      '--disable-sync',
      '--mute-audio',
      '--hide-scrollbars',
      `--remote-debugging-port=${debugPort}`,
      '--remote-allow-origins=*',
      `--user-data-dir=${tmp}`,
      '--window-size=430,932',
      'about:blank',
    ],
    { stdio: ['ignore', 'ignore', 'ignore'] },
  );

  // Chrome on Windows may hand off to a child process and exit(0), and the
  // "DevTools listening on" line is not always emitted when stdio is piped.
  // Poll the HTTP endpoint instead.
  let browserWsUrl = null;
  const discover = async () => {
    try {
      const res = await fetch(`http://127.0.0.1:${debugPort}/json/version`);
      if (res.ok) {
        const info = await res.json();
        if (info.webSocketDebuggerUrl) browserWsUrl = info.webSocketDebuggerUrl;
      }
    } catch {
      /* not up yet */
    }
    return browserWsUrl;
  };

  let cdp = null;
  let host = null;
  try {
    await waitFor(discover, { timeout: 20000, interval: 200, label: 'Chrome DevTools endpoint' });
    cdp = await Cdp.connect(browserWsUrl);
    const { targetId } = await cdp.send('Target.createTarget', { url: 'about:blank' });
    const { sessionId } = await cdp.send('Target.attachToTarget', { targetId, flatten: true });
    const page = new Page(cdp, sessionId);

    const pageErrors = [];
    cdp.on('Runtime.exceptionThrown', (p, sid) => {
      if (sid !== sessionId) return;
      const d = p.exceptionDetails;
      pageErrors.push('exception: ' + (d.exception?.description || d.text));
    });
    cdp.on('Runtime.consoleAPICalled', (p, sid) => {
      if (sid !== sessionId) return;
      if (p.type === 'error') pageErrors.push('console.error: ' + p.args.map((a) => a.value ?? a.description ?? '').join(' '));
    });
    cdp.on('Log.entryAdded', (p, sid) => {
      if (sid !== sessionId) return;
      if (p.entry.level === 'error') pageErrors.push(`log: ${p.entry.text} (${p.entry.url || ''})`);
    });

    await page.send('Page.enable');
    await page.send('Runtime.enable');
    await page.send('Log.enable');
    // Phone-sized viewport (desktop Chrome layout engine, not iOS Safari).
    await page.send('Emulation.setDeviceMetricsOverride', {
      width: 390,
      height: 844,
      deviceScaleFactor: 2,
      mobile: false,
    });

    // ---------------------------------------------------------------- local
    await page.send('Page.navigate', { url: `${origin}/index.html?source=local` });
    try {
      await waitFor(() => page.eval(`document.readyState === 'complete' && !!(document.body && document.body.dataset.ready === 'true' && window.__spike)`), {
        timeout: 15000,
        label: 'spike ready (local)',
      });
    } catch (err) {
      const state = await page.eval(`JSON.stringify({ rs: document.readyState, url: location.href, ready: document.body && document.body.dataset.ready, hasSpike: !!window.__spike, title: document.title })`);
      console.log('page state:', state);
      console.log('page errors:', pageErrors);
      throw err;
    }

    const stats0 = await waitFor(
      async () => {
        const s = await page.eval('JSON.stringify(window.__spike.renderer.getStats())');
        const o = JSON.parse(s);
        return o.decoded >= 3 ? o : null;
      },
      { timeout: 15000, label: 'local frames decoded' },
    );
    check('local: mock host frames decode (>=3)', stats0.decoded >= 3, `decoded=${stats0.decoded}`);
    check('local: frame size 960x600', stats0.frameWidth === 960 && stats0.frameHeight === 600, `${stats0.frameWidth}x${stats0.frameHeight}`);
    check('local: zero decode errors', stats0.errors === 0, `errors=${stats0.errors}`);
    check('local: createImageBitmap path used', stats0.useBitmap === true, `useBitmap=${stats0.useBitmap}`);

    const hud = await page.eval(`document.getElementById('hud').textContent`);
    check('local: HUD shows fps + resolution', /fps/.test(hud) && /960×600/.test(hud), hud);

    const pixel = JSON.parse(
      await page.eval(`(() => {
        const c = document.getElementById('screen');
        const t = document.createElement('canvas');
        t.width = 48; t.height = 48;
        const x = t.getContext('2d');
        x.drawImage(c, 0, 0, 48, 48);
        const d = x.getImageData(24, 24, 1, 1).data;
        return JSON.stringify([d[0], d[1], d[2], d[3]]);
      })()`),
    );
    check('local: canvas is painted (centre pixel is not background)', !(pixel[0] === 5 && pixel[1] === 7 && pixel[2] === 12), `rgba=${pixel.join(',')}`);

    // Action recorder on the mock host.
    const recInstalled = await page.eval(`(() => {
      const h = window.__spike.getMockHost();
      if (!h) return false;
      window.__rec = [];
      const orig = h.handleAction.bind(h);
      h.handleAction = (a) => { window.__rec.push(a); orig(a); };
      return true;
    })()`);
    check('local: action recorder installed', recInstalled === true);
    const rec = async () => JSON.parse(await page.eval('JSON.stringify(window.__rec)'));
    const clearRec = () => page.eval('window.__rec.length = 0');

    const canvasRect = await page.rect('#screen');
    const cx = canvasRect.x + canvasRect.w / 2;
    const cy = canvasRect.y + canvasRect.h / 2;

    // --- tap ---------------------------------------------------------------
    await clearRec();
    await page.mouse('mousePressed', cx, cy, { buttons: 1 });
    await sleep(40);
    await page.mouse('mouseReleased', cx, cy, { buttons: 0 });
    await sleep(400);
    let actions = await rec();
    let clicks = actions.filter((a) => a.type === 'click');
    check(
      'tap -> click with normalized coords near centre',
      clicks.length >= 1 && Math.abs(clicks[clicks.length - 1].x - 0.5) < 0.03 && Math.abs(clicks[clicks.length - 1].y - 0.5) < 0.03,
      JSON.stringify(clicks[clicks.length - 1] || null),
    );

    // --- double tap --------------------------------------------------------
    await clearRec();
    await page.mouse('mousePressed', cx - 40, cy - 30, { buttons: 1 });
    await page.mouse('mouseReleased', cx - 40, cy - 30, { buttons: 0 });
    await sleep(90);
    await page.mouse('mousePressed', cx - 40, cy - 30, { buttons: 1 });
    await page.mouse('mouseReleased', cx - 40, cy - 30, { buttons: 0 });
    await sleep(450);
    actions = await rec();
    check(
      'double tap -> click count=2',
      actions.some((a) => a.type === 'click' && a.count === 2),
      JSON.stringify(actions.filter((a) => a.type === 'click')),
    );

    // --- drag --------------------------------------------------------------
    await sleep(400);
    await clearRec();
    await page.mouse('mousePressed', cx - 60, cy, { buttons: 1 });
    for (let i = 1; i <= 6; i++) {
      await page.mouse('mouseMoved', cx - 60 + i * 14, cy + i * 3, { buttons: 1 });
      await sleep(16);
    }
    await page.mouse('mouseReleased', cx + 24, cy + 18, { buttons: 0 });
    await sleep(250);
    actions = await rec();
    check(
      'drag -> pointer.down + moves + pointer.up',
      actions.some((a) => a.type === 'pointer' && a.action === 'down') &&
        actions.some((a) => a.type === 'pointer' && a.action === 'move') &&
        actions.some((a) => a.type === 'pointer' && a.action === 'up'),
      `kinds=${actions.map((a) => a.type + (a.action ? ':' + a.action : '')).join(',')}`,
    );

    // --- right click -------------------------------------------------------
    await clearRec();
    await page.mouse('mousePressed', cx, cy, { button: 'right', buttons: 2 });
    await page.mouse('mouseReleased', cx, cy, { button: 'right', buttons: 0 });
    await sleep(150);
    actions = await rec();
    check(
      'right click -> click button=right',
      actions.some((a) => a.type === 'click' && a.button === 'right'),
      JSON.stringify(actions),
    );

    // --- two-finger touch scroll (synthetic PointerEvents) -----------------
    await clearRec();
    await page.eval(`(() => {
      const c = document.getElementById('screen');
      const r = c.getBoundingClientRect();
      const x0 = r.left + r.width / 2, y0 = r.top + r.height / 2;
      const ev = (type, id, x, y, primary) => c.dispatchEvent(new PointerEvent(type, {
        bubbles: true, cancelable: true, pointerId: id, pointerType: 'touch', isPrimary: primary,
        clientX: x, clientY: y, button: 0, buttons: type === 'pointerup' || type === 'pointercancel' ? 0 : 1,
      }));
      ev('pointerdown', 101, x0, y0, true);
      ev('pointerdown', 102, x0 + 26, y0 + 12, false);
      for (let i = 1; i <= 6; i++) {
        ev('pointermove', 101, x0, y0 - i * 14, true);
        ev('pointermove', 102, x0 + 26, y0 + 12 - i * 14, false);
      }
      ev('pointerup', 101, x0, y0 - 84, true);
      ev('pointerup', 102, x0 + 26, y0 + 12 - 84, false);
      return true;
    })()`);
    await sleep(200);
    actions = await rec();
    const twoFingerScroll = actions.find((a) => a.type === 'scroll');
    check(
      'two-finger slide -> scroll with positive dy (finger up = content down)',
      !!twoFingerScroll && twoFingerScroll.dy > 0 && !actions.some((a) => a.type === 'click'),
      JSON.stringify(twoFingerScroll || null) + ' clicks=' + actions.filter((a) => a.type === 'click').length,
    );

    // --- wheel -------------------------------------------------------------
    await clearRec();
    await page.mouse('mouseWheel', cx, cy, { deltaY: 120, deltaX: 0 });
    await sleep(150);
    actions = await rec();
    check(
      'wheel -> scroll with positive dy',
      actions.some((a) => a.type === 'scroll' && a.dy > 0),
      JSON.stringify(actions),
    );

    // --- keyboard: printable -> text --------------------------------------
    await clearRec();
    await page.key('keyDown', 'a', 'KeyA', { text: 'a', vk: 65 });
    await page.key('keyUp', 'a', 'KeyA', { vk: 65 });
    await sleep(120);
    actions = await rec();
    check(
      'printable key -> text action (not key)',
      actions.some((a) => a.type === 'text' && a.text === 'a') && !actions.some((a) => a.type === 'key'),
      JSON.stringify(actions),
    );

    // --- keyboard: Tab -> key ---------------------------------------------
    await clearRec();
    await page.key('keyDown', 'Tab', 'Tab', { vk: 9 });
    await page.key('keyUp', 'Tab', 'Tab', { vk: 9 });
    await sleep(120);
    actions = await rec();
    check(
      'Tab -> key down + up',
      actions.filter((a) => a.type === 'key' && a.key === 'Tab').length >= 1,
      JSON.stringify(actions),
    );

    // --- sticky Ctrl + Tab -------------------------------------------------
    await page.eval(`document.querySelector('[data-mod="ctrl"]').click()`);
    const ctrlPressed = await page.eval(`document.querySelector('[data-mod="ctrl"]').getAttribute('aria-pressed')`);
    await clearRec();
    await page.key('keyDown', 'Tab', 'Tab', { vk: 9 });
    await page.key('keyUp', 'Tab', 'Tab', { vk: 9 });
    await sleep(120);
    actions = await rec();
    const ctrlTabDown = actions.find((a) => a.type === 'key' && a.action === 'down');
    const ctrlTabUp = actions.find((a) => a.type === 'key' && a.action === 'up');
    check(
      'sticky Ctrl + Tab -> "Ctrl+Tab" down + up, both modifiers.ctrl',
      ctrlPressed === 'true' &&
        !!ctrlTabDown && ctrlTabDown.key === 'Ctrl+Tab' && ctrlTabDown.modifiers.ctrl === true &&
        !!ctrlTabUp && ctrlTabUp.key === 'Ctrl+Tab' && ctrlTabUp.modifiers.ctrl === true,
      JSON.stringify(actions),
    );
    const ctrlCleared = await page.eval(`document.querySelector('[data-mod="ctrl"]').getAttribute('aria-pressed')`);
    check('sticky modifier clears after one key', ctrlCleared === 'false', `aria-pressed=${ctrlCleared}`);

    // --- text bar (soft keyboard / IME path) -------------------------------
    await page.eval(`document.getElementById('btnKeyboard').click()`);
    await sleep(120);
    const barVisible = await page.eval(`!document.getElementById('textBar').hidden`);
    check('text bar opens', barVisible === true);
    await clearRec();
    await page.eval(`(() => { const i = document.getElementById('textInput'); i.value = '你好a'; i.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`);
    await sleep(80);
    await page.eval(`(() => { const i = document.getElementById('textInput'); i.value = ''; i.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`);
    await sleep(120);
    actions = await rec();
    check(
      'text bar diff -> text("你好a") then 3x Backspace (one per code point)',
      actions.some((a) => a.type === 'text' && a.text === '你好a') && actions.filter((a) => a.type === 'key' && a.key === 'Backspace').length === 3,
      JSON.stringify(actions.map((a) => (a.type === 'text' ? 'text:' + a.text : a.type + ':' + a.key))),
    );
    // Surrogate pair: 😀 is 2 UTF-16 units but 1 code point -> one Backspace.
    await clearRec();
    await page.eval(`(() => { const i = document.getElementById('textInput'); i.value = '😀'; i.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`);
    await sleep(80);
    await page.eval(`(() => { const i = document.getElementById('textInput'); i.value = ''; i.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`);
    await sleep(120);
    actions = await rec();
    check(
      'text bar diff -> emoji 😀 then 1x Backspace (code points, not UTF-16 units)',
      actions.some((a) => a.type === 'text' && a.text === '😀') && actions.filter((a) => a.type === 'key' && a.key === 'Backspace').length === 1,
      JSON.stringify(actions.map((a) => (a.type === 'text' ? 'text:' + a.text : a.type + ':' + a.key))),
    );
    await page.eval(`document.getElementById('btnTextDone').click()`);
    await sleep(80);
    check('text bar closes', (await page.eval(`document.getElementById('textBar').hidden`)) === true);

    // --- sheet + capability table -----------------------------------------
    await page.eval(`document.getElementById('btnSheet').click()`);
    await sleep(350);
    const sheetOpen = await page.eval(`document.getElementById('sheet').classList.contains('open')`);
    const capRows = await page.eval(`document.querySelectorAll('#capTable tr').length`);
    const statRows = await page.eval(`document.querySelectorAll('#statTable tr').length`);
    check('sheet opens', sheetOpen === true);
    check('capability table rendered (>=8 rows)', capRows >= 8, `rows=${capRows}`);
    check('stats table rendered (>=10 rows)', statRows >= 10, `rows=${statRows}`);
    const capText = await page.eval(`document.getElementById('capTable').textContent`);
    check('capability table mentions pointer/touch + safe-area', /触摸|指针/.test(capText) && /安全区|safe-area/i.test(capText), capText.slice(0, 120) + '…');
    await page.screenshot(path.join(shotDir, 'smoke-local-sheet.png'));
    await page.eval(`document.getElementById('btnSheetClose').click()`);
    await sleep(300);
    check('sheet closes', (await page.eval(`document.getElementById('sheet').classList.contains('open')`)) === false);

    // --- screenshot local --------------------------------------------------
    await sleep(250);
    const shotLocal = await page.screenshot(path.join(shotDir, 'smoke-local.png'));
    check('screenshot smoke-local.png written', shotLocal > 5000, `${shotLocal} bytes`);

    // --- TV mode -----------------------------------------------------------
    await page.eval(`document.querySelector('[data-mode="tv"]').click()`);
    await sleep(150);
    const tvState = await page.eval(`JSON.stringify({ mode: document.body.dataset.mode, dpad: getComputedStyle(document.getElementById('dpad')).display, mouseRow: getComputedStyle(document.querySelector('.mouse-row')).display })`);
    const tv = JSON.parse(tvState);
    check('TV mode: dpad visible, mouse row hidden', tv.mode === 'tv' && tv.dpad !== 'none' && tv.mouseRow === 'none', tvState);
    await clearRec();
    await page.key('keyDown', 'ArrowUp', 'ArrowUp', { vk: 38 });
    await page.key('keyUp', 'ArrowUp', 'ArrowUp', { vk: 38 });
    await sleep(120);
    actions = await rec();
    check(
      'TV mode: ArrowUp -> DpadUp down + up',
      actions.some((a) => a.type === 'key' && a.key === 'DpadUp' && a.action === 'down') && actions.some((a) => a.type === 'key' && a.key === 'DpadUp' && a.action === 'up'),
      JSON.stringify(actions),
    );
    await clearRec();
    const okRect = await page.rect('[data-key="DpadCenter"]');
    await page.mouse('mousePressed', okRect.x + okRect.w / 2, okRect.y + okRect.h / 2, { buttons: 1 });
    await sleep(60);
    await page.mouse('mouseReleased', okRect.x + okRect.w / 2, okRect.y + okRect.h / 2, { buttons: 0 });
    await sleep(150);
    actions = await rec();
    check(
      'TV mode: OK pad button -> DpadCenter down + up',
      actions.some((a) => a.type === 'key' && a.key === 'DpadCenter' && a.action === 'down') && actions.some((a) => a.type === 'key' && a.key === 'DpadCenter' && a.action === 'up'),
      JSON.stringify(actions),
    );
    await page.screenshot(path.join(shotDir, 'smoke-tv.png'));
    await page.eval(`document.querySelector('[data-mode="touch"]').click()`);
    await sleep(150);

    // --- SW status ---------------------------------------------------------
    const swStatus = await waitFor(
      async () => {
        const t = await page.eval(`document.getElementById('swStatus').textContent`);
        return t && !t.includes('检测中') ? t : null;
      },
      { timeout: 8000, label: 'service worker status' },
    );
    check('service worker registered on localhost', swStatus.includes('已注册'), swStatus);

    // --- grab a real JPEG from the page for the remote-host test ----------
    const jpegB64 = await page.eval(`(async () => {
      const c = document.createElement('canvas');
      c.width = 320; c.height = 200;
      const x = c.getContext('2d');
      const g = x.createLinearGradient(0, 0, 320, 200);
      g.addColorStop(0, '#1b4f8a'); g.addColorStop(1, '#c05a2a');
      x.fillStyle = g; x.fillRect(0, 0, 320, 200);
      x.fillStyle = '#fff'; x.font = 'bold 28px sans-serif'; x.fillText('REMOTE 320x200', 28, 110);
      const blob = await new Promise((res) => c.toBlob(res, 'image/jpeg', 0.7));
      const buf = new Uint8Array(await blob.arrayBuffer());
      let s = ''; for (let i = 0; i < buf.length; i++) s += String.fromCharCode(buf[i]);
      return btoa(s);
    })()`);
    const jpeg = Buffer.from(jpegB64, 'base64');
    check('generated a real JPEG for the remote test', jpeg.length > 500 && jpeg[0] === 0xff && jpeg[1] === 0xd8 && jpeg[jpeg.length - 2] === 0xff && jpeg[jpeg.length - 1] === 0xd9, `${jpeg.length} bytes`);

    // --------------------------------------------------------------- remote
    const ROOM = '654321';
    host = new WebSocket(relay.wsUrl(ROOM, 'host'));
    const hostMsgs = [];
    await new Promise((resolve, reject) => {
      host.addEventListener('open', resolve, { once: true });
      host.addEventListener('error', () => reject(new Error('host ws failed')), { once: true });
    });
    host.addEventListener('message', (ev) => {
      if (typeof ev.data === 'string') hostMsgs.push(ev.data);
    });

    await page.send('Page.navigate', {
      url: `${origin}/index.html?source=remote&room=${ROOM}&origin=${encodeURIComponent(origin)}`,
    });
    await waitFor(() => page.eval(`document.readyState === 'complete' && document.body && document.body.dataset.ready === 'true' && document.body.dataset.source === 'remote'`), {
      timeout: 15000,
      label: 'spike ready (remote)',
    });
    await waitFor(() => page.eval(`document.body.dataset.conn === 'online' && window.__spike.state.connected === true`), {
      timeout: 10000,
      label: 'controller ws online',
    });
    check('remote: controller connected to mock-relay', true);

    // spike-0 relay semantics: `hello` is controller<->relay; the relay answers
    // with `welcome` (hostOnline) and does not forward hello to the host.
    await waitFor(
      () => page.eval(`document.getElementById('logList').textContent.includes('welcome: hostOnline=true')`),
      { timeout: 5000, label: 'controller got welcome' },
    ).catch(() => null);
    const welcomeLogged = await page.eval(`document.getElementById('logList').textContent.includes('welcome: hostOnline=true')`);
    check('remote: controller hello answered with welcome (hostOnline=true)', welcomeLogged === true);

    // Host pushes v1.1 RD-framed JPEGs (24-byte header, jpeg_bytes u32 BE).
    const sendRdFrame = (seq) => {
      const header = Buffer.alloc(24);
      header[0] = 0x52;
      header[1] = 0x44;
      header[2] = 1;
      header[3] = 1;
      header.writeUInt32BE(seq, 4);
      header.writeBigUInt64BE(BigInt(Date.now()), 8);
      header.writeUInt16BE(320, 16);
      header.writeUInt16BE(200, 18);
      header.writeUInt32BE(jpeg.length, 20);
      host.send(Buffer.concat([header, jpeg]));
    };
    for (let i = 1; i <= 6; i++) {
      sendRdFrame(i);
      await sleep(110);
    }
    const remoteStats = await waitFor(
      async () => {
        const s = JSON.parse(await page.eval('JSON.stringify(window.__spike.renderer.getStats())'));
        return s.decoded >= 2 && s.frameWidth === 320 ? s : null;
      },
      { timeout: 10000, label: 'remote frames decoded' },
    );
    check('remote: RD v1.1 frames decoded to 320x200', remoteStats.frameWidth === 320 && remoteStats.frameHeight === 200 && remoteStats.errors === 0, `decoded=${remoteStats.decoded} errors=${remoteStats.errors}`);
    check('remote: hostOnline status reflected', (await page.eval('window.__spike.state.hostOnline')) === true);

    // Controller input reaches the host through the relay. The app maps pointer
    // coords against the letterboxed CONTENT rect (object-fit: contain), so the
    // click must be placed relative to that content rect, not the canvas box.
    const hostInputs = () => hostMsgs.map((m) => { try { return JSON.parse(m); } catch { return null; } }).filter((m) => m && m.type === 'input');
    const canvasRect2 = await page.rect('#screen');
    const k = Math.min(canvasRect2.w / 320, canvasRect2.h / 200);
    const dispW = 320 * k;
    const dispH = 200 * k;
    const offX = (canvasRect2.w - dispW) / 2;
    const offY = (canvasRect2.h - dispH) / 2;
    const clickX = canvasRect2.x + offX + dispW * 0.3;
    const clickY = canvasRect2.y + offY + dispH * 0.4;
    await page.mouse('mousePressed', clickX, clickY, { buttons: 1 });
    await sleep(40);
    await page.mouse('mouseReleased', clickX, clickY, { buttons: 0 });
    await waitFor(() => hostInputs().length >= 1, { timeout: 5000, label: 'host received controller input' });
    const forwarded = hostInputs()[0];
    check(
      'remote: click forwarded to host as {type:input, action:{type:click, x≈0.3, y≈0.4}}',
      forwarded && forwarded.action && forwarded.action.type === 'click' && Math.abs(forwarded.action.x - 0.3) < 0.03 && Math.abs(forwarded.action.y - 0.4) < 0.03,
      JSON.stringify(forwarded) + ` canvas=${JSON.stringify(canvasRect2)}`,
    );

    await page.screenshot(path.join(shotDir, 'smoke-remote.png'));

    // --- console cleanliness ----------------------------------------------
    const realErrors = pageErrors.filter((e) => !/favicon/i.test(e));
    check('no console errors / exceptions / CSP violations', realErrors.length === 0, realErrors.slice(0, 3).join(' | '));

    // ------------------------------------------------------------- summary
    const total = results.length;
    const passed = results.filter((r) => r.ok).length;
    console.log(`\n${passed}/${total} checks passed`);
    if (failed > 0) process.exitCode = 1;
  } finally {
    try {
      host?.close();
    } catch {
      /* ignore */
    }
    try {
      await cdp?.send('Browser.close');
    } catch {
      /* ignore */
    }
    try {
      chrome.kill();
    } catch {
      /* ignore */
    }
    await relay.close().catch(() => {});
    await sleep(200);
    try {
      rmSync(tmp, { recursive: true, force: true });
    } catch {
      /* ignore */
    }
  }
}

main().catch((err) => {
  console.error('SMOKE ERROR:', err && err.stack ? err.stack : err);
  process.exitCode = 1;
});
