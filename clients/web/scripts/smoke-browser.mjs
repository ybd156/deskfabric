// Desktop-browser smoke test for clients/web against the REAL relay.
//
// NOT a substitute for iOS Safari / WKWebView testing (none possible on this
// Windows host). What it proves here:
//   - relay serves the PWA with its CSP header; the page boots with zero
//     console errors / CSP violations
//   - pairing through the real UI (#pairCode → claim) stores the controller
//     credential and lists the paired host
//   - connecting opens a real session (session.request → host accept →
//     session.opened), the host streams v1.1 frames and the canvas paints
//   - touch tap, TV d-pad key, text bar and root/nonroot mode request reach
//     the host as protocol `input` / `mode.set` messages; mode.state updates UI
//   - ending the session returns to the host list; a reload keeps the token
//
// Usage:  node clients/web/scripts/smoke-browser.mjs
// Needs:  relay/target/debug/relay.exe (or RELAY_CMD), a local Chrome/Edge
//         (CHROME_PATH overrides discovery), Node >= 22.
// Optional: --keep-open leaves the relay + browser running for manual poking.

import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { startRelay } from '../../../tests/e2e/lib/relay.mjs';
import { Api, registerAccount, registerHost, connectHost, DEFAULT_CAPS, DEFAULT_STREAM, capsWith, sleep } from '../../../tests/e2e/lib/api.mjs';
import { buildFrame } from '../../../tests/e2e/lib/frames.mjs';
import { jsonType } from '../../../tests/e2e/lib/wsraw.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, '..');
const shotDir = path.join(root, 'screenshots');
const fixtureJpeg = readFileSync(path.join(here, 'fixtures', 'smoke.jpg'));
const keepOpen = process.argv.includes('--keep-open');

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
// Minimal CDP client (Node >= 22 built-in WebSocket)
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
  async eval(expression) {
    const r = await this.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true, userGesture: true });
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
  async click(selector) {
    await this.eval(`(() => { const el = document.querySelector(${JSON.stringify(selector)}); if (!el) throw new Error('missing ' + ${JSON.stringify(selector)}); el.click(); return true; })()`);
  }
  async setInput(selector, value) {
    await this.eval(
      `(() => { const el = document.querySelector(${JSON.stringify(selector)}); el.focus(); el.value = ${JSON.stringify(value)}; el.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`,
    );
  }
  async mouse(type, x, y, { button = 'left', clickCount = 1, buttons } = {}) {
    const params = { type, x, y, button, clickCount };
    if (buttons !== undefined) params.buttons = buttons;
    await this.send('Input.dispatchMouseEvent', params);
  }
  async screenshot(file) {
    const r = await this.send('Page.captureScreenshot', { format: 'png' });
    mkdirSync(path.dirname(file), { recursive: true });
    const buf = Buffer.from(r.data, 'base64');
    writeFileSync(file, buf);
    return buf.length;
  }
}

// ---------------------------------------------------------------------------
// Host simulator (Node side, speaks protocol v1 over RawWS)
// ---------------------------------------------------------------------------
class SimHost {
  constructor(ws, host, api) {
    this.ws = ws;
    this.host = host;
    this.api = api;
    this.sessionId = null;
    this.streaming = false;
    this.seq = 0;
    this.timer = null;
    this.actions = [];
    this.modeRequests = [];
    this.streamRequests = [];
    this.inputById = new Map();
  }

  async waitInvite(timeoutMs = 8000) {
    const { json } = await this.ws.waitJson('session.invite', { timeoutMs });
    this.sessionId = json.session_id;
    return json;
  }

  acceptInvite({ capabilities = DEFAULT_CAPS, stream = DEFAULT_STREAM } = {}) {
    this.ws.sendJson({ type: 'session.accept', session_id: this.sessionId, payload: { capabilities, stream } });
  }

  async waitOpened(timeoutMs = 5000) {
    const { json } = await this.ws.waitJson('session.opened', { timeoutMs });
    return json;
  }

  startFrames({ fps = 12, width = 320, height = 180 } = {}) {
    this.stopFrames();
    const interval = Math.round(1000 / fps);
    const tick = () => {
      if (!this.streaming || !this.sessionId) return;
      this.seq += 1;
      const frame = buildFrame({ seq: this.seq, ts: Date.now(), width, height, jpeg: fixtureJpeg, flags: 1 });
      try {
        this.ws.sendBinary(frame);
      } catch {
        /* socket closed */
      }
    };
    this.streaming = true;
    this.timer = setInterval(tick, interval);
    tick();
  }

  stopFrames() {
    this.streaming = false;
    if (this.timer) clearInterval(this.timer);
    this.timer = null;
  }

  async waitInput(where, { timeoutMs = 6000, label = 'input' } = {}) {
    const { json } = await this.ws.waitJson('input', {
      timeoutMs,
      label,
      where: (j) => {
        const a = j.payload && j.payload.action;
        return !!a && where(a, j);
      },
    });
    this.actions.push(json.payload.action);
    return json;
  }

  async waitModeSet(timeoutMs = 6000) {
    const { json } = await this.ws.waitJson('mode.set', { timeoutMs, label: 'mode.set' });
    this.modeRequests.push(json.payload);
    return json;
  }

  async waitStreamConfigure(timeoutMs = 6000) {
    const { json } = await this.ws.waitJson('stream.configure', { timeoutMs, label: 'stream.configure' });
    this.streamRequests.push(json.payload);
    return json;
  }

  /** Wait until the responder has recorded at least `n` stream.configure payloads (race-free). */
  async waitConfigureCount(n, timeoutMs = 6000) {
    const t0 = Date.now();
    while (Date.now() - t0 < timeoutMs) {
      if (this.streamRequests.length >= n) return this.streamRequests[n - 1];
      await sleep(40);
    }
    throw new Error(`timeout waiting for stream.configure #${n}; got ${JSON.stringify(this.streamRequests)}`);
  }

  sendModeState(payload) {
    this.ws.sendJson({ type: 'mode.state', session_id: this.sessionId, payload });
  }

  sendStreamState(payload) {
    this.ws.sendJson({ type: 'stream.state', session_id: this.sessionId, payload });
  }

  closeSession(reason = 'user_closed') {
    this.stopFrames();
    this.ws.sendJson({ type: 'session.close', session_id: this.sessionId, payload: { reason } });
  }
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------
async function main() {
  const exe = CHROME_CANDIDATES.find((p) => existsSync(p));
  if (!exe) throw new Error('no Chrome/Edge found; set CHROME_PATH');

  // Account mode is the relay default (PROTOCOL §4.7); the smoke drives the real register/login UI.
  const relay = await startRelay({ env: { RELAY_REQUIRE_ACCOUNT: '1' } });
  const origin = relay.base;
  console.log(`relay: ${origin}`);

  const api = new Api(origin);
  const smokeUser = { username: 'smokeuser', password: 'smoke-password-1' };
  const acct = await registerAccount(api, smokeUser);
  const host = await registerHost(api, { name: 'Smoke-PC', platform: 'windows', accountToken: acct.token });
  const hostWs = await connectHost(origin, host);
  const sim = new SimHost(hostWs, host, api);

  // Host-side background responder for mode/stream/session traffic.
  const responder = (async () => {
    for (;;) {
      try {
        const m = await hostWs.waitFor(
          (x) => x.kind === 'text' && ['mode.set', 'mode.get', 'stream.configure', 'session.close', 'session.closed'].includes(jsonType(x)),
          { timeoutMs: 60000, label: 'host control' },
        );
        const j = JSON.parse(m.data.toString('utf8'));
        if (j.type === 'mode.set') {
          sim.modeRequests.push(j.payload);
          const requested = j.payload && j.payload.mode;
          const active = requested === 'auto' ? 'nonroot' : requested;
          sim.sendModeState({ requested, active, root_available: true, fallback_reason: null, remote_switch_allowed: true });
        } else if (j.type === 'mode.get') {
          sim.sendModeState({ requested: 'nonroot', active: 'nonroot', root_available: true, fallback_reason: null, remote_switch_allowed: true });
        } else if (j.type === 'stream.configure') {
          sim.streamRequests.push(j.payload);
          const p = j.payload || {};
          // v1.5: echo the applied spec + actual bitrate so the HUD can show it.
          sim.sendStreamState({
            preset: p.preset || 'balanced',
            fps: typeof p.fps === 'number' ? p.fps : 60,
            long_edge: typeof p.long_edge === 'number' ? p.long_edge : 960,
            quality: typeof p.quality === 'number' ? p.quality : 60,
            max_bitrate_kbps: typeof p.max_bitrate_kbps === 'number' ? p.max_bitrate_kbps : 12000,
            actual_kbps: 4200,
          });
        } else if (j.type === 'session.closed') {
          sim.stopFrames();
        }
      } catch {
        break; // timeout / socket closed
      }
    }
  })();

  const tmp = mkdtempSync(path.join(os.tmpdir(), 'rd-web-smoke-'));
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

  let cdp = null;
  let page = null;
  const pageErrors = [];
  try {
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
    await waitFor(discover, { timeout: 20000, interval: 200, label: 'Chrome DevTools endpoint' });
    cdp = await Cdp.connect(browserWsUrl);
    const { targetId } = await cdp.send('Target.createTarget', { url: 'about:blank' });
    const { sessionId } = await cdp.send('Target.attachToTarget', { targetId, flatten: true });
    page = new Page(cdp, sessionId);

    cdp.on('Runtime.exceptionThrown', (p, sid) => {
      if (sid !== sessionId) return;
      const d = p.exceptionDetails;
      pageErrors.push('exception: ' + (d.exception?.description || d.text));
    });
    cdp.on('Runtime.consoleAPICalled', (p, sid) => {
      if (sid !== sessionId) return;
      if (p.type === 'error' || p.type === 'warning') {
        pageErrors.push(`${p.type}: ` + p.args.map((a) => a.value ?? a.description ?? '').join(' '));
      }
    });
    cdp.on('Log.entryAdded', (p, sid) => {
      if (sid !== sessionId) return;
      if (p.entry.level !== 'error' && p.entry.level !== 'warning') return;
      // Chrome perf hint caused by this script's own getImageData pixel probes.
      if (/willReadFrequently/.test(p.entry.text)) return;
      pageErrors.push(`log: ${p.entry.text} (${p.entry.url || ''})`);
    });

    await page.send('Page.enable');
    await page.send('Runtime.enable');
    await page.send('Log.enable');
    await page.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
    await page.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });

    // ------------------------------------------------------------ boot
    const resp = await fetch(origin + '/index.html');
    check('relay serves index.html with 200', resp.status === 200, `HTTP ${resp.status}`);
    const csp = resp.headers.get('content-security-policy') || '';
    check('relay sends CSP header (default-src self, frame-ancestors none)', /default-src 'self'/.test(csp) && /frame-ancestors 'none'/.test(csp), csp.slice(0, 90));

    await page.send('Page.navigate', { url: origin + '/index.html' });
    await waitFor(() => page.eval(`document.readyState === 'complete' && document.body && document.body.dataset.view === 'auth'`), {
      timeout: 15000,
      label: 'auth view (no account token yet)',
    });
    check('boot: account login/register view shown on first load', true);

    // ------------------------------------------------------------ account login (real UI)
    await page.click('#tabLogin');
    await page.setInput('#authUsername', smokeUser.username);
    await page.setInput('#authPassword', smokeUser.password);
    await page.click('#btnAuthSubmit');
    await waitFor(() => page.eval(`document.body.dataset.view === 'pair'`), { timeout: 15000, label: 'pairing view after account login' });
    const acctStored = JSON.parse(
      await page.eval(`JSON.stringify({ token: localStorage.getItem('rd.account.token'), user: localStorage.getItem('rd.account.username') })`),
    );
    check('account: login via UI stores account token (rdu_)', /^rdu_/.test(acctStored.token || '') && acctStored.user === smokeUser.username, `user=${acctStored.user}`);
    check('account: account token not in URL', !/rdu_/.test(await page.eval('location.href')), await page.eval('location.href'));
    check('boot: pairing view shown after account login', true);

    // ------------------------------------------------------------ pair
    const codeRes = await api.createCode(host.token);
    check('pair: host created a 6-digit pairing code', codeRes.status === 201 && /^[0-9]{6}$/.test(codeRes.json.code), codeRes.json?.code);
    await page.setInput('#pairCode', codeRes.json.code);
    await page.setInput('#ctlName', 'Smoke-iPhone');
    await page.click('#btnPair');

    await waitFor(() => page.eval(`document.body.dataset.view === 'hosts'`), { timeout: 10000, label: 'hosts view after pairing' });
    const stored = JSON.parse(await page.eval(`JSON.stringify({ token: localStorage.getItem('rd.controller.token'), id: localStorage.getItem('rd.controller.id') })`));
    check('pair: controller token stored in localStorage', /^rdt_/.test(stored.token || '') && /^ctl_/.test(stored.id || ''), `id=${stored.id}`);
    check('pair: token not in URL', !/[?&#]token|rdt_/.test(await page.eval('location.href')), await page.eval('location.href'));

    await waitFor(
      () => page.eval(`!!document.querySelector('.host-card button[data-action="connect"]')`),
      { timeout: 8000, label: 'host card listed' },
    );
    const hostCardText = await page.eval(`document.querySelector('.host-card').textContent`);
    check('hosts: paired host listed with name + online state', hostCardText.includes('Smoke-PC') && hostCardText.includes('在线'), hostCardText.trim().slice(0, 60));
    await waitFor(() => page.eval(`document.getElementById('connDot').dataset.state === 'online'`), { timeout: 8000, label: 'relay link online' });
    check('ws: controller connected + hello.ok (relay link online)', true);
    await page.screenshot(path.join(shotDir, 'smoke-hosts.png'));

    // ------------------------------------------------------------ connect
    await page.click('.host-card button[data-action="connect"]');
    const invite = await sim.waitInvite(8000);
    check('session: host received session.invite', !!invite.session_id, invite.session_id);
    await waitFor(() => page.eval(`document.getElementById('sessState') && document.getElementById('sessState').textContent.length > 0`), { timeout: 5000, label: 'requesting state' }).catch(() => {});
    // Host advertises a 120 fps capture ceiling so the fps options 30/60/120 stay enabled and 144/165 are disabled.
    sim.acceptInvite({
      capabilities: capsWith({ capture: { max_fps: 120 } }),
      stream: { ...DEFAULT_STREAM, fps: 60, quality: 60, max_bitrate_kbps: 12000, actual_kbps: 5000 },
    });
    await sim.waitOpened(5000);
    await waitFor(() => page.eval(`document.body.dataset.view === 'session' && document.getElementById('viewSession').hidden === false`), {
      timeout: 8000,
      label: 'session view',
    });
    check('session: accepted → streaming view', true);

    sim.startFrames({ fps: 12, width: 320, height: 180 });
    const painted = await waitFor(
      async () => {
        const s = await page.eval(`(() => {
          const c = document.getElementById('screen');
          if (!c || c.width < 32 || c.height < 32) return null;
          const t = document.createElement('canvas'); t.width = 32; t.height = 32;
          const x = t.getContext('2d'); x.drawImage(c, 0, 0, 32, 32);
          const d = x.getImageData(16, 16, 1, 1).data;
          const k = x.getImageData(1, 1, 1, 1).data;
          const hud = document.getElementById('hud').textContent;
          return JSON.stringify({ w: c.width, h: c.height, px: [d[0], d[1], d[2], d[3]], corner: [k[0], k[1], k[2]], hud });
        })()`);
        if (!s) return null;
        const o = JSON.parse(s);
        const lit = o.px[2] > 180 && o.px[0] < 120; // fixture's blue rectangle
        const letterboxed = !(o.corner[2] > 180); // outside the 16:9 frame stays dark
        const hudOk = /\d+(\.\d+)? fps/.test(o.hud) && /\d+(\.\d+)? (KB|B)/.test(o.hud);
        return lit && letterboxed && hudOk ? o : null;
      },
      { timeout: 12000, interval: 150, label: 'frames painted on canvas' },
    );
    check('frames: real JPEG frame painted, letterboxed (contain) on the canvas', painted.w >= 320 && painted.px[2] > 180, `${painted.w}x${painted.h} centre=${painted.px.join(',')} corner=${painted.corner.join(',')}`);
    check('frames: HUD shows numeric fps + bandwidth + rtt', /\d+(\.\d+)? fps/.test(painted.hud) && /\d+(\.\d+)? (KB|B)/.test(painted.hud), painted.hud);
    await page.screenshot(path.join(shotDir, 'smoke-session.png'));

    // ------------------------------------------------------------ input: touch tap
    const stageRect = await page.rect('#screen');
    const cx = stageRect.x + stageRect.w / 2;
    const cy = stageRect.y + stageRect.h / 2;
    await page.mouse('mousePressed', cx, cy, { button: 'left', clickCount: 1, buttons: 1 });
    await page.mouse('mouseReleased', cx, cy, { button: 'left', clickCount: 1, buttons: 0 });
    const tapMsg = await sim.waitInput((a) => a.kind === 'pointer.click' || a.kind === 'pointer.down' || a.kind === 'pointer.up', { label: 'tap' });
    const tapAction = tapMsg.payload.action;
    check('input: canvas tap reaches host (pointer action)', ['pointer.click', 'pointer.down'].includes(tapAction.kind), JSON.stringify(tapAction).slice(0, 110));
    check('input: tap coordinates normalised 0..1', tapAction.x >= 0 && tapAction.x <= 1 && tapAction.y >= 0 && tapAction.y <= 1, `x=${tapAction.x} y=${tapAction.y}`);

    // ------------------------------------------------------------ input: TV d-pad
    await page.click('#dpad button[data-key="DpadUp"]');
    const keyMsg = await sim.waitInput((a) => a.kind === 'key', { label: 'dpad key' });
    check('input: TV d-pad button sends key action', keyMsg.payload.action.code === 'DpadUp' && keyMsg.payload.action.action === 'press', JSON.stringify(keyMsg.payload.action));

    // ------------------------------------------------------------ input: text bar
    await page.click('#btnKeyboard');
    await waitFor(() => page.eval(`!document.getElementById('textBar').hidden`), { timeout: 3000, label: 'text bar open' });
    await page.setInput('#textInput', 'hi 你好');
    await page.click('#btnTextSend');
    const textMsg = await sim.waitInput((a) => a.kind === 'text', { label: 'text action' });
    check('input: text bar sends text action (CJK)', textMsg.payload.action.text === 'hi 你好', JSON.stringify(textMsg.payload.action));
    await page.click('#btnTextDone');

    // ------------------------------------------------------------ mode switch
    await page.click('#btnSheet');
    await waitFor(() => page.eval(`document.getElementById('sheet').classList.contains('open')`), { timeout: 3000, label: 'sheet open' });

    // ------------------------------------------------------------ stream params (fps / quality / bitrate)
    const fpsOpts = await page.eval(
      `(() => [...document.querySelectorAll('#streamFps option')].map((o) => o.value + ':' + (o.disabled ? '1' : '0')).join(','))()`,
    );
    check(
      'stream: fps options above host cap (120) are disabled, others enabled',
      fpsOpts.includes('60:0') && fpsOpts.includes('120:0') && fpsOpts.includes('144:1') && fpsOpts.includes('165:1'),
      fpsOpts,
    );
    const fpsNote = await page.eval(`document.getElementById('streamFpsNote').textContent`);
    check('stream: fps cap hint names the host ceiling', fpsNote.includes('120'), fpsNote.trim());
    const nBefore = sim.streamRequests.length;
    await page.eval(
      `(() => { const el = document.getElementById('streamFps'); el.value = '60'; el.dispatchEvent(new Event('change', { bubbles: true })); return el.value; })()`,
    );
    const cfg1 = await sim.waitConfigureCount(nBefore + 1);
    check(
      'stream: fps select sends complete v1.5 spec immediately',
      cfg1.preset === 'balanced' && cfg1.fps === 60 && cfg1.long_edge === 960 && cfg1.quality === 60 && cfg1.max_bitrate_kbps === 12000 &&
        Object.keys(cfg1).sort().join(',') === 'fps,long_edge,max_bitrate_kbps,preset,quality',
      JSON.stringify(cfg1),
    );
    await page.eval(
      `(() => { const el = document.getElementById('streamBitrate'); el.value = '8000'; el.dispatchEvent(new Event('change', { bubbles: true })); return el.value; })()`,
    );
    const cfg2 = await sim.waitConfigureCount(nBefore + 2);
    check(
      'stream: bitrate select keeps the fps override and still sends the full spec',
      cfg2.preset === 'balanced' && cfg2.fps === 60 && cfg2.long_edge === 960 && cfg2.quality === 60 && cfg2.max_bitrate_kbps === 8000,
      JSON.stringify(cfg2),
    );
    await page.eval(
      `(() => { const el = document.getElementById('streamQuality'); el.value = '75'; el.dispatchEvent(new Event('change', { bubbles: true })); return el.value; })()`,
    );
    const cfg3 = await sim.waitConfigureCount(nBefore + 3);
    check(
      'stream: quality select sends full spec with both earlier overrides',
      cfg3.preset === 'balanced' && cfg3.fps === 60 && cfg3.quality === 75 && cfg3.max_bitrate_kbps === 8000 && cfg3.long_edge === 960,
      JSON.stringify(cfg3),
    );
    await waitFor(
      () => page.eval(`document.getElementById('hud').textContent.includes('画质 75') && document.getElementById('hud').textContent.includes('Mbps')`),
      { timeout: 5000, label: 'HUD bitrate + quality' },
    );
    const hudStream = await page.eval(`document.getElementById('hud').textContent`);
    check('stream: HUD shows actual bitrate (Mbps) and quality', hudStream.includes('4.2 Mbps') && hudStream.includes('画质 75'), hudStream.trim());
    // back to "follow preset" so later checks are unaffected
    await sleep(600); // stay well under the relay's 5/s stream.configure rate limit
    await page.eval(
      `(() => { for (const id of ['streamFps', 'streamQuality', 'streamBitrate']) { const el = document.getElementById(id); el.value = ''; el.dispatchEvent(new Event('change', { bubbles: true })); } return true; })()`,
    );
    await sim.waitConfigureCount(nBefore + 4);

    await page.click('#backendSeg button[data-backend="root"]');
    await waitFor(() => sim.modeRequests.some((p) => p && p.mode === 'root'), { timeout: 6000, label: 'host received mode.set root' });
    check('mode: root switch request sent as mode.set', true, JSON.stringify(sim.modeRequests.at(-1)));
    await waitFor(() => page.eval(`document.getElementById('backendInfo').textContent.includes('root')`), { timeout: 5000, label: 'backendInfo updated' });
    const backendInfo = await page.eval(`document.getElementById('backendInfo').textContent`);
    check('mode: mode.state reflected in sheet (active root)', backendInfo.includes('root'), backendInfo.trim().slice(0, 80));
    await page.click('#btnSheetClose');

    // ------------------------------------------------------------ stats table
    const statsText = await page.eval(`(() => { const t = document.getElementById('statTable'); return t ? t.textContent.replace(/\\s+/g, ' ').trim() : ''; })()`);
    check('stats: sheet stats table populated (frames/fps/rtt)', /fps|帧|延迟/.test(statsText), statsText.slice(0, 100));

    // ------------------------------------------------------------ end session
    await page.click('#btnEndSession');
    await waitFor(() => page.eval(`document.body.dataset.view === 'hosts'`), { timeout: 8000, label: 'back to hosts after end' });
    sim.stopFrames();
    check('session: end returns to host list', true);

    // ------------------------------------------------------------ reload persistence
    await page.send('Page.reload');
    await waitFor(() => page.eval(`document.readyState === 'complete' && document.body && document.body.dataset.view === 'hosts'`), {
      timeout: 15000,
      label: 'hosts view after reload (token persisted)',
    });
    await waitFor(() => page.eval(`document.getElementById('connDot').dataset.state === 'online'`), { timeout: 8000, label: 'relay link after reload' });
    check('persistence: reload keeps token and reconnects', true);

    check('no console errors / CSP violations / page exceptions', pageErrors.length === 0, pageErrors.slice(0, 3).join(' | '));
  } finally {
    if (pageErrors.length) {
      console.error(`page errors (${pageErrors.length}):\n  ` + pageErrors.slice(0, 10).join('\n  '));
    }
    if (keepOpen) {
      console.log(`--keep-open: relay ${origin}, chrome pid ${chrome.pid}; Ctrl+C to exit`);
      await new Promise(() => {});
    }
    try {
      if (page) await page.send('Browser.close');
    } catch {
      /* ignore */
    }
    try {
      chrome.kill();
    } catch {
      /* ignore */
    }
    try {
      rmSync(tmp, { recursive: true, force: true });
    } catch {
      /* ignore */
    }
    try {
      hostWs.destroy();
    } catch {
      /* ignore */
    }
    await relay.stop();
  }

  console.log(`\n${results.length - failed}/${results.length} checks passed`);
  if (failed > 0) process.exitCode = 1;
}

main().catch((err) => {
  console.error('SMOKE FAILED:', err && err.stack ? err.stack : err);
  process.exitCode = 1;
});
