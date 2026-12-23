// iOS/PWA controller spike: wires capabilities, the stage canvas, gesture
// mapping, keyboard/text input and the two data sources (local mock host and
// the spike-0 mock relay) together. Zero build step, no third-party code.

import {
  createInputMapper,
  computeContainRect,
  wheelToScroll,
  keyToAction,
  mergeModifiers,
  emptySticky,
  diffTextInput,
  reconnectDelay,
} from './input-map.js';
import { FrameRenderer } from './frame-renderer.js';
import { MockHost } from './mock-host.js';
import {
  detectFeatures,
  probeRuntime,
  buildCapabilityRows,
  requestAppFullscreen,
  exitAppFullscreen,
  isFullscreenNow,
} from './features.js';
import { buildWsUrl, safeParse, jpegFromBinary, PROTOCOL_VERSION } from './protocol-lite.js';

const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => Array.from(root.querySelectorAll(sel));
const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
const fmtBytes = (n) => (n >= 1024 * 1024 ? (n / 1048576).toFixed(2) + ' MB' : n >= 1024 ? (n / 1024).toFixed(1) + ' KB' : Math.round(n) + ' B');

const LS_ORIGIN = 'rd.spike.origin';
const LS_ROOM = 'rd.spike.room';

const features = detectFeatures();
let runtime = {};

const state = {
  source: 'local', // 'local' | 'remote'
  mode: 'touch', // 'touch' | 'trackpad' | 'tv'
  wantConnected: false,
  connected: false,
  ws: null,
  wsReadyState: 'closed',
  reconnectAttempt: 0,
  reconnectTimer: null,
  pingTimer: null,
  watchdogTimer: null,
  lastInboundAt: 0,
  rtt: null,
  seq: 0,
  hostOnline: null,
  origin: location.origin,
  room: '',
  sticky: emptySticky(),
  composing: false,
  lastTextValue: '',
  kbCapture: features.pointerFine,
  wakeLockWanted: true,
  hidden: false,
  log: [],
  badFrames: 0,
  pendingReconnectLabel: '',
};

let mockHost = null;
let wakeLock = null;
let toastTimer = null;
let lastToast = { text: '', at: 0 };
// Declared up here (not next to the HUD code) because the FrameRenderer
// constructor calls resize() -> onResize -> scheduleHud() while the module is
// still being evaluated; a `let` further down would hit the temporal dead zone.
let hudScheduled = false;

// ---------------------------------------------------------------------------
// DOM handles
// ---------------------------------------------------------------------------
const el = {};
function cacheEls() {
  for (const id of [
    'app', 'stage', 'screen', 'stageMsg', 'stageMsgText', 'stageMsgSub', 'hud', 'toast',
    'connDot', 'connText', 'btnFullscreen', 'btnSheet', 'modeSeg', 'btnKeyboard', 'btnSheetClose',
    'textBar', 'textInput', 'btnTextSend', 'btnTextDone', 'modRow', 'btnEsc', 'btnTab', 'btnEnter', 'btnBackspace',
    'pad', 'btnLeft', 'btnRight', 'btnScrollUp', 'btnScrollDown', 'dpad',
    'sheet', 'sheetBackdrop', 'sheetBody', 'srcLocal', 'srcRemote', 'relayOrigin', 'roomInput', 'btnConnect', 'btnDisconnect',
    'remoteStatus', 'mockFps', 'mockFpsVal', 'mockQuality', 'mockQualityVal', 'mockRes', 'optApplyMock',
    'kbCapture', 'chkWakeLock', 'capTable', 'statTable', 'btnResetStats', 'logList', 'btnClearLog', 'swStatus',
  ]) {
    el[id] = document.getElementById(id);
  }
}

// ---------------------------------------------------------------------------
// Small UI helpers
// ---------------------------------------------------------------------------
function logLine(text) {
  const stamp = new Date().toLocaleTimeString('zh-CN', { hour12: false });
  state.log.push(`${stamp}  ${text}`);
  if (state.log.length > 120) state.log.shift();
  renderLog();
}

function renderLog() {
  if (!el.logList) return;
  el.logList.textContent = '';
  const frag = document.createDocumentFragment();
  for (const line of state.log.slice(-60)) {
    const li = document.createElement('li');
    li.textContent = line;
    frag.appendChild(li);
  }
  el.logList.appendChild(frag);
  el.logList.scrollTop = el.logList.scrollHeight;
}

function toast(text, ms = 1800) {
  const now = performance.now();
  if (text === lastToast.text && now - lastToast.at < 2500) return;
  lastToast = { text, at: now };
  if (!el.toast) return;
  el.toast.textContent = text;
  el.toast.classList.add('show');
  if (toastTimer) clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.toast.classList.remove('show'), ms);
}

function setStageMsg(text, sub = '', kind = 'info') {
  if (!text) {
    el.stageMsg.hidden = true;
    return;
  }
  el.stageMsg.hidden = false;
  el.stageMsg.dataset.kind = kind;
  el.stageMsgText.textContent = text;
  el.stageMsgSub.textContent = sub;
  el.stageMsgSub.hidden = !sub;
}

function setConn(status) {
  // status: 'local' | 'connecting' | 'online' | 'offline'
  document.body.dataset.conn = status;
  const label =
    status === 'local' ? '本地演示' : status === 'online' ? '已连接' : status === 'connecting' ? '连接中…' : '已断开';
  el.connText.textContent = label;
  el.connDot.dataset.state = status;
}

// ---------------------------------------------------------------------------
// Data sources: local mock host + remote mock relay
// ---------------------------------------------------------------------------
const canvas = document.getElementById('screen');
const renderer = new FrameRenderer(canvas, {
  onFrame: onFrameRendered,
  onResize: () => scheduleHud(),
});
const mapper = createInputMapper({ mode: 'direct' });

function onFrameRendered(ev) {
  if (ev && ev.type === 'error') {
    logLine(`渲染错误: ${ev.message}`);
    return;
  }
  document.body.dataset.frames = String(renderer.decoded);
  if (firstFrameSeen === false) {
    firstFrameSeen = true;
    setStageMsg('');
    logLine(`首帧已渲染 ${ev.width}×${ev.height}（${fmtBytes(ev.bytes)}，解码 ${ev.decodeMs.toFixed(1)} ms）`);
  }
  scheduleHud();
}
let firstFrameSeen = false;

function resetFirstFrame() {
  firstFrameSeen = false;
}

function startLocalMode() {
  stopRemoteSocket();
  state.source = 'local';
  state.wantConnected = false;
  state.connected = false;
  state.hostOnline = null;
  state.wsReadyState = 'closed';
  setConn('local');
  setStageMsg('本地回环演示：合成主机画面', '在画面上触摸/点击/拖动 · 双指滚动 · 长按右键');
  renderer.resetStats();
  resetFirstFrame();
  document.body.dataset.source = 'local';
  if (!mockHost) {
    mockHost = new MockHost({
      fps: Number(el.mockFps.value) || 12,
      quality: Number(el.mockQuality.value) || 0.55,
      width: 960,
      height: 600,
      onFrame: (f) => {
        renderer.pushFrame(f.blob);
      },
      onLog: (line) => logLine(`mock-host: ${line}`),
    });
  }
  mockHost.handleAction = wrapHostAction(mockHost);
  mockHost.start();
  logLine('已切换到本地回环演示（MockHost 启动）');
  requestAnimationFrame(() => renderer.resize());
}

function wrapHostAction(host) {
  const orig = MockHost.prototype.handleAction.bind(host);
  return (action) => {
    orig(action);
    document.body.dataset.lastAction = action.type;
  };
}

function stopLocalMode() {
  if (mockHost) mockHost.stop();
}

function normalizeOrigin(raw) {
  let s = String(raw || '').trim();
  if (!s) return location.origin;
  if (!/^[a-z]+:\/\//i.test(s)) s = 'http://' + s;
  try {
    const u = new URL(s);
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return null;
    return u.origin;
  } catch {
    return null;
  }
}

function setRemoteStatus(text) {
  if (el.remoteStatus) el.remoteStatus.textContent = text;
}

function connectRemote() {
  const origin = normalizeOrigin(el.relayOrigin.value);
  if (!origin) {
    toast('中继地址格式不正确（需要 http(s):// 主机:端口）');
    return;
  }
  const room = el.roomInput.value.trim();
  if (!/^\d{6}$/.test(room)) {
    toast('房间号需为 6 位数字（spike-0 约定）');
    el.roomInput.focus();
    return;
  }
  state.origin = origin;
  state.room = room;
  state.source = 'remote';
  state.wantConnected = true;
  state.reconnectAttempt = 0;
  try {
    localStorage.setItem(LS_ORIGIN, origin);
    localStorage.setItem(LS_ROOM, room);
  } catch {
    /* private mode */
  }
  stopLocalMode();
  document.body.dataset.source = 'remote';
  renderer.resetStats();
  resetFirstFrame();
  el.btnDisconnect.disabled = false;
  el.btnConnect.disabled = true;
  openSocket();
}

function disconnectRemote() {
  state.wantConnected = false;
  el.btnConnect.disabled = false;
  el.btnDisconnect.disabled = true;
  stopRemoteSocket();
  state.connected = false;
  closeSocket('user');
  setConn('offline');
  setRemoteStatus('已断开');
  setStageMsg('已断开', '点击右上角「连接」重新建立中继会话');
  document.body.dataset.conn = 'offline';
}

function stopRemoteSocket() {
  if (state.reconnectTimer) {
    clearTimeout(state.reconnectTimer);
    state.reconnectTimer = null;
  }
  if (state.pingTimer) {
    clearInterval(state.pingTimer);
    state.pingTimer = null;
  }
}

function openSocket() {
  closeSocket('reopen');
  stopRemoteSocket();

  const url = buildWsUrl({ origin: state.origin, room: state.room, role: 'controller' });
  state.wsReadyState = 'connecting';
  setConn('connecting');
  setRemoteStatus(`连接 ${url}`);
  setStageMsg('正在连接中继…', url);

  let ws;
  try {
    ws = new WebSocket(url);
  } catch (err) {
    setStageMsg('无法创建 WebSocket', String(err && err.message ? err.message : err), 'error');
    scheduleReconnect('创建失败');
    return;
  }
  ws.binaryType = 'arraybuffer';
  state.ws = ws;

  ws.addEventListener('open', () => {
    if (state.ws !== ws) return;
    state.connected = true;
    state.reconnectAttempt = 0;
    state.lastInboundAt = performance.now();
    state.wsReadyState = 'open';
    setConn('online');
    setRemoteStatus(`已连接 ${state.origin} · 房间 ${state.room}`);
    setStageMsg('已连接中继，等待主机画面…', '在另一标签页打开 mock-relay 的主机页；或直接用本地演示');
    el.btnConnect.disabled = true;
    el.btnDisconnect.disabled = false;
    logLine(`WS 已连接 ${url}`);
    try {
      ws.send(JSON.stringify({ type: 'hello', v: PROTOCOL_VERSION, device: { name: 'iOS PWA spike', platform: 'web' } }));
    } catch {
      /* ignore */
    }
    startPing(ws);
  });

  ws.addEventListener('message', (ev) => {
    if (state.ws !== ws) return;
    state.lastInboundAt = performance.now();
    if (typeof ev.data === 'string') handleServerText(ev.data);
    else if (ev.data instanceof ArrayBuffer) handleBinary(ev.data);
    else if (ArrayBuffer.isView(ev.data)) handleBinary(ev.data.buffer.slice(ev.data.byteOffset, ev.data.byteOffset + ev.data.byteLength));
  });

  ws.addEventListener('close', (ev) => {
    if (state.ws !== ws) return;
    state.ws = null;
    state.connected = false;
    state.wsReadyState = 'closed';
    logLine(`WS 关闭 code=${ev.code}${ev.reason ? ' reason=' + ev.reason : ''}`);
    if (!state.wantConnected) return;
    setConn('offline');
    setRemoteStatus(`连接已断开（code ${ev.code}），准备重连…`);
    setStageMsg('连接已断开', '正在按 0.5→1→2→4→8 s（上限 10 s）退避重连…', 'error');
    scheduleReconnect(`close ${ev.code}`);
  });

  ws.addEventListener('error', () => {
    if (state.ws !== ws) return;
    logLine('WS error 事件（随后会触发 close）');
  });
}

function closeSocket(reason = '') {
  const ws = state.ws;
  state.ws = null;
  if (!ws) return;
  try {
    ws.onopen = ws.onmessage = ws.onclose = ws.onerror = null;
  } catch {
    /* ignore */
  }
  try {
    if (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING) ws.close(1000, reason);
  } catch {
    /* ignore */
  }
}

function scheduleReconnect(label) {
  if (!state.wantConnected || state.source !== 'remote') return;
  if (state.reconnectTimer) return;
  const delay = reconnectDelay(state.reconnectAttempt, Math.random());
  state.reconnectAttempt++;
  setRemoteStatus(`重连失败（${label}）→ ${delay} ms 后第 ${state.reconnectAttempt} 次重试`);
  state.reconnectTimer = setTimeout(() => {
    state.reconnectTimer = null;
    if (state.wantConnected && state.source === 'remote') openSocket();
  }, delay);
}

function startPing(ws) {
  if (state.pingTimer) clearInterval(state.pingTimer);
  state.pingTimer = setInterval(() => {
    if (!state.connected || state.ws !== ws || ws.readyState !== WebSocket.OPEN) return;
    try {
      ws.send(JSON.stringify({ type: 'ping', ts: Date.now() }));
    } catch {
      /* ignore */
    }
  }, 8000);
}

function handleServerText(text) {
  const msg = safeParse(text);
  if (!msg) {
    logLine(`无法解析的中继文本帧: ${String(text).slice(0, 60)}`);
    return;
  }
  switch (msg.type) {
    case 'welcome': {
      state.hostOnline = !!msg.hostOnline;
      logLine(`welcome: hostOnline=${state.hostOnline}`);
      updateHostHint();
      break;
    }
    case 'status': {
      const prev = state.hostOnline;
      state.hostOnline = !!msg.hostOnline;
      if (prev !== state.hostOnline) {
        toast(state.hostOnline ? '主机已上线' : '主机已离线');
        logLine(`status: hostOnline=${state.hostOnline} controllers=${msg.controllers ?? '?'}`);
      }
      updateHostHint();
      break;
    }
    case 'ack': {
      if (msg.forwarded === false) {
        logLine(`ack: seq=${msg.seq} 未转发（主机不在线）`);
      }
      break;
    }
    case 'pong': {
      if (typeof msg.ts === 'number') state.rtt = Math.max(0, Date.now() - msg.ts);
      break;
    }
    case 'error': {
      logLine(`中继错误: ${msg.code || 'error'} ${msg.message || ''}`);
      toast(`中继错误：${msg.code || 'error'}`);
      break;
    }
    case 'hello.ok': {
      logLine(`hello.ok proto=${msg.payload && msg.payload.proto}`);
      break;
    }
    case 'host_stats': {
      logLine(`host_stats frames=${msg.frames} fps=${msg.fps}`);
      break;
    }
    default:
      break;
  }
}

function handleBinary(buf) {
  const jpeg = jpegFromBinary(buf);
  if (!jpeg) {
    state.badFrames++;
    logLine(`收到非法帧（magic/长度校验失败），累计 ${state.badFrames}`);
    return;
  }
  if (!state.firstRemoteFrameLogged) {
    state.firstRemoteFrameLogged = true;
    logLine(`收到远程首帧：${jpeg.byteLength} 字节 JPEG`);
  }
  renderer.pushFrame(jpeg);
}

function updateHostHint() {
  if (state.source !== 'remote') return;
  if (state.hostOnline) {
    setStageMsg('主机在线，等待画面…', '若 5 秒内无画面，请确认主机已 start 推流');
  } else if (state.connected) {
    setStageMsg('已连接中继，主机不在线', '请先启动主机（mock-relay 主机页或真实 host）');
  }
}

// ---------------------------------------------------------------------------
// Input dispatch
// ---------------------------------------------------------------------------
function sendInput(action) {
  if (!action) return false;
  if (state.source === 'local') {
    if (mockHost) mockHost.handleAction(action);
    return true;
  }
  const ws = state.ws;
  if (!ws || ws.readyState !== WebSocket.OPEN) {
    toast('尚未连接中继：输入已丢弃');
    return false;
  }
  state.seq++;
  try {
    ws.send(JSON.stringify({ type: 'input', seq: state.seq, action }));
    return true;
  } catch {
    return false;
  }
}

function runActions(actions) {
  if (!actions || !actions.length) return;
  for (const a of actions) {
    if (a.type === 'scroll') {
      sendInput({ type: 'scroll', dx: a.dx || 0, dy: a.dy || 0 });
    } else if (a.type === 'click') {
      const out = { type: 'click', x: a.x ?? null, y: a.y ?? null, button: a.button || 'left', count: a.count || 1 };
      if (a.longPress) out.longPress = true;
      sendInput(out);
    } else if (a.type === 'pointer') {
      const out = { type: 'pointer', action: a.action, button: a.button || 'left' };
      if (typeof a.x === 'number') out.x = a.x;
      if (typeof a.y === 'number') out.y = a.y;
      if (typeof a.dx === 'number') out.dx = a.dx;
      if (typeof a.dy === 'number') out.dy = a.dy;
      if (a.relative) out.relative = true;
      if (a.cancel) out.cancel = true;
      sendInput(out);
    }
  }
}

function tapKey(key, code = key) {
  sendInput({ type: 'key', key, code, action: 'down', modifiers: {} });
}

function applyStickyToActions(actions) {
  const sticky = state.sticky;
  const any = sticky.ctrl || sticky.alt || sticky.shift || sticky.meta;
  if (!any) return actions;
  for (const a of actions) {
    if (a.type === 'key') {
      const m = mergeModifiers(a.modifiers, sticky);
      a.modifiers = {
        ctrl: m.ctrl,
        alt: m.alt,
        shift: m.shift,
        meta: m.meta,
      };
      a.key = modifierPrefix(m) + a.key;
    }
  }
  clearSticky();
  return actions;
}

function modifierPrefix(m) {
  let s = '';
  if (m.ctrl) s += 'Ctrl+';
  if (m.alt) s += 'Alt+';
  if (m.shift) s += 'Shift+';
  if (m.meta) s += 'Meta+';
  return s;
}

function clearSticky() {
  state.sticky = emptySticky();
  syncStickyButtons();
}

function syncStickyButtons() {
  for (const btn of $$('[data-mod]', el.modRow)) {
    const on = !!state.sticky[btn.dataset.mod];
    btn.classList.toggle('active', on);
    btn.setAttribute('aria-pressed', on ? 'true' : 'false');
  }
}

// ---------------------------------------------------------------------------
// Stage pointer / wheel handling
// ---------------------------------------------------------------------------
const activePointers = new Map(); // pointerId -> {pointerType, downAt}
const longPressTimers = new Map();
let lastHoverSent = 0;

function clientToFrameNorm(e, clampToRange = false) {
  const r = canvas.getBoundingClientRect();
  const fw = renderer.frameWidth || 16;
  const fh = renderer.frameHeight || 9;
  const fr = computeContainRect(r.width, r.height, fw, fh);
  let x = (e.clientX - r.left - fr.offsetX) / fr.dispW;
  let y = (e.clientY - r.top - fr.offsetY) / fr.dispH;
  if (clampToRange) {
    x = clamp(x, 0, 1);
    y = clamp(y, 0, 1);
  }
  return { x, y, inside: x >= 0 && x <= 1 && y >= 0 && y <= 1, rect: r, fr };
}

function armLongPress(pointerId) {
  clearLongPress(pointerId);
  const timer = setTimeout(() => {
    longPressTimers.delete(pointerId);
    const info = activePointers.get(pointerId);
    if (!info || info.moved) return;
    const actions = mapper.longPress(pointerId, performance.now());
    if (actions && actions.length) {
      runActions(applyStickyToActions(actions));
      if (navigator.vibrate) {
        try {
          navigator.vibrate(12);
        } catch {
          /* ignore */
        }
      }
    }
  }, 560);
  longPressTimers.set(pointerId, timer);
}

function clearLongPress(pointerId) {
  const t = longPressTimers.get(pointerId);
  if (t) {
    clearTimeout(t);
    longPressTimers.delete(pointerId);
  }
}

canvas.addEventListener('contextmenu', (e) => e.preventDefault());

canvas.addEventListener('pointerdown', (e) => {
  if (state.mode === 'tv') return;
  const p = clientToFrameNorm(e);
  const isMouse = e.pointerType === 'mouse';

  if (isMouse && e.button === 2) {
    e.preventDefault();
    if (p.inside) sendInput({ type: 'click', x: +p.x.toFixed(4), y: +p.y.toFixed(4), button: 'right', count: 1 });
    return;
  }
  if (isMouse && e.button !== 0) return;

  const trackpadSurface = state.mode === 'trackpad' && !isMouse;
  if (!trackpadSurface && !p.inside) return; // taps on the letterbox are ignored

  e.preventDefault();
  try {
    canvas.setPointerCapture(e.pointerId);
  } catch {
    /* ignore */
  }
  activePointers.set(e.pointerId, { pointerType: e.pointerType, moved: false, x: p.x, y: p.y });
  const actions = mapper.pointerDown({
    id: e.pointerId,
    x: p.x,
    y: p.y,
    t: performance.now(),
    pointerType: e.pointerType,
  });
  runActions(applyStickyToActions(actions));
  armLongPress(e.pointerId);
});

canvas.addEventListener('pointermove', (e) => {
  if (state.mode === 'tv') return;
  const info = activePointers.get(e.pointerId);
  const isMouse = e.pointerType === 'mouse';

  if (!info) {
    // Hover (mouse only): emit throttled absolute pointer.move for PC hosts.
    if (!isMouse || state.mode === 'trackpad') return;
    if (state.source !== 'remote') return; // mock host only needs moves it receives via drag
    const now = performance.now();
    if (now - lastHoverSent < 45) return;
    const p = clientToFrameNorm(e);
    if (!p.inside) return;
    lastHoverSent = now;
    sendInput({ type: 'pointer', action: 'move', x: +p.x.toFixed(4), y: +p.y.toFixed(4), button: 'left' });
    return;
  }

  const p = clientToFrameNorm(e, true);
  if (Math.hypot(p.x - info.x, p.y - info.y) > 0.02) info.moved = true;
  info.x = p.x;
  info.y = p.y;
  const actions = mapper.pointerMove({
    id: e.pointerId,
    x: p.x,
    y: p.y,
    t: performance.now(),
    pointerType: e.pointerType,
  });
  if (actions.length) runActions(applyStickyToActions(actions));
});

function endPointer(e, cancelled) {
  const info = activePointers.get(e.pointerId);
  if (!info) return;
  clearLongPress(e.pointerId);
  activePointers.delete(e.pointerId);
  const p = clientToFrameNorm(e, true);
  const actions = cancelled
    ? mapper.pointerCancel({ id: e.pointerId, x: p.x, y: p.y, t: performance.now() })
    : mapper.pointerUp({ id: e.pointerId, x: p.x, y: p.y, t: performance.now() });
  if (actions.length) runActions(applyStickyToActions(actions));
}

canvas.addEventListener('pointerup', (e) => endPointer(e, false));
canvas.addEventListener('pointercancel', (e) => endPointer(e, true));
// Lost capture (e.g. iOS system gesture) behaves like a cancel.
canvas.addEventListener('lostpointercapture', (e) => {
  if (activePointers.has(e.pointerId)) endPointer(e, true);
});

canvas.addEventListener(
  'wheel',
  (e) => {
    if (state.mode === 'tv') return;
    e.preventDefault();
    const px = wheelToScroll(e.deltaX, e.deltaY, e.deltaMode, { lineHeight: 32, pageHeight: 600 });
    const r = canvas.getBoundingClientRect();
    // Normalized units so the host can apply them to any resolution.
    const dx = clamp(px.dx / Math.max(1, r.width), -1, 1);
    const dy = clamp(px.dy / Math.max(1, r.height), -1, 1);
    if (dx === 0 && dy === 0) return;
    sendInput({ type: 'scroll', dx, dy });
  },
  { passive: false },
);

// ---------------------------------------------------------------------------
// Text input bar (soft keyboard / IME)
// ---------------------------------------------------------------------------
function openTextBar() {
  el.textBar.hidden = false;
  el.btnKeyboard.classList.add('active');
  el.btnKeyboard.setAttribute('aria-pressed', 'true');
  setTimeout(() => {
    try {
      el.textInput.focus({ preventScroll: true });
    } catch {
      el.textInput.focus();
    }
  }, 30);
}

function closeTextBar() {
  el.textBar.hidden = true;
  el.btnKeyboard.classList.remove('active');
  el.btnKeyboard.setAttribute('aria-pressed', 'false');
  try {
    el.textInput.blur();
  } catch {
    /* ignore */
  }
}

function flushTextDiff() {
  const next = el.textInput.value;
  const ops = diffTextInput(state.lastTextValue, next);
  state.lastTextValue = next;
  for (const op of ops) {
    if (op.type === 'backspace') {
      sendInput({ type: 'key', key: 'Backspace', code: 'Backspace', action: 'down', modifiers: {} });
    } else if (op.type === 'text') {
      sendInput({ type: 'text', text: op.text });
    }
  }
}

// ---------------------------------------------------------------------------
// Hardware keyboard capture
// ---------------------------------------------------------------------------
// physical key id -> { key, code, modifiers } sent on keydown, so the matching
// keyup can echo the same (sticky-augmented) modifiers and prefixed key name.
const captureDown = new Map();

const TV_KEY_MAP = {
  ArrowUp: 'DpadUp',
  ArrowDown: 'DpadDown',
  ArrowLeft: 'DpadLeft',
  ArrowRight: 'DpadRight',
  Enter: 'DpadCenter',
  Escape: 'Back',
  Backspace: 'Back',
  h: 'Home',
  H: 'Home',
  m: 'Menu',
  M: 'Menu',
};

const PREVENT_KEYS = new Set([
  'Backspace', 'Tab', 'Space', 'Enter', 'Escape', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'PageUp', 'PageDown', 'Home', 'End',
]);

function keyboardCaptured(e) {
  if (!state.kbCapture) return false;
  if (isSheetOpen()) return false;
  const t = e.target;
  const tag = t && t.tagName ? String(t.tagName).toUpperCase() : '';
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return false;
  if (t && t.isContentEditable) return false;
  if (e.isComposing) return false;
  return true;
}

window.addEventListener('keydown', (e) => {
  if (!keyboardCaptured(e)) return;

  if (state.mode === 'tv') {
    const code = TV_KEY_MAP[e.key];
    if (!code) return;
    e.preventDefault();
    if (e.repeat) return;
    captureDown.set('tv:' + code, { key: code, code, modifiers: {} });
    sendInput({ type: 'key', key: code, code, action: 'down', modifiers: {} });
    return;
  }

  // Printable characters go through `text` (protocol §6.2: no key for printable).
  if (e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
    e.preventDefault();
    if (state.sticky.ctrl || state.sticky.alt || state.sticky.meta) {
      // Protocol v1.1 has no letter key codes, so shortcuts like Ctrl+C cannot
      // be expressed as a `key` action; refuse instead of sending a stray char.
      clearSticky();
      toast('协议 v1.1 无字母键码，暂不支持 Ctrl/Alt/Meta + 字母 快捷键');
      return;
    }
    if (state.sticky.shift) clearSticky();
    if (!e.repeat) sendInput({ type: 'text', text: e.key });
    return;
  }

  const action = keyToAction(e);
  if (!action) return;
  action.modifiers = mergeModifiers(action.modifiers, state.sticky);
  const prefix = modifierPrefix(action.modifiers);
  const out = {
    type: 'key',
    key: prefix + action.key,
    code: action.code || action.key,
    action: 'down',
    modifiers: action.modifiers,
    repeat: action.repeat,
  };
  if (PREVENT_KEYS.has(action.key)) e.preventDefault();
  if (!e.repeat && (state.sticky.ctrl || state.sticky.alt || state.sticky.shift || state.sticky.meta)) clearSticky();
  captureDown.set('key:' + (action.code || action.key), { key: prefix + action.key, code: action.code || action.key, modifiers: { ...action.modifiers } });
  sendInput(out);
});

window.addEventListener('keyup', (e) => {
  if (state.mode === 'tv') {
    const code = TV_KEY_MAP[e.key];
    if (!code) return;
    const stored = captureDown.get('tv:' + code);
    if (stored) {
      captureDown.delete('tv:' + code);
      sendInput({ type: 'key', key: stored.key, code: stored.code, action: 'up', modifiers: {} });
    }
    return;
  }
  if (!state.kbCapture) return;
  const id = 'key:' + (e.code || e.key);
  const stored = captureDown.get(id);
  if (!stored) return; // never sent a keydown for this physical key (e.g. it went out as `text`)
  captureDown.delete(id);
  sendInput({
    type: 'key',
    key: stored.key,
    code: stored.code,
    action: 'up',
    modifiers: stored.modifiers,
  });
});

// ---------------------------------------------------------------------------
// D-pad (TV mode) and dock buttons
// ---------------------------------------------------------------------------
function wireHoldButton(btn, code) {
  const down = (e) => {
    e.preventDefault();
    btn.classList.add('active');
    try {
      btn.setPointerCapture(e.pointerId);
    } catch {
      /* ignore */
    }
    sendInput({ type: 'key', key: code, code, action: 'down', modifiers: {} });
  };
  const up = (e) => {
    if (!btn.classList.contains('active')) return;
    e.preventDefault();
    btn.classList.remove('active');
    sendInput({ type: 'key', key: code, code, action: 'up', modifiers: {} });
  };
  btn.addEventListener('pointerdown', down);
  btn.addEventListener('pointerup', up);
  btn.addEventListener('pointercancel', up);
  btn.addEventListener('lostpointercapture', up);
  btn.addEventListener('contextmenu', (e) => e.preventDefault());
  // Keyboard accessibility (Enter/Space on focused button).
  btn.addEventListener('keydown', (e) => {
    if ((e.key === 'Enter' || e.key === ' ') && !e.repeat) {
      e.preventDefault();
      down(e);
    }
  });
  btn.addEventListener('keyup', (e) => {
    if (e.key === 'Enter' || e.key === ' ') up(e);
  });
}

function wireDpad() {
  for (const btn of $$('[data-key]', el.dpad)) wireHoldButton(btn, btn.dataset.key);
}

// ---------------------------------------------------------------------------
// Mode switching + sheet
// ---------------------------------------------------------------------------
function setMode(mode) {
  if (!['touch', 'trackpad', 'tv'].includes(mode)) return;
  state.mode = mode;
  mapper.setMode(mode === 'trackpad' ? 'trackpad' : 'direct');
  if (mode === 'tv') clearSticky();
  document.body.dataset.mode = mode;
  for (const btn of $$('[data-mode]', el.modeSeg)) {
    const on = btn.dataset.mode === mode;
    btn.classList.toggle('active', on);
    btn.setAttribute('aria-selected', on ? 'true' : 'false');
  }
  logLine(`输入模式 → ${mode}`);
  if (mode === 'tv' && state.source === 'remote') {
    toast('TV 遥控：方向键 / 确认 / 返回 / 主页 / 菜单');
  }
}

function isSheetOpen() {
  return el.sheet.classList.contains('open');
}

function openSheet() {
  el.sheet.classList.add('open');
  el.sheet.setAttribute('aria-hidden', 'false');
  document.body.classList.add('sheet-open');
  refreshStatsTable();
}

function closeSheet() {
  el.sheet.classList.remove('open');
  el.sheet.setAttribute('aria-hidden', 'true');
  document.body.classList.remove('sheet-open');
}

// ---------------------------------------------------------------------------
// HUD + stats + capability tables
// ---------------------------------------------------------------------------
function scheduleHud() {
  if (hudScheduled) return;
  hudScheduled = true;
  requestAnimationFrame(() => {
    hudScheduled = false;
    updateHud();
  });
}

function updateHud() {
  const s = renderer.getStats();
  const src = state.source === 'local' ? '本地' : state.connected ? `远程${state.hostOnline === false ? '·主机离线' : ''}` : '远程·未连接';
  const parts = [
    `${s.fps} fps`,
    fmtBytes(s.lastBytes),
    `${s.avgTotalMs.toFixed(1)} ms`,
    `丢 ${s.dropped}`,
    s.frameWidth ? `${s.frameWidth}×${s.frameHeight}` : '—',
    src,
  ];
  if (state.rtt != null) parts.push(`RTT ${Math.round(state.rtt)} ms`);
  el.hud.textContent = parts.join(' · ');
  document.body.dataset.hud = el.hud.textContent;
  if (isSheetOpen()) refreshStatsTable();
}

function refreshStatsTable() {
  if (!el.statTable) return;
  const s = renderer.getStats();
  const rows = [
    ['渲染 fps（近 1 s）', String(s.fps)],
    ['已接收帧 / 已解码 / 丢弃', `${s.received} / ${s.decoded} / ${s.dropped}`],
    ['解码错误', String(s.errors)],
    ['平均解码耗时（近 20 帧）', `${s.avgDecodeMs.toFixed(2)} ms`],
    ['平均渲染总耗时', `${s.avgTotalMs.toFixed(2)} ms`],
    ['最近一帧大小', fmtBytes(s.lastBytes)],
    ['累计接收字节', fmtBytes(s.totalBytes)],
    ['画面尺寸', s.frameWidth ? `${s.frameWidth}×${s.frameHeight}` : '—'],
    ['Canvas 像素', `${canvas.width}×${canvas.height}`],
    ['解码路径', s.useBitmap ? 'createImageBitmap' : '<img> blob URL'],
    ['排队中 / 忙碌', `${s.pending ? '是' : '否'} / ${s.busy ? '是' : '否'}`],
    ['RTT（应用层 ping）', state.rtt != null ? `${Math.round(state.rtt)} ms` : '—'],
    ['中继连接', state.connected ? '已连接' : state.source === 'local' ? '本地演示' : '未连接'],
    ['主机在线状态', state.hostOnline == null ? '—' : state.hostOnline ? '在线' : '离线'],
    ['非法二进制帧（已拒收）', String(state.badFrames)],
    ['最近输入动作', document.body.dataset.lastAction || '—'],
  ];
  el.statTable.textContent = '';
  for (const [k, v] of rows) {
    const tr = document.createElement('tr');
    const td1 = document.createElement('td');
    td1.textContent = k;
    const td2 = document.createElement('td');
    td2.textContent = v;
    tr.append(td1, td2);
    el.statTable.appendChild(tr);
  }
}

function renderCapabilityTable() {
  if (!el.capTable) return;
  const rows = buildCapabilityRows(features, runtime);
  el.capTable.textContent = '';
  for (const r of rows) {
    const tr = document.createElement('tr');
    const td1 = document.createElement('td');
    td1.textContent = r.label;
    const td2 = document.createElement('td');
    td2.className = 'cap-' + r.state;
    td2.textContent = r.value;
    tr.append(td1, td2);
    el.capTable.appendChild(tr);
  }
  document.body.dataset.capabilities = 'ready';
}

// ---------------------------------------------------------------------------
// Wake lock + fullscreen
// ---------------------------------------------------------------------------
async function acquireWakeLock() {
  if (!state.wakeLockWanted || !features.hasWakeLock) return;
  if (document.visibilityState !== 'visible') return;
  if (wakeLock) return;
  try {
    wakeLock = await navigator.wakeLock.request('screen');
    wakeLock.addEventListener('release', () => {
      wakeLock = null;
    });
    logLine('Screen Wake Lock 已获取');
  } catch (err) {
    logLine(`Wake Lock 被拒: ${err && err.message ? err.message : err}`);
  }
}

async function releaseWakeLock() {
  if (!wakeLock) return;
  try {
    await wakeLock.release();
  } catch {
    /* ignore */
  }
  wakeLock = null;
}

async function toggleFullscreen() {
  if (isFullscreenNow()) {
    await exitAppFullscreen();
    return;
  }
  const r = await requestAppFullscreen(document.documentElement);
  if (r === 'none') {
    toast('此浏览器不支持元素全屏（iPhone Safari 常见）：请「添加到主屏幕」后从主屏打开');
    logLine('requestFullscreen 不可用 → 建议 PWA standalone 模式');
  }
}

// ---------------------------------------------------------------------------
// Visibility / lifecycle handling
// ---------------------------------------------------------------------------
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'hidden') {
    state.hidden = true;
    logLine('页面进入后台：停止本地合成 / 暂停心跳（系统会挂起 JS 与 WS）');
    if (state.source === 'local' && mockHost) mockHost.stop();
    return;
  }
  state.hidden = false;
  logLine('页面回到前台');
  if (state.source === 'local') {
    if (mockHost) mockHost.start();
    renderer.resize();
  } else if (state.wantConnected) {
    const ws = state.ws;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      state.reconnectAttempt = 0;
      if (state.reconnectTimer) {
        clearTimeout(state.reconnectTimer);
        state.reconnectTimer = null;
      }
      openSocket();
    } else {
      try {
        ws.send(JSON.stringify({ type: 'ping', ts: Date.now() }));
      } catch {
        /* ignore */
      }
    }
  }
  acquireWakeLock();
});

window.addEventListener('pagehide', () => {
  if (state.source === 'local' && mockHost) mockHost.stop();
});

window.addEventListener('online', () => {
  logLine('网络恢复 (online)');
  if (state.source === 'remote' && state.wantConnected && (!state.ws || state.ws.readyState !== WebSocket.OPEN)) {
    state.reconnectAttempt = 0;
    openSocket();
  }
});

// visualViewport: keep the layout exactly as tall as the visible viewport so the
// dock stays above the iOS soft keyboard.
function syncViewportHeight() {
  const h = window.visualViewport ? window.visualViewport.height : window.innerHeight;
  document.documentElement.style.setProperty('--app-height', Math.round(h) + 'px');
}
if (window.visualViewport) {
  let rafId = 0;
  window.visualViewport.addEventListener('resize', () => {
    if (rafId) cancelAnimationFrame(rafId);
    rafId = requestAnimationFrame(() => {
      rafId = 0;
      syncViewportHeight();
      renderer.resize();
    });
  });
}
window.addEventListener('resize', () => {
  syncViewportHeight();
  scheduleHud();
});

// ---------------------------------------------------------------------------
// Event wiring
// ---------------------------------------------------------------------------
function wireUi() {
  el.btnSheet.addEventListener('click', () => (isSheetOpen() ? closeSheet() : openSheet()));
  el.btnSheetClose.addEventListener('click', closeSheet);
  el.sheetBackdrop.addEventListener('click', closeSheet);
  el.btnFullscreen.addEventListener('click', toggleFullscreen);
  document.addEventListener('fullscreenchange', () => {
    el.btnFullscreen.classList.toggle('active', isFullscreenNow());
    setTimeout(() => renderer.resize(), 60);
  });
  document.addEventListener('webkitfullscreenchange', () => {
    el.btnFullscreen.classList.toggle('active', isFullscreenNow());
    setTimeout(() => renderer.resize(), 60);
  });

  for (const btn of $$('[data-mode]', el.modeSeg)) {
    btn.addEventListener('click', () => setMode(btn.dataset.mode));
  }

  el.btnKeyboard.addEventListener('click', () => (el.textBar.hidden ? openTextBar() : closeTextBar()));
  el.btnTextDone.addEventListener('click', closeTextBar);
  el.btnTextSend.addEventListener('click', () => {
    tapKey('Enter');
    el.textInput.focus({ preventScroll: true });
  });
  el.textInput.addEventListener('compositionstart', () => {
    state.composing = true;
  });
  el.textInput.addEventListener('compositionend', () => {
    state.composing = false;
    flushTextDiff();
  });
  el.textInput.addEventListener('input', () => {
    if (!state.composing) flushTextDiff();
  });
  el.textInput.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.isComposing) {
      e.preventDefault();
      tapKey('Enter');
    }
  });

  for (const btn of $$('[data-mod]', el.modRow)) {
    btn.addEventListener('click', () => {
      const m = btn.dataset.mod;
      if (state.mode === 'tv') {
        toast('TV 遥控模式不使用修饰键');
        return;
      }
      state.sticky[m] = !state.sticky[m];
      syncStickyButtons();
    });
  }
  el.btnEsc.addEventListener('click', () => tapKey('Escape'));
  el.btnTab.addEventListener('click', () => tapKey('Tab'));
  el.btnEnter.addEventListener('click', () => tapKey('Enter'));
  el.btnBackspace.addEventListener('click', () => tapKey('Backspace', 'Backspace'));

  // Mouse buttons for touch / trackpad modes
  el.btnLeft.addEventListener('click', () => {
    if (state.mode === 'trackpad') sendInput({ type: 'click', x: null, y: null, button: 'left', count: 1 });
    else toast('请直接点按画面发送左键点击');
  });
  el.btnRight.addEventListener('click', () => {
    if (state.mode === 'trackpad') {
      sendInput({ type: 'click', x: null, y: null, button: 'right', count: 1 });
    } else {
      mapper.setNextButton('right');
      el.btnRight.classList.add('active');
      toast('下一次点按画面 = 右键');
    }
  });
  el.btnScrollUp.addEventListener('click', () => sendInput({ type: 'scroll', dx: 0, dy: -0.18 }));
  el.btnScrollDown.addEventListener('click', () => sendInput({ type: 'scroll', dx: 0, dy: 0.18 }));

  wireDpad();

  // Sheet: data source
  el.srcLocal.addEventListener('change', () => {
    if (el.srcLocal.checked) startLocalMode();
  });
  el.srcRemote.addEventListener('change', () => {
    if (el.srcRemote.checked) {
      state.source = 'remote';
      document.body.dataset.source = 'remote';
    }
  });
  el.btnConnect.addEventListener('click', connectRemote);
  el.btnDisconnect.addEventListener('click', disconnectRemote);
  el.roomInput.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') connectRemote();
  });

  // Sheet: mock host controls
  el.mockFps.addEventListener('input', () => {
    el.mockFpsVal.textContent = el.mockFps.value;
  });
  el.mockQuality.addEventListener('input', () => {
    el.mockQualityVal.textContent = Number(el.mockQuality.value).toFixed(2);
    if (state.source === 'local' && mockHost) mockHost.setQuality(Number(el.mockQuality.value));
  });
  el.optApplyMock.addEventListener('click', () => {
    if (state.source !== 'local') {
      toast('先切换到「本地回环演示」再调整 Mock 主机');
      return;
    }
    if (mockHost) {
      mockHost.setFps(Number(el.mockFps.value));
      mockHost.setQuality(Number(el.mockQuality.value));
      const [w, h] = el.mockRes.value.split('x').map(Number);
      if (w && h) mockHost.resize(w, h);
      renderer.resetStats();
      resetFirstFrame();
      logLine(`Mock 主机参数: fps=${el.mockFps.value} q=${el.mockQuality.value} ${w}×${h}`);
    }
  });

  el.kbCapture.addEventListener('change', () => {
    state.kbCapture = el.kbCapture.checked;
    logLine(`硬件键盘捕获: ${state.kbCapture ? '开' : '关'}`);
  });
  el.chkWakeLock.addEventListener('change', () => {
    state.wakeLockWanted = el.chkWakeLock.checked;
    if (state.wakeLockWanted) acquireWakeLock();
    else releaseWakeLock();
  });

  el.btnResetStats.addEventListener('click', () => {
    renderer.resetStats();
    refreshStatsTable();
    updateHud();
  });
  el.btnClearLog.addEventListener('click', () => {
    state.log = [];
    renderLog();
  });

  // Any first user gesture may be needed for wake lock on iOS.
  window.addEventListener(
    'pointerdown',
    () => {
      acquireWakeLock();
    },
    { once: true, passive: true },
  );

  // A second tab can act as the spike's "host": ?role=host loads the host page.
  if (new URLSearchParams(location.search).get('role') === 'host') {
    window.addEventListener('pointerdown', () => {}, { once: true });
  }
}

// ---------------------------------------------------------------------------
// Service worker
// ---------------------------------------------------------------------------
async function registerServiceWorker() {
  if (!('serviceWorker' in navigator) || !window.isSecureContext) {
    if (el.swStatus) el.swStatus.textContent = '不可用（需要 HTTPS 或 localhost）';
    return;
  }
  try {
    const reg = await navigator.serviceWorker.register('./sw.js', { scope: './' });
    if (el.swStatus) el.swStatus.textContent = `已注册（scope ${new URL(reg.scope).pathname}）`;
    logLine('Service Worker 已注册');
  } catch (err) {
    if (el.swStatus) el.swStatus.textContent = '注册失败: ' + (err && err.message ? err.message : err);
    logLine('Service Worker 注册失败: ' + (err && err.message ? err.message : err));
  }
}

// ---------------------------------------------------------------------------
// Init
// ---------------------------------------------------------------------------
async function init() {
  cacheEls();
  document.documentElement.style.setProperty('--vw', window.innerWidth + 'px');
  syncViewportHeight();

  try {
    const savedOrigin = localStorage.getItem(LS_ORIGIN);
    const savedRoom = localStorage.getItem(LS_ROOM);
    if (savedOrigin) el.relayOrigin.value = savedOrigin;
    if (savedRoom) el.roomInput.value = savedRoom;
  } catch {
    /* private mode */
  }
  if (!el.relayOrigin.value) el.relayOrigin.value = location.origin;
  if (!el.roomInput.value && /^\d{6}$/.test(location.search.replace(/^\?/, ''))) el.roomInput.value = location.search.slice(1);
  if (!el.roomInput.value) el.roomInput.value = '123456';

  el.kbCapture.checked = state.kbCapture;
  el.chkWakeLock.checked = state.wakeLockWanted;
  el.btnDisconnect.disabled = true;

  wireUi();
  syncStickyButtons();

  // Capability probe (async: decodes a tiny JPEG twice).
  runtime = await probeRuntime(features);
  renderCapabilityTable();
  logLine(`环境: ${navigator.userAgent}`);

  setMode('touch');
  startLocalMode();

  // URL switches: ?source=remote&room=123456&origin=https://host
  const q = new URLSearchParams(location.search);
  if (q.get('source') === 'remote') {
    if (q.get('origin')) el.relayOrigin.value = q.get('origin');
    if (q.get('room')) el.roomInput.value = q.get('room');
    el.srcRemote.checked = true;
    el.srcLocal.checked = false;
    connectRemote();
  } else {
    el.srcLocal.checked = true;
  }

  registerServiceWorker();

  // Watchdog: if no inbound frame/message for 35 s on a "connected" socket, recycle it.
  setInterval(() => {
    if (state.source !== 'remote' || !state.wantConnected) return;
    if (state.connected && state.lastInboundAt && performance.now() - state.lastInboundAt > 35000) {
      logLine('35 s 未收到任何入站帧：主动断开并重连（心跳超时保护）');
      toast('连接疑似假死，正在重连…');
      try {
        state.ws.close(4000, 'client watchdog');
      } catch {
        /* ignore */
      }
    }
  }, 5000);

  // HUD ticker (also keeps the mock produce clock visibly alive).
  setInterval(updateHud, 500);

  // Expose internals for automated smoke tests / debugging (read-only by convention).
  window.__spike = {
    state,
    features,
    runtime,
    renderer,
    mapper,
    sendInput,
    startLocalMode,
    connectRemote,
    disconnectRemote,
    setMode,
    getMockHost: () => mockHost,
  };
  document.body.dataset.ready = 'true';
}

if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
else init();
