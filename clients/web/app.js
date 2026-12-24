// Remote Desktop — web controller (PWA). Zero-build, zero third-party code.
//
// Flow: account login/register → pairing (REST claim) → hosts (REST list +
// WS hello) → session (session.request → session.opened → frames + input) →
// hosts.
// Pure logic lives in ./src/*; this file only wires DOM, transport and time.
//
// Security (SECURITY.md §9.1): all dynamic text goes through textContent /
// createElement — never innerHTML. No third-party origins are contacted.
// localStorage holds only the relay account session, the controller credential
// and UI preferences.

import {
  CLIENT_VERSION,
  LIMITS,
  INPUT_RATE,
  PRESET_NAMES,
  PRESET_LABELS,
  FPS_OPTIONS,
  QUALITY_OPTIONS,
  BITRATE_OPTIONS,
  buildStreamSpec,
  describeStreamSpec,
  maxFpsFor,
  maxBitrateFor,
  formatBitrate,
  KEY_LABELS,
  EDIT_KEY_ORDER,
  BACKEND_MODES,
  MODE_LABELS,
  CONTROLLER_PLATFORM_LABELS,
  normalizeRelayBase,
  wsUrlFor,
  controllerPlatform,
  pairingCodeValid,
  controllerNameValid,
  helloEnvelope,
  sessionRequestEnvelope,
  sessionCloseEnvelope,
  inputEnvelope,
  modeGetEnvelope,
  modeSetEnvelope,
  streamConfigureEnvelope,
  pingEnvelope,
  describeClose,
  describeError,
  describeClosedReason,
  describeFallbackReason,
  hostPlatformLabel,
} from './src/protocol.js?v=20261225a';
import * as input from './src/input.js?v=20261225a';
import { parseFrame, computeContainRect, normalizePoint, formatBytes } from './src/frame.js?v=20261225a';
import {
  initialState,
  reducer,
  selectInputPlan,
  selectModeControl,
  selectLinkLabel,
  selectStageMessage,
  selectStreamMeters,
} from './src/state.js?v=20261225a';
import { createReconnect } from './src/reconnect.js?v=20261225a';
import { createStats } from './src/stats.js?v=20261225a';
import { createApi, ApiError } from './src/api.js?v=20261225a';
import { createRelayClient } from './src/ws.js?v=20261225a';
import {
  detectFeatures,
  probeRuntime,
  buildCapabilityRows,
  requestAppFullscreen,
  exitAppFullscreen,
  isFullscreenNow,
} from './src/features.js?v=20261225a';
import {
  createP2P,
  shouldAttemptP2P,
  buildP2PEnvelope,
  transportLabel,
  P2P_STATES,
} from './src/p2p.js?v=20261225a';
import { detectDesktopModeFromWindow, isMobileUserAgent } from './src/desktop.js?v=20261225a';
import {
  formatDeviceList,
  deviceStatusText,
  canConnectDevice,
  canUnpairDevice,
} from './src/devices.js?v=20261225a';
import {
  formatOverview,
  formatAdminUserList,
  formatAdminDeviceList,
  formatAdminError,
} from './src/admin.js?v=20261225a';

// ---------------------------------------------------------------------------
// Constants & DOM
// ---------------------------------------------------------------------------

const LS = {
  token: 'rd.controller.token',
  id: 'rd.controller.id',
  platform: 'rd.controller.platform',
  name: 'rd.controller.name',
  relay: 'rd.relay.url',
  preset: 'rd.ui.preset',
  mode: 'rd.ui.mode',
  fps: 'rd.ui.fps',
  quality: 'rd.ui.quality',
  bitrate: 'rd.ui.bitrate',
  accountToken: 'rd.account.token',
  accountUsername: 'rd.account.username',
};

const UI_IDS = [
  'topbar', 'connDot', 'connText', 'btnFullscreen', 'btnSheet', 'btnAdmin',
  'accountBox', 'accountName', 'btnLogout',
  'viewAuth', 'authTitle', 'authTabs', 'tabLogin', 'tabRegister', 'authForm',
  'authUsername', 'authPassword', 'authInvite', 'authSignupCode', 'btnAuthSubmit', 'authMsg',
  'viewPair', 'pairForm', 'pairCode', 'ctlName', 'btnPair', 'pairMsg', 'btnPairBack',
  'viewHosts', 'hostsSub', 'btnRefresh', 'lastClosedNote', 'hostList', 'hostsEmpty', 'btnPairNew', 'btnAddHost',
  'viewSession', 'btnBack', 'sessHostName', 'sessState', 'transportBadge', 'btnEndSession',
  'stage', 'screen', 'remoteVideo', 'stageMsg', 'stageMsgText', 'stageMsgSub', 'watchBanner', 'watchBannerText', 'hud', 'toast',
  'textBar', 'textInput', 'btnTextSend', 'btnTextDone',
  'dock', 'modeSeg', 'trackpadRow', 'btnLeft', 'btnRight', 'btnDouble', 'btnScrollUp', 'btnScrollDown',
  'modRow', 'keyRow', 'dpad', 'btnKeyboard',
  'sheetBackdrop', 'sheet', 'btnSheetClose', 'sheetBody', 'sheetNotice',
  'cardSession', 'backendSeg', 'backendInfo', 'btnModeGet', 'streamPreset', 'btnStreamApply', 'streamInfo',
  'streamFps', 'streamQuality', 'streamBitrate', 'streamFpsNote',
  'relayUrl', 'btnApplyRelay', 'btnResetRelay', 'deviceTable', 'btnForget',
  'cardStats', 'statTable', 'btnResetStats', 'logList', 'btnClearLog', 'capTable',
  'desktopHint',
  'sessTop', 'btnCursorChip', 'cursorChipDot', 'cursorLayer', 'liveCursor', 'liveCursorUse', 'virtualCursor', 'virtualCursorUse',
  'popPad', 'popKeys', 'popTv', 'popMore', 'dockFab', 'chkLiveCursor', 'chkAutoHide', 'btnSessionSheet',
  'viewAdmin', 'adminSub', 'btnAdminRefresh', 'btnAdminBack', 'adminMsg',
  'adminOverview', 'adminUsersEmpty', 'adminUsersList', 'adminDevicesEmpty', 'adminDevicesList',
];
const ui = {};
for (const id of UI_IDS) ui[id] = document.getElementById(id);

const nowMs = () => performance.now();

function lsGet(key) {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}
function lsSet(key, value) {
  try {
    localStorage.setItem(key, value);
  } catch {
    /* storage may be unavailable (private mode) */
  }
}
function lsDel(key) {
  try {
    localStorage.removeItem(key);
  } catch {
    /* ignore */
  }
}

// ---------------------------------------------------------------------------
// Runtime state (non-reactive bits; the reactive flow lives in state.js)
// ---------------------------------------------------------------------------

let state = initialState();
let features = null;
let relayBase = '';
let api = null;
let ws = null;
let msgSeq = 0;
let planRef = null;

let mode = 'touch'; // touch | trackpad | tv
let sticky = { ctrl: false, alt: false, shift: false, meta: false };
let cursor = { x: 0.5, y: 0.5 };
// Live host cursor, pushed by the PC host as `cursor.state` control frames.
let liveCursor = { x: 0.5, y: 0.5, visible: true, shape: 'arrow', at: 0 };
let liveCursorOn = true; // overlay switch ("现场鼠标" chip / popover checkbox)
let dockCollapsed = false; // bottom dock folded to the "操控" pill
let activePop = null; // null | pad | keys | tv | more
let autoHide = false; // collapse the dock after 8 s without interaction
let autoHideTimer = null;
let rightArmed = false; // reserved: touch-mode "next tap = right click"
let frameDims = { w: 0, h: 0 };
let ending = false;
let endingTimer = null;
let requestTimer = null;
let pendingRequest = null; // {id, hostDeviceId, preset, at}
const pendingInputs = new Map(); // id → {kind, at}
const pendingIds = new Map(); // id → 'mode' | 'modeget' | 'stream' | 'close'
let pendingModeTimer = null;

let wakeLock = null;
let pairBusy = false;
let pairOverride = false; // "add host" while already paired
let accountToken = '';
let accountUsername = '';
let accountRole = 'user';
let accountUserId = '';
let accountReady = false; // boot: stored account session resolved (or absent)
let accountChecking = false; // boot: GET /auth/me validation in flight
let authTab = 'login'; // login | register
let authBusy = false;
let authNotice = null; // {kind, text}
let loggingOut = false;
let sheetOpen = false;
let sheetNotice = null; // {kind, text}
let sheetStatsTimer = null;
let logLines = [];
let hostsSig = '';
let keyRowSig = '';
let capRows = null;
let hostsLoading = false;
let hostsRefreshTimer = null;
let desktopMode = false;
let adminOpen = false;
let adminLoading = false;
let adminBusy = false;
let adminLoaded = false;
let adminData = { overview: null, users: [], devices: [] };
let adminError = null;

const CURSOR_SHAPES = [
  'arrow', 'ibeam', 'hand', 'wait', 'progress', 'crosshair', 'ns-resize', 'ew-resize',
  'nwse-resize', 'nesw-resize', 'move', 'not-allowed', 'help',
];
const CURSOR_SPRITES = {
  arrow: 'arrow', ibeam: 'ibeam', hand: 'hand', wait: 'wait', progress: 'wait', crosshair: 'cross',
  'ns-resize': 'ns', 'ew-resize': 'ew', 'nwse-resize': 'nwse', 'nesw-resize': 'nesw',
  move: 'move', 'not-allowed': 'no', help: 'help',
};
const AUTO_HIDE_MS = 8000;

const stats = createStats();
const reconnect = createReconnect();
const pacer = input.createPacer({ rate: input.INPUT_RATE });
const wheelAcc = input.createScrollAccumulator();

let lastBitmap = null;
let lastImg = null;
let decoding = false;
let queuedFrame = null;
let hudScheduled = false;
let toastTimer = null;
let lastToastAt = 0;
let lastToastText = '';
let pingTimer = null;
let p2p = null;
let transportState = P2P_STATES.RELAY;
let videoFrameCb = null;

// ---------------------------------------------------------------------------
// Small UI helpers
// ---------------------------------------------------------------------------

function log(text) {
  const d = new Date();
  const pad = (n) => String(n).padStart(2, '0');
  const line = `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())} ${text}`;
  logLines.push(line);
  if (logLines.length > 100) logLines.shift();
  renderLog();
}

function renderLog() {
  if (!ui.logList) return;
  ui.logList.textContent = '';
  for (const line of logLines.slice(-60)) {
    const li = document.createElement('li');
    li.textContent = line;
    ui.logList.appendChild(li);
  }
}

function showToast(text, kind = 'info', ms = 2400) {
  if (!text || !ui.toast) return;
  ui.toast.textContent = text;
  ui.toast.dataset.kind = kind;
  ui.toast.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => ui.toast.classList.remove('show'), ms);
}

function toastThrottled(text, kind = 'error') {
  const t = nowMs();
  if (text === lastToastText && t - lastToastAt < 1500) return;
  lastToastText = text;
  lastToastAt = t;
  showToast(text, kind, 3000);
}

function notify(text, kind = 'info') {
  dispatch({ type: 'notice', kind, text });
  showToast(text, kind);
  log((kind === 'error' ? '错误：' : '') + text);
}

function setPairMsg(kind, text) {
  if (!ui.pairMsg) return;
  ui.pairMsg.textContent = text || '';
  ui.pairMsg.dataset.kind = kind || 'info';
}

function setSheetNotice(kind, text) {
  sheetNotice = text ? { kind: kind || 'info', text } : null;
  if (!ui.sheetNotice) return;
  ui.sheetNotice.hidden = !sheetNotice;
  if (sheetNotice) {
    ui.sheetNotice.textContent = sheetNotice.text;
    ui.sheetNotice.dataset.kind = sheetNotice.kind;
  }
}

function setTable(table, rows) {
  if (!table) return;
  const tb = table.querySelector('tbody') || table;
  tb.textContent = '';
  for (const [k, v] of rows) {
    const tr = document.createElement('tr');
    const th = document.createElement('th');
    th.textContent = k;
    const td = document.createElement('td');
    td.textContent = v;
    tr.append(th, td);
    tb.appendChild(tr);
  }
}

function hasNativeBridge() {
  return !!(window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.rd);
}

function postNative(msg) {
  try {
    const b = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.rd;
    if (b && typeof b.postMessage === 'function') b.postMessage(msg);
  } catch {
    /* bridge must never break the page */
  }
}

function defaultControllerName() {
  if (features && features.isIOS) return features.isIPadOS ? '我的 iPad' : '我的 iPhone';
  return '我的浏览器';
}

function dispatch(ev) {
  const next = reducer(state, ev);
  if (next === state) return;
  state = next;
  render();
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

function render() {
  planRef = selectInputPlan(state);
  const phase = state.phase;
  const needAuth = !accountReady || !accountToken;
  const wantAdmin = !needAuth && adminOpen && accountRole === 'admin';
  const view = needAuth
    ? 'auth'
    : wantAdmin
      ? 'admin'
      : pairOverride && state.token && phase === 'hosts'
        ? 'pair'
        : phase === 'pairing'
          ? 'pair'
          : phase === 'hosts'
            ? 'hosts'
            : 'session';
  document.body.dataset.view = view;
  document.body.dataset.desktop = desktopMode ? 'true' : 'false';
  document.body.classList.toggle('is-desktop', desktopMode);
  document.body.classList.toggle('is-auth-view', view === 'auth');
  ui.viewAuth.hidden = view !== 'auth';
  ui.viewPair.hidden = view !== 'pair';
  ui.viewHosts.hidden = view !== 'hosts';
  ui.viewSession.hidden = view !== 'session';
  if (ui.viewAdmin) ui.viewAdmin.hidden = view !== 'admin';
  if (ui.topbar) ui.topbar.hidden = view === 'auth';
  if (ui.btnAdmin) ui.btnAdmin.hidden = !(accountRole === 'admin' && view !== 'auth' && view !== 'admin');
  if (view === 'auth' && ui.dock) ui.dock.hidden = true;

  const conn = state.link === 'ready' ? 'online' : state.link === 'connecting' || state.link === 'authenticating' ? 'connecting' : 'offline';
  ui.connDot.dataset.state = conn;
  ui.connText.textContent = selectLinkLabel(state);

  renderAuth();
  renderPair();
  renderHosts();
  renderSession();
  renderAdmin();
  renderSheet();
}

function renderAuth() {
  if (!ui.viewAuth) return;
  const register = authTab === 'register';
  const busy = authBusy || accountChecking;
  ui.tabLogin.classList.toggle('active', !register);
  ui.tabLogin.setAttribute('aria-selected', !register ? 'true' : 'false');
  ui.tabRegister.classList.toggle('active', register);
  ui.tabRegister.setAttribute('aria-selected', register ? 'true' : 'false');
  ui.authTitle.textContent = register ? '注册中继账号' : '登录中继账号';
  ui.btnAuthSubmit.textContent = authBusy ? (register ? '注册中…' : '登录中…') : register ? '注册' : '登录';
  ui.btnAuthSubmit.disabled = busy;
  ui.authUsername.disabled = busy;
  ui.authPassword.disabled = busy;
  ui.authSignupCode.disabled = busy;
  ui.authInvite.hidden = !register;
  ui.authPassword.autocomplete = register ? 'new-password' : 'current-password';
  let kind = 'info';
  let text = '';
  if (authNotice) {
    kind = authNotice.kind || 'info';
    text = authNotice.text || '';
  } else if (accountChecking) {
    text = '正在验证登录状态…';
  }
  ui.authMsg.textContent = text;
  ui.authMsg.dataset.kind = kind;
  const showAccount = !!(accountToken && accountUsername);
  ui.accountBox.hidden = !showAccount;
  ui.accountName.textContent = showAccount ? accountUsername : '';
  ui.btnLogout.disabled = loggingOut;
}

function renderPair() {
  if (state.phase !== 'pairing' && !pairOverride) return;
  ui.btnPairBack.hidden = !(state.token && state.phase === 'hosts');
  if (state.phase === 'pairing' && state.notice) setPairMsg(state.notice.kind === 'error' ? 'error' : 'info', state.notice.text);
}

function renderHosts() {
  if (!ui.hostList) return;
  const platformLabel = CONTROLLER_PLATFORM_LABELS[state.platform] || state.platform || '—';
  const devices = formatDeviceList(state.hosts);
  const onlineCount = devices.filter((d) => d.online).length;
  ui.hostsSub.textContent = `${state.controllerName || '本机'} · ${platformLabel} · 共 ${devices.length} 台设备（${onlineCount} 台在线）`;

  let note = null;
  if (state.notice) note = { kind: state.notice.kind, text: state.notice.text };
  else if (state.lastClosed && state.phase === 'hosts') {
    const info = state.lastClosed.reason === 'user_closed' || state.lastClosed.reason === 'timeout' || state.lastClosed.reason === 'host_rejected' || state.lastClosed.reason === 'rejected';
    note = { kind: info ? 'info' : 'error', text: state.lastClosed.text };
  }
  ui.lastClosedNote.hidden = !note;
  if (note) {
    ui.lastClosedNote.textContent = note.text;
    ui.lastClosedNote.dataset.kind = note.kind === 'error' ? 'error' : 'info';
  }

  ui.hostsEmpty.hidden = devices.length > 0 || hostsLoading;
  ui.hostList.hidden = devices.length === 0;
  if (ui.btnAddHost) ui.btnAddHost.hidden = false;

  const sig = JSON.stringify(devices.map((h) => [h.device_id, h.name, h.platform, !!h.online, h.paired_at, h.source]));
  if (sig === hostsSig) return;
  hostsSig = sig;
  ui.hostList.textContent = '';
  for (const h of devices) ui.hostList.appendChild(hostRow(h));
}

function hostRow(h) {
  const card = document.createElement('div');
  card.className = `host-card ${h.online ? 'is-online' : 'is-offline'}`;
  card.setAttribute('role', 'listitem');
  card.dataset.deviceId = h.device_id;
  card.dataset.source = h.source;
  if (h.online) {
    card.dataset.action = 'connect';
    card.tabIndex = 0;
    card.title = '点击连接该设备';
  } else {
    card.setAttribute('aria-disabled', 'true');
  }

  const icon = document.createElement('div');
  icon.className = 'host-icon';
  icon.dataset.platform = h.platform || 'unknown';
  icon.setAttribute('aria-hidden', 'true');
  icon.textContent = h.platform === 'android_tv' ? 'TV' : h.platform === 'windows' ? 'PC' : h.platform === 'android' ? '手机' : h.platform === 'ios' ? 'iOS' : h.platform === 'web' ? 'Web' : '?';

  const main = document.createElement('div');
  main.className = 'host-main';
  const titleRow = document.createElement('div');
  titleRow.className = 'host-title-row';
  const name = document.createElement('div');
  name.className = 'host-name';
  name.textContent = h.name;
  const badge = document.createElement('span');
  badge.className = `badge ${h.badge.className}`;
  badge.textContent = h.badge.label;
  titleRow.append(name, badge);
  const meta = document.createElement('div');
  meta.className = 'host-meta';
  const dot = document.createElement('span');
  dot.className = 'dot';
  dot.dataset.state = h.online ? 'online' : 'offline';
  const metaText = document.createElement('span');
  metaText.className = 'host-meta-text';
  const paired = h.paired_at ? ` · 配对于 ${new Date(h.paired_at).toLocaleDateString()}` : '';
  metaText.textContent = `${hostPlatformLabel(h.platform)} · ${deviceStatusText(h)}${h.source === 'pairing' ? paired : ''}`;
  meta.append(dot, metaText);
  main.append(titleRow, meta);

  const actions = document.createElement('div');
  actions.className = 'host-actions';
  const connect = document.createElement('button');
  connect.type = 'button';
  connect.className = 'btn btn-primary';
  connect.dataset.action = 'connect';
  connect.textContent = h.online ? '连接' : '离线';
  connect.disabled = !h.online;
  connect.setAttribute('aria-label', h.online ? `连接 ${h.name}` : `${h.name} 当前离线`);
  actions.append(connect);
  if (canUnpairDevice(h)) {
    const unpair = document.createElement('button');
    unpair.type = 'button';
    unpair.className = 'btn btn-ghost';
    unpair.dataset.action = 'unpair';
    unpair.setAttribute('aria-label', `解除与 ${h.name} 的配对`);
    unpair.title = '解除配对';
    unpair.textContent = '解除配对';
    actions.append(unpair);
  }

  card.append(icon, main, actions);
  return card;
}

function renderSession() {
  const streaming = state.phase === 'streaming';
  const plan = planRef;
  const hostName = (state.host && state.host.name) || (state.desired && state.desired.hostName) || '主机';
  ui.sessHostName.textContent = hostName;
  const pill = streaming ? (plan.watchOnly ? ['仅观看', 'warn'] : ['已连接', 'ok']) : state.phase === 'reconnecting' ? ['重连中', 'warn'] : ['等待接受', 'warn'];
  ui.sessState.textContent = pill[0];
  ui.sessState.dataset.kind = pill[1];
  updateTransportBadge();

  const sm = selectStageMessage(state);
  ui.stageMsg.hidden = !sm;
  if (sm) {
    ui.stageMsgText.textContent = sm.text;
    ui.stageMsgSub.hidden = !sm.sub;
    ui.stageMsgSub.textContent = sm.sub || '';
    ui.stageMsg.dataset.kind = sm.kind || 'info';
  }

  const watch = streaming && plan.watchOnly;
  document.body.classList.toggle('watch-only', watch);
  ui.watchBanner.hidden = !watch;
  if (watch) {
    const missing = plan.missing.length ? `缺失通道：${plan.missing.join(' / ')}` : '';
    ui.watchBannerText.textContent = `该主机未开放任何输入通道（指针 / 按键 / 文字均不可用），当前为仅观看模式。${missing}`;
  }

  // Bottom dock (collapsible; watch-only sessions carry no controls at all)
  const canDock = streaming && !watch;
  ui.dock.hidden = !canDock || dockCollapsed;
  ui.dockFab.hidden = !(canDock && dockCollapsed);
  ui.stage.classList.toggle('no-dock', ui.dock.hidden);
  ui.textBar.hidden = !(streaming && textOpen && plan.canText);
  document.body.dataset.mode = mode;
  if (ui.desktopHint) ui.desktopHint.hidden = !(desktopMode && streaming);

  // Popover panels: at most one at a time, only while streaming.
  ui.popPad.hidden = !(streaming && activePop === 'pad');
  ui.popKeys.hidden = !(streaming && activePop === 'keys');
  ui.popTv.hidden = !(streaming && activePop === 'tv');
  ui.popMore.hidden = !(streaming && activePop === 'more');

  // Dock buttons: hide what this host/mode cannot use, highlight active tools.
  for (const b of ui.dock.querySelectorAll('button[data-act]')) {
    const act = b.dataset.act;
    if (act === 'pad' || act === 'tv') b.hidden = desktopMode;
    if (act === 'keys') b.hidden = !(plan.canKeys || plan.canText);
    let active = false;
    if (act === 'touch') active = mode === 'touch';
    else if (act === 'pad') active = mode === 'trackpad' || activePop === 'pad';
    else if (act === 'keys') active = activePop === 'keys' || textOpen;
    else if (act === 'tv') active = mode === 'tv' || activePop === 'tv';
    else if (act === 'more') active = activePop === 'more';
    else if (act === 'full') active = isFullscreenNow();
    b.classList.toggle('active', active);
  }

  if (ui.chkLiveCursor) ui.chkLiveCursor.checked = liveCursorOn;
  if (ui.chkAutoHide) ui.chkAutoHide.checked = autoHide;
  ui.btnCursorChip.setAttribute('aria-pressed', liveCursorOn ? 'true' : 'false');
  ui.cursorChipDot.classList.toggle('on', liveCursorOn);
  positionCursors();
  if (autoHide && streaming) noteActivity();

  // Mode tabs
  const modes = streaming ? input.allowedModes(plan, state.host && state.host.platform) : [];
  for (const btn of ui.modeSeg.querySelectorAll('button[data-mode]')) {
    const m = btn.dataset.mode;
    btn.hidden = desktopMode || !modes.includes(m);
    const active = m === mode;
    btn.classList.toggle('active', active);
    btn.setAttribute('aria-selected', active ? 'true' : 'false');
  }
  ui.modeSeg.hidden = desktopMode || modes.length === 0;

  // Modifier + edit keys (only when key injection is declared)
  ui.modRow.hidden = desktopMode || !plan.canKeys;
  ui.keyRow.hidden = !plan.canKeys;
  renderKeyRow(plan);
  ui.dpad.hidden = desktopMode || !plan.canKeys;
  for (const b of ui.dpad.querySelectorAll('[data-key]')) b.hidden = !plan.keys.includes(b.dataset.key);
  ui.trackpadRow.hidden = desktopMode || mode !== 'trackpad';

  // Trackpad buttons: disable what the host does not accept
  ui.btnLeft.disabled = !plan.canClick && !plan.canDownUp;
  ui.btnRight.disabled = !plan.canClick && !plan.canDownUp;
  ui.btnDouble.disabled = !plan.canClick;
  ui.btnScrollUp.disabled = !plan.canScroll;
  ui.btnScrollDown.disabled = !plan.canScroll;

  ui.btnKeyboard.hidden = !plan.canText;
  ui.btnKeyboard.setAttribute('aria-pressed', textOpen ? 'true' : 'false');
  ui.btnKeyboard.title = desktopMode ? '打开文字输入条（中文输入法）' : '打开文字输入条（软键盘 + 中文输入法）';
}

function renderKeyRow(plan) {
  const keys = plan.canKeys ? EDIT_KEY_ORDER.filter((k) => plan.keys.includes(k)) : [];
  const sig = keys.join(',');
  if (sig === keyRowSig) return;
  keyRowSig = sig;
  ui.keyRow.textContent = '';
  for (const code of keys) {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'btn key';
    b.dataset.key = code;
    b.textContent = KEY_LABELS[code] || code;
    ui.keyRow.appendChild(b);
  }
}

function renderSheet() {
  renderSessionCard();
  updateDeviceTable();
  if (sheetOpen) {
    updateStatsTable();
    renderLog();
  }
  ui.sheetNotice.hidden = !sheetNotice;
  if (sheetNotice) {
    ui.sheetNotice.textContent = sheetNotice.text;
    ui.sheetNotice.dataset.kind = sheetNotice.kind;
  }
}

function renderSessionCard() {
  const streaming = state.phase === 'streaming';
  ui.cardSession.hidden = !streaming;
  if (!streaming) return;
  const mc = selectModeControl(state);
  for (const b of ui.backendSeg.querySelectorAll('button[data-backend]')) {
    const m = b.dataset.backend;
    b.setAttribute('aria-pressed', m === mc.requested ? 'true' : 'false');
    b.disabled = !mc.enabled || !!mc.pending;
  }
  ui.btnModeGet.disabled = !mc.enabled || !!mc.pending;
  let info = `当前生效：${MODE_LABELS[mc.active] || mc.active}（请求：${MODE_LABELS[mc.requested] || mc.requested}）`;
  info += ` · root 可用：${mc.rootAvailable ? '是' : '否'}`;
  if (mc.fallbackReason) info += ` · 回退原因：${describeFallbackReason(mc.fallbackReason)}`;
  if (mc.pending) info += ` · 正在切换为「${MODE_LABELS[mc.pending] || mc.pending}」…`;
  if (!mc.enabled) info += ' · 主机禁止远程切换模式（remote_switch_allowed=false）';
  ui.backendInfo.textContent = info;

  const st = state.stream || {};
  const preset = st.preset || (state.desired && state.desired.preset) || 'balanced';
  if (ui.streamPreset.value !== preset) ui.streamPreset.value = PRESET_NAMES.includes(preset) ? preset : 'balanced';
  syncStreamCapControls();
  const eff = buildStreamSpec({ preset: PRESET_NAMES.includes(preset) ? preset : 'balanced', ...streamOverridesFromUi() });
  const parts = [];
  if (st.actual_fps != null) parts.push(`实际 ${st.actual_fps} fps`);
  if (st.fps != null) parts.push(`目标 ${st.fps} fps`);
  if (st.long_edge != null) parts.push(`长边 ${st.long_edge}`);
  if (st.quality != null) parts.push(`画质 ${st.quality}`);
  if (st.max_bitrate_kbps != null) parts.push(`码率上限 ${st.max_bitrate_kbps > 0 ? formatBitrate(st.max_bitrate_kbps) : '不限'}`);
  if (st.actual_kbps != null) parts.push(`实测码率 ${formatBitrate(st.actual_kbps)}`);
  if (st.adaptive != null) parts.push(`自适应 ${st.adaptive ? '开' : '关'}`);
  if (st.frame_seq != null) parts.push(`帧序 ${st.frame_seq}`);
  if (st.dropped != null) parts.push(`丢帧 ${st.dropped}`);
  const streamText = parts.length ? parts.join(' · ') : '主机尚未上报流状态（stream.state）';
  ui.streamInfo.textContent = `${streamText} · 下次应用：${eff.fps} fps / 长边 ${eff.long_edge} / 画质 ${eff.quality} / ${eff.max_bitrate_kbps > 0 ? formatBitrate(eff.max_bitrate_kbps) : '码率不限'}`;
  ui.btnStreamApply.disabled = !state.sessionId;
}

// ---------------------------------------------------------------------------
// Stream parameters (protocol v1.5: preset + fps + quality + bitrate)
// ---------------------------------------------------------------------------

function addOption(select, label, value) {
  const opt = document.createElement('option');
  opt.value = String(value);
  opt.textContent = label;
  select.appendChild(opt);
  return opt;
}

/** Populate the three override selects once at boot; "" = 跟随预设. */
function initStreamControls() {
  if (ui.streamFps) {
    ui.streamFps.textContent = '';
    addOption(ui.streamFps, '跟随预设', '');
    for (const fps of FPS_OPTIONS) addOption(ui.streamFps, `${fps} fps`, fps);
    const saved = lsGet(LS.fps);
    ui.streamFps.value = saved && FPS_OPTIONS.includes(Number(saved)) ? saved : '';
  }
  if (ui.streamQuality) {
    ui.streamQuality.textContent = '';
    addOption(ui.streamQuality, '跟随预设', '');
    for (const o of QUALITY_OPTIONS) addOption(ui.streamQuality, o.label, o.value);
    const saved = lsGet(LS.quality);
    ui.streamQuality.value = saved && QUALITY_OPTIONS.some((o) => String(o.value) === saved) ? saved : '';
  }
  if (ui.streamBitrate) {
    ui.streamBitrate.textContent = '';
    addOption(ui.streamBitrate, '跟随预设', '');
    for (const o of BITRATE_OPTIONS) addOption(ui.streamBitrate, o.label, o.value);
    const saved = lsGet(LS.bitrate);
    ui.streamBitrate.value = saved && BITRATE_OPTIONS.some((o) => String(o.value) === saved) ? saved : '';
  }
}

/** Explicit overrides chosen in the UI (absent key = follow preset). */
function streamOverridesFromUi() {
  const out = {};
  if (ui.streamFps && ui.streamFps.value !== '' && Number.isFinite(Number(ui.streamFps.value))) out.fps = Number(ui.streamFps.value);
  if (ui.streamQuality && ui.streamQuality.value !== '' && Number.isFinite(Number(ui.streamQuality.value))) out.quality = Number(ui.streamQuality.value);
  if (ui.streamBitrate && ui.streamBitrate.value !== '' && Number.isFinite(Number(ui.streamBitrate.value))) out.max_bitrate_kbps = Number(ui.streamBitrate.value);
  return out;
}

function hasStreamOverrides() {
  return Object.keys(streamOverridesFromUi()).length > 0;
}

/** Complete spec for the next configure: preset base + UI overrides, capped. */
function currentStreamSpec() {
  const preset = ui.streamPreset && PRESET_NAMES.includes(ui.streamPreset.value) ? ui.streamPreset.value : 'balanced';
  const spec = buildStreamSpec({ preset, ...streamOverridesFromUi() });
  const capFps = maxFpsFor(state.limits, state.caps);
  if (spec.fps > capFps) spec.fps = capFps;
  const capKbps = maxBitrateFor(state.limits);
  if (spec.max_bitrate_kbps > capKbps) spec.max_bitrate_kbps = capKbps;
  return spec;
}

/** Disable fps options above min(limits.max_stream_fps, host capture.max_fps). */
function syncStreamCapControls() {
  if (!ui.streamFps) return;
  const cap = maxFpsFor(state.limits, state.caps);
  for (const opt of ui.streamFps.querySelectorAll('option')) {
    if (opt.value === '') continue;
    const fps = Number(opt.value);
    opt.disabled = fps > cap;
    opt.textContent = fps > cap ? `${fps} fps（超出上限）` : `${fps} fps`;
  }
  if (ui.streamFps.value !== '' && Number(ui.streamFps.value) > cap) {
    ui.streamFps.value = '';
    lsDel(LS.fps);
  }
  if (ui.streamFpsNote) {
    const limited = cap < LIMITS.maxStreamFps;
    ui.streamFpsNote.hidden = !limited;
    ui.streamFpsNote.textContent = limited ? `被控端最高 ${cap} fps` : '';
  }
}

function updateDeviceTable() {
  setTable(ui.deviceTable, [
    ['本机名称', state.controllerName || '—'],
    ['平台', CONTROLLER_PLATFORM_LABELS[state.platform] || state.platform || '—'],
    ['控制端 ID', state.controllerId || '—'],
    ['中继地址', relayBase || location.origin],
    ['中继连接', selectLinkLabel(state)],
    ['凭据', state.token ? '已保存（仅本机 localStorage）' : '未配对'],
    ['配对主机数', String(state.hosts.length)],
  ]);
}

function updateStatsTable() {
  const s = stats.snapshot(nowMs());
  const m = selectStreamMeters(state);
  setTable(ui.statTable, [
    ['连接', selectLinkLabel(state) + (state.link === 'ready' ? `（RTT ${s.rttSamples ? Math.round(s.rttMs) + ' ms' : '—'}）` : '')],
    ['传输通道', transportLabel(transportState)],
    ['会话', state.sessionId || '—'],
    ['帧率', s.videoFrames ? `${s.videoFps} fps（rVFC）` : s.frames ? `${s.fps} fps` : '—'],
    ['实际 fps（主机）', m.actualFps != null ? `${m.actualFps} fps` : '—'],
    ['目标 fps', m.fps != null ? `${m.fps} fps` : '—'],
    ['画质', m.quality != null ? String(m.quality) : '—'],
    ['实测码率', m.actualKbps != null ? `${formatBitrate(m.actualKbps)}（${m.actualKbps} kbps）` : '—'],
    ['码率上限', m.maxBitrateKbps != null ? (m.maxBitrateKbps > 0 ? formatBitrate(m.maxBitrateKbps) : '不限') : '—'],
    ['长边', m.longEdge != null ? String(m.longEdge) : '—'],
    ['已接收帧', s.videoFrames ? `${s.videoFrames}（H.264）` : String(s.frames)],
    ['丢帧（序号缺口）', String(s.dropped)],
    ['乱序 / 重复', String(s.duplicates)],
    ['非法帧', String(s.invalid)],
    ['流量', s.bytes ? `${formatBytes(s.bytes)} · ${s.kbps} kbps` : '—'],
    ['最近帧大小', s.lastBytes ? formatBytes(s.lastBytes) : '—'],
    ['画面尺寸', s.videoWidth ? `${s.videoWidth}×${s.videoHeight}` : s.width ? `${s.width}×${s.height}` : '—'],
    ['解码耗时', s.decodeSamples ? `${s.decodeLastMs} ms（均值 ${s.decodeAvgMs} ms）` : '—'],
    ['重连尝试', String(state.reconnectAttempt || 0)],
  ]);
}

function updateHud() {
  const s = stats.snapshot(nowMs());
  const m = selectStreamMeters(state);
  const videoActive = s.videoFrames > 0;
  const shownFps = videoActive ? s.videoFps : s.fps;
  const parts = [transportLabel(transportState), `${shownFps} fps`];
  if (m.actualFps != null && !videoActive) parts.push(`主机 ${m.actualFps} fps`);
  if (m.actualKbps != null) parts.push(formatBitrate(m.actualKbps));
  if (!videoActive && m.quality != null) parts.push(`画质 ${m.quality}`);
  if (videoActive) {
    if (s.videoWidth) parts.push(`${s.videoWidth}×${s.videoHeight}`);
  } else {
    parts.push(formatBytes(s.lastBytes));
  }
  parts.push(s.rttSamples ? `${Math.round(s.rttMs)} ms` : '— ms');
  if (s.dropped > 0) parts.push(`丢 ${s.dropped}`);
  if (ui.hud) ui.hud.textContent = parts.join(' · ');
  if (sheetOpen) updateStatsTable();
}

function scheduleHud() {
  if (hudScheduled) return;
  hudScheduled = true;
  setTimeout(() => {
    hudScheduled = false;
    updateHud();
  }, 250);
}

// ---------------------------------------------------------------------------
// Capability report
// ---------------------------------------------------------------------------

async function renderCapabilities() {
  try {
    const runtime = await probeRuntime(features);
    capRows = buildCapabilityRows(features, runtime);
    const tb = ui.capTable.querySelector('tbody') || ui.capTable;
    tb.textContent = '';
    for (const r of capRows) {
      const tr = document.createElement('tr');
      const th = document.createElement('th');
      th.textContent = r.label;
      const td = document.createElement('td');
      td.textContent = r.value;
      td.dataset.state = r.state;
      tr.append(th, td);
      tb.appendChild(tr);
    }
  } catch (err) {
    log('能力探测失败：' + (err && err.message ? err.message : String(err)));
  }
}

// ---------------------------------------------------------------------------
// Relay account session (login / register / logout)
// ---------------------------------------------------------------------------

function setAuthNotice(kind, text) {
  authNotice = text ? { kind: kind || 'info', text } : null;
  renderAuth();
}

function setAuthTab(next) {
  if (authBusy || accountChecking) return;
  authTab = next === 'register' ? 'register' : 'login';
  authNotice = null;
  renderAuth();
  if (ui.authUsername && document.body.dataset.view === 'auth') ui.authUsername.focus();
}

function accountErrorText(err) {
  if (err instanceof ApiError) return err.detail || err.message;
  return err && err.message ? err.message : String(err);
}

function isAccountAuthError(err) {
  return err instanceof ApiError && err.status === 401 && (err.code === 'AUTH_REQUIRED' || err.code === 'AUTH_FAILED');
}

function clearAccountStorage() {
  accountToken = '';
  accountUsername = '';
  accountRole = 'user';
  accountUserId = '';
  adminOpen = false;
  adminLoaded = false;
  adminData = { overview: null, users: [], devices: [] };
  adminError = null;
  lsDel(LS.accountToken);
  lsDel(LS.accountUsername);
}

function applyAccountSession(res, fallbackUsername = '') {
  accountToken = res.user_token;
  accountUsername = typeof res.username === 'string' && res.username ? res.username : fallbackUsername;
  accountRole = 'user';
  accountUserId = typeof res.user_id === 'string' ? res.user_id : '';
  adminOpen = false;
  adminLoaded = false;
  adminData = { overview: null, users: [], devices: [] };
  adminError = null;
  lsSet(LS.accountToken, accountToken);
  lsSet(LS.accountUsername, accountUsername);
  accountReady = true;
  accountChecking = false;
  authBusy = false;
  authNotice = null;
}

/** GET /api/v1/auth/me → refresh role/user id (throws only on account-auth loss). */
async function refreshAccountProfile() {
  if (!accountToken) return;
  try {
    const me = await api.me(accountToken);
    if (typeof me.user_id === 'string' && me.user_id) accountUserId = me.user_id;
    if (typeof me.username === 'string' && me.username && me.username !== accountUsername) {
      accountUsername = me.username;
      lsSet(LS.accountUsername, accountUsername);
    }
    accountRole = me.role === 'admin' ? 'admin' : 'user';
  } catch (err) {
    if (isAccountAuthError(err)) throw err;
    log('获取账号信息失败：' + accountErrorText(err));
  }
}

async function onAuthSubmit(ev) {
  ev.preventDefault();
  if (authBusy || accountChecking) return;
  const username = ui.authUsername.value.trim();
  const password = ui.authPassword.value;
  if (!username) {
    setAuthNotice('error', '请输入用户名');
    ui.authUsername.focus();
    return;
  }
  if (!password) {
    setAuthNotice('error', '请输入密码');
    ui.authPassword.focus();
    return;
  }
  const register = authTab === 'register';
  const signupCode = ui.authSignupCode.value.trim();
  authBusy = true;
  authNotice = { kind: 'info', text: register ? '正在注册…' : '正在登录…' };
  renderAuth();
  try {
    const res = register ? await api.register(username, password, signupCode) : await api.login(username, password);
    applyAccountSession(res, username);
    ui.authPassword.value = '';
    ui.authSignupCode.value = '';
    ui.authInvite.open = false;
    log(`${register ? '注册并登录' : '登录'}成功：${accountUsername}`);
    showToast(register ? '注册成功，已登录' : '登录成功', 'info', 1800);
    render();
    try {
      await refreshAccountProfile();
    } catch {
      /* profile is best-effort; the token itself is valid */
    }
    render();
    await refreshHosts();
    if (state.token) startSocket();
    render();
  } catch (err) {
    authBusy = false;
    const msg = accountErrorText(err);
    authNotice = { kind: 'error', text: msg };
    log(`${register ? '注册' : '登录'}失败：${msg}`);
    renderAuth();
  }
}

function handleAccountAuthLost(text) {
  clearAccountStorage();
  clearIdentityStorage();
  adminOpen = false;
  if (ws) {
    ws.destroy();
    ws = null;
  }
  reconnect.cancel();
  stopPing();
  stopSessionLocal();
  dispatch({ type: 'logout' });
  accountReady = true;
  accountChecking = false;
  authBusy = false;
  authTab = 'login';
  setPairMsg('', '');
  authNotice = { kind: 'error', text: text || '登录已失效，请重新登录' };
  render();
  log('账号登录已失效：' + (text || '请重新登录'));
}

async function resolveAccountAtBoot() {
  const storedToken = lsGet(LS.accountToken) || '';
  const storedUsername = lsGet(LS.accountUsername) || '';
  if (!storedToken) {
    accountReady = true;
    return;
  }
  accountChecking = true;
  try {
    const me = await api.me(storedToken);
    accountToken = storedToken;
    accountUsername = typeof me.username === 'string' && me.username ? me.username : storedUsername;
    accountUserId = typeof me.user_id === 'string' ? me.user_id : '';
    accountRole = me.role === 'admin' ? 'admin' : 'user';
    if (accountUsername && accountUsername !== storedUsername) lsSet(LS.accountUsername, accountUsername);
    accountReady = true;
  } catch (err) {
    if (isAccountAuthError(err)) {
      clearAccountStorage();
      accountReady = true;
      authTab = 'login';
      authNotice = { kind: 'error', text: '登录已失效，请重新登录' };
      log('存储的账号登录已失效，请重新登录');
    } else {
      // Relay unreachable: keep the stored session so the app still opens;
      // the claim / API calls will surface the network error if it persists.
      accountToken = storedToken;
      accountUsername = storedUsername;
      accountReady = true;
      log('无法验证账号登录状态（' + accountErrorText(err) + '），继续使用本机保存的凭据');
    }
  } finally {
    accountChecking = false;
  }
}

async function onLogout() {
  if (loggingOut) return;
  loggingOut = true;
  ui.btnLogout.disabled = true;
  const token = accountToken;
  if (state.phase === 'streaming' && state.sessionId && ws && ws.ready) {
    try {
      ws.send(sessionCloseEnvelope(state.sessionId, 'user_closed', `c${++msgSeq}`));
    } catch {
      /* best effort */
    }
  }
  reconnect.cancel();
  stopPing();
  if (ws) {
    ws.destroy();
    ws = null;
  }
  stopSessionLocal();
  dispatch({ type: 'logout' });
  closeSheet();
  clearAccountStorage();
  clearIdentityStorage();
  pairOverride = false;
  adminOpen = false;
  accountReady = true;
  accountChecking = false;
  authBusy = false;
  authTab = 'login';
  authNotice = null;
  ui.authPassword.value = '';
  ui.authSignupCode.value = '';
  loggingOut = false;
  log('已退出登录');
  render();
  if (token) {
    try {
      await api.logout(token);
    } catch {
      /* network errors are ignored: local credentials are already cleared */
    }
  }
}

// ---------------------------------------------------------------------------
// Pairing & hosts
// ---------------------------------------------------------------------------

function showPairView() {
  pairOverride = true;
  render();
}

function clearIdentityStorage() {
  lsDel(LS.token);
  postNative({ op: 'token.set', value: '' });
  lsDel(LS.id);
  lsDel(LS.platform);
}

async function onPairSubmit(ev) {
  ev.preventDefault();
  if (pairBusy) return;
  const code = ui.pairCode.value.trim();
  if (!pairingCodeValid(code)) {
    setPairMsg('error', '请输入 6 位数字配对码（主机端“控制端 / 配对”页面显示）');
    ui.pairCode.focus();
    return;
  }
  let name = ui.ctlName.value.trim();
  if (!name) {
    name = defaultControllerName();
    ui.ctlName.value = name;
  }
  if (!controllerNameValid(name)) {
    setPairMsg('error', '设备名称需为 1–64 个字符，且不含控制字符');
    ui.ctlName.focus();
    return;
  }
  const platform = controllerPlatform(navigator.userAgent || '', hasNativeBridge());
  pairBusy = true;
  ui.btnPair.disabled = true;
  setPairMsg('info', '正在配对…');
  try {
    const res = await api.claim(code, { name, platform }, accountToken);
    lsSet(LS.token, res.controller_token);
    postNative({ op: 'token.set', value: res.controller_token });
    lsSet(LS.id, res.controller_id);
    lsSet(LS.platform, platform);
    lsSet(LS.name, name);
    pairBusy = false;
    ui.btnPair.disabled = false;
    ui.pairCode.value = '';
    pairOverride = false;
    log(`配对成功：${name} → ${res.host ? res.host.name : '主机'}（${res.host ? hostPlatformLabel(res.host.platform) : ''}）`);
    dispatch({ type: 'pairing.ok', token: res.controller_token, controllerId: res.controller_id, platform, controllerName: name });
    setPairMsg('', '');
    startSocket();
    refreshHosts();
    showToast('配对成功', 'info', 2000);
  } catch (err) {
    pairBusy = false;
    ui.btnPair.disabled = false;
    if (isAccountAuthError(err)) {
      handleAccountAuthLost('登录已失效，请重新登录');
      return;
    }
    const msg = err instanceof ApiError ? err.message : '配对失败：' + (err && err.message ? err.message : String(err));
    setPairMsg('error', msg);
    log('配对失败：' + msg);
    if (err instanceof ApiError && ['PAIR_CODE_USED', 'PAIR_CODE_EXPIRED', 'PAIR_CODE_NOT_FOUND', 'PAIR_CODE_INVALID', 'PAIR_ATTEMPTS_EXCEEDED'].includes(err.code)) ui.pairCode.value = '';
  }
}

function saveControllerIdentity({ controllerId, token, platform, name }) {
  lsSet(LS.token, token);
  postNative({ op: 'token.set', value: token });
  lsSet(LS.id, controllerId);
  lsSet(LS.platform, platform);
  lsSet(LS.name, name);
  dispatch({ type: 'config.loaded', token, controllerId, platform, controllerName: name, relayBase });
}

/**
 * Ensure the logged-in account has a web controller token, then return the
 * full device list (paired + same-account). Reuses an existing token when
 * GET /controller/pairings succeeds; on 401/403 (or no token) mints one via
 * POST /controller/session and replaces the stored credential.
 * Returns null when the account session itself is invalid (auth lost).
 */
async function ensureAccountController() {
  if (!accountToken) return [];
  if (state.token) {
    try {
      return await api.listDevices(state.token);
    } catch (err) {
      if (!(err instanceof ApiError) || (err.status !== 401 && err.status !== 403)) throw err;
      log('控制端凭据已失效，正在为账号重新绑定网页控制端…');
    }
  }
  const name = state.controllerName || lsGet(LS.name) || defaultControllerName();
  let res;
  try {
    res = await api.controllerSession(accountToken, name, 'web', state.controllerId);
  } catch (err) {
    if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
      handleAccountAuthLost('登录已失效，请重新登录');
      return null;
    }
    throw err;
  }
  saveControllerIdentity({ controllerId: res.controller_id, token: res.controller_token, platform: 'web', name });
  log('已为账号创建网页控制端凭据：' + name);
  return await api.listDevices(res.controller_token);
}

async function refreshHosts() {
  if (hostsLoading || !accountToken) return;
  hostsLoading = true;
  try {
    const hosts = await ensureAccountController();
    if (hosts === null) return; // account auth lost, login view is showing
    dispatch({ type: 'hosts.loaded', hosts });
  } catch (err) {
    notify('无法获取设备列表：' + (err instanceof ApiError ? err.detail || err.message : err && err.message ? err.message : String(err)), 'error');
  } finally {
    hostsLoading = false;
  }
}

function handleAuthLost() {
  clearIdentityStorage();
  if (ws) {
    ws.destroy();
    ws = null;
  }
  reconnect.cancel();
  stopPing();
  stopSessionLocal();
  dispatch({ type: 'ws.closed', code: 4002, name: 'AUTH_FAILED', text: '凭据已失效，请重新配对', retry: false, clearToken: true });
  render();
  if (accountToken) {
    refreshHosts().then(() => {
      if (state.token && !ws) startSocket();
    });
  }
}

function connectHost(host) {
  if (state.phase !== 'hosts' || !state.token) return;
  const saved = lsGet(LS.preset);
  const preset = saved && PRESET_NAMES.includes(saved) ? saved : 'balanced';
  if (!canConnectDevice(host)) {
    showToast(`「${host.name}」当前离线，暂时无法连接`, 'info', 2200);
    return;
  }
  dispatch({ type: 'session.request', hostDeviceId: host.device_id, hostName: host.name, hostPlatform: host.platform, preset });
  if (ws && ws.ready) sendSessionRequest(state.desired);
  else {
    reconnect.cancel();
    startSocket();
  }
}

async function unpairHost(host) {
  if (!canUnpairDevice(host)) return;
  if (!window.confirm(`解除与「${host.name}」的配对？解除后需要重新输入配对码才能控制该主机。`)) return;
  try {
    await api.deletePairing(state.token, host.device_id);
    log('已解除配对：' + host.name);
    showToast(`已解除与「${host.name}」的配对`, 'info', 2200);
    refreshHosts();
  } catch (err) {
    if (err instanceof ApiError && (err.status === 401 || err.code === 'AUTH_FAILED')) {
      handleAuthLost();
      return;
    }
    notify('解除配对失败：' + (err && err.message ? err.message : String(err)), 'error');
  }
}

// ---------------------------------------------------------------------------
// Relay socket lifecycle
// ---------------------------------------------------------------------------

function startSocket() {
  if (!state.token || !state.controllerId) return;
  if (ws) return;
  reconnect.cancel();
  const client = {
    name: state.controllerName || defaultControllerName(),
    platform: state.platform || controllerPlatform(navigator.userAgent || '', hasNativeBridge()),
    version: CLIENT_VERSION,
  };
  const hello = helloEnvelope({ controllerId: state.controllerId, token: state.token, client });
  dispatch({ type: 'ws.connecting' });
  let clientRef = null;
  clientRef = createRelayClient({
    url: wsUrlFor(relayBase || location.origin),
    hello,
    helloTimeoutMs: (state.limits && state.limits.hello_timeout_ms) || LIMITS.helloTimeoutMs,
    onOpen: () => dispatch({ type: 'ws.open' }),
    onHello: (m) => onHelloOk(m),
    onMessage: (m) => onServerMessage(m),
    onBinary: (u8) => onBinaryFrame(u8),
    onClose: (info) => onSocketClosed(info, clientRef),
  });
  ws = clientRef;
  ws.start();
}

function onHelloOk(msg) {
  const p = msg.payload || {};
  reconnect.reset();
  dispatch({ type: 'ws.hello.ok', limits: p.limits || null });
  log('已连接中继并完成身份验证');
  startPing();
  if (state.phase === 'requesting' && state.desired) sendSessionRequest(state.desired);
  else if (state.phase === 'hosts') refreshHosts();
}

function scheduleReconnect() {
  if (!state.token || ws || reconnect.scheduled) return;
  const delay = reconnect.next();
  const gen = reconnect.generation;
  dispatch({ type: 'reconnect.scheduled' });
  const h = setTimeout(() => {
    if (gen !== reconnect.generation) return;
    reconnect.setTimer(null);
    startSocket();
  }, delay);
  reconnect.setTimer(h);
  log(`将在 ${delay} ms 后重连中继（第 ${state.reconnectAttempt} 次）`);
}

function onSocketClosed(info, clientRef) {
  if (clientRef !== ws) return;
  ws = null;
  stopPing();
  stopP2P();
  clearRequestTimer();
  pendingRequest = null;
  const code = info && typeof info.code === 'number' ? info.code : 1006;
  if (info && info.local) return;
  const d = describeClose(code);
  log(`中继连接断开：${code} ${d.name} — ${d.text}`);
  const wasActive = state.phase === 'streaming' || state.phase === 'requesting';
  if (wasActive) stopSessionLocal();
  if (d.clearToken) clearIdentityStorage();
  dispatch({ type: 'ws.closed', code, name: d.name, text: d.text, retry: d.retry, clearToken: !!d.clearToken });
  if (wasActive && !d.retry) showToast(d.text, 'error', 3000);
  if (state.token && d.retry) scheduleReconnect();
}

function startPing() {
  stopPing();
  const hb = (state.limits && state.limits.heartbeat_interval_ms) || LIMITS.heartbeatIntervalMs;
  const iv = Math.max(3000, Math.min(10000, Math.floor(hb / 2)));
  pingTimer = setInterval(() => {
    if (ws && ws.ready) ws.send(pingEnvelope(`p${++msgSeq}`, Date.now()));
  }, iv);
}

function stopPing() {
  if (pingTimer) {
    clearInterval(pingTimer);
    pingTimer = null;
  }
}

// ---------------------------------------------------------------------------
// Session request / close
// ---------------------------------------------------------------------------

function clearRequestTimer() {
  if (requestTimer) {
    clearTimeout(requestTimer);
    requestTimer = null;
  }
}

function sendSessionRequest(desired) {
  if (!desired || !ws || !ws.ready || state.phase !== 'requesting') return;
  const id = `r${++msgSeq}`;
  pendingRequest = { id, hostDeviceId: desired.hostDeviceId, preset: desired.preset, at: Date.now() };
  ws.send(sessionRequestEnvelope(desired.hostDeviceId, desired.preset, id));
  log(`→ session.request → ${desired.hostName || desired.hostDeviceId}（画质 ${desired.preset}）`);
  clearRequestTimer();
  requestTimer = setTimeout(() => {
    requestTimer = null;
    if (state.phase === 'requesting' && pendingRequest && pendingRequest.id === id) {
      pendingRequest = null;
      dispatch({ type: 'request.failed', code: 'INVITE_TIMEOUT', text: '主机未在 30 秒内响应' });
      showToast('主机未在 30 秒内响应', 'error', 3000);
    }
  }, 32000);
}

function endSession(reason = 'user_closed') {
  if (state.phase === 'requesting') {
    pendingRequest = null;
    clearRequestTimer();
    dispatch({ type: 'session.cancel' });
    log('已取消连接请求');
    return;
  }
  if (state.phase !== 'streaming' && state.phase !== 'reconnecting') return;
  if (state.phase === 'streaming' && state.sessionId && ws && ws.ready) {
    if (ending) return;
    ending = true;
    ui.btnEndSession.disabled = true;
    ws.send(sessionCloseEnvelope(state.sessionId, reason, `c${++msgSeq}`));
    log(`→ session.close（${reason}）`);
    clearTimeout(endingTimer);
    endingTimer = setTimeout(() => {
      endingTimer = null;
      if (ending) finishSessionClosed(reason, null);
    }, 4000);
    return;
  }
  finishSessionClosed(reason, null);
}

function stopSessionLocal() {
  stopP2P();
  clearRequestTimer();
  pendingRequest = null;
  clearTimeout(endingTimer);
  endingTimer = null;
  ending = false;
  if (ui.btnEndSession) ui.btnEndSession.disabled = false;
  releaseWakeLock();
  resetTextBar();
  resetGestures();
  mode = 'touch';
  frameDims = { w: 0, h: 0 };
  if (lastBitmap && typeof lastBitmap.close === 'function') lastBitmap.close();
  lastBitmap = null;
  lastImg = null;
  queuedFrame = null;
  clearCanvas();
  stats.reset();
  pendingInputs.clear();
  pendingIds.clear();
  pacer.reset();
  clearTimeout(pendingModeTimer);
  pendingModeTimer = null;
  wheelAcc.reset();
  liveCursor = { x: 0.5, y: 0.5, visible: true, shape: 'arrow', at: 0 };
  activePop = null;
  dockCollapsed = false;
  stopAutoHide();
}

function finishSessionClosed(reason, detail) {
  ending = false;
  if (ui.btnEndSession) ui.btnEndSession.disabled = false;
  clearTimeout(endingTimer);
  endingTimer = null;
  stopSessionLocal();
  dispatch({ type: 'session.closed', reason, detail });
  const text = describeClosedReason(reason, detail);
  const kind = reason === 'user_closed' ? 'info' : 'warn';
  log(`会话结束：${reason}（${text}）`);
  showToast(text, kind, 3000);
  refreshHosts();
}

function applyPlanFromState() {
  const plan = selectInputPlan(state);
  const hostPlatform = state.host && state.host.platform;
  const modes = input.allowedModes(plan, hostPlatform);
  const saved = lsGet(LS.mode);
  mode = desktopMode ? 'touch' : saved && modes.includes(saved) ? saved : input.defaultModeFor(plan, hostPlatform);
  if (!modes.includes(mode)) mode = modes[0] || 'touch';
  sticky = { ctrl: false, alt: false, shift: false, meta: false };
  rightArmed = false;
  cursor = { x: 0.5, y: 0.5 };
  liveCursor = { x: 0.5, y: 0.5, visible: true, shape: 'arrow', at: 0 };
  activePop = null;
  dockCollapsed = false;
  stopAutoHide();
  resetTextBar();
  resetGestures();
  frameDims = { w: 0, h: 0 };
  pacer.reset();
  pendingInputs.clear();
  stats.reset();
  wheelAcc.reset();
  syncCanvas();
}

function onSessionOpened(msg) {
  const p = msg.payload && typeof msg.payload === 'object' ? msg.payload : {};
  const sid = typeof msg.session_id === 'string' ? msg.session_id : '';
  clearRequestTimer();
  if (state.phase !== 'requesting') {
    // Late accept (user cancelled / unpaired / page was hidden): never enter
    // streaming — close the relay session immediately.
    if (sid && ws && ws.ready) ws.send(sessionCloseEnvelope(sid, 'user_closed', `c${++msgSeq}`));
    log('收到迟到的 session.opened，已自动关闭');
    return;
  }
  pendingRequest = null;
  const caps = p.capabilities && typeof p.capabilities === 'object' ? p.capabilities : {};
  const host = p.host && typeof p.host === 'object' ? p.host : { name: (state.desired && state.desired.hostName) || '主机', platform: (state.desired && state.desired.hostPlatform) || '' };
  stats.reset();
  dispatch({ type: 'session.opened', sessionId: sid, host, controller: p.controller || null, capabilities: caps, stream: p.stream || null });
  applyPlanFromState();
  acquireWakeLock();
  render();
  startP2P(sid, caps);
  if (hasStreamOverrides()) {
    // Saved fps / quality / bitrate overrides from a previous session: the
    // session opened with the preset base, so re-apply the complete spec.
    sendStreamConfigure(`已按你的设置请求流参数：${describeStreamSpec(currentStreamSpec())}`);
  }
  const capsBrief = JSON.stringify(caps.input || {}).slice(0, 140);
  log(`会话已建立：${host.name || '主机'}（${hostPlatformLabel(host.platform)}）· 输入能力 ${capsBrief}`);
  if (selectInputPlan(state).watchOnly) showToast('主机未开放任何输入通道，当前为仅观看', 'warn', 3000);
}

function onSessionClosed(msg) {
  const p = msg.payload && typeof msg.payload === 'object' ? msg.payload : {};
  const reason = typeof p.reason === 'string' ? p.reason : 'unknown';
  const detail = typeof p.detail === 'string' ? p.detail : null;
  const sid = typeof msg.session_id === 'string' ? msg.session_id : '';
  const relevant = state.phase === 'streaming' || state.phase === 'requesting' || state.phase === 'reconnecting' || (state.sessionId && sid === state.sessionId);
  if (!relevant) {
    log('忽略过期的 session.closed：' + reason);
    return;
  }
  finishSessionClosed(reason, detail);
}

function describeModeState(p) {
  const x = p && typeof p === 'object' ? p : {};
  let s = `当前生效 ${MODE_LABELS[x.active] || x.active || '—'}（请求 ${MODE_LABELS[x.requested] || x.requested || '—'}）`;
  if (x.fallback_reason) s += `，回退原因：${describeFallbackReason(x.fallback_reason)}`;
  return s;
}

function onServerMessage(msg) {
  if (!msg || typeof msg.type !== 'string') return;
  switch (msg.type) {
    case 'hello.ok':
      return; // handled in onHello
    case 'pong': {
      const echo = msg.payload && typeof msg.payload.echo === 'number' ? msg.payload.echo : null;
      if (echo !== null) {
        stats.onRtt(Math.max(0, Date.now() - echo));
        updateHud();
      }
      return;
    }
    case 'error':
      return handleError(msg);
    case 'session.opened':
      return onSessionOpened(msg);
    case 'session.closed':
      return onSessionClosed(msg);
    case 'p2p.answer':
    case 'p2p.ice':
    case 'p2p.failed': {
      if (state.phase !== 'streaming' || !p2p) return;
      if (msg.session_id && msg.session_id !== state.sessionId) return;
      p2p.handleSignal(msg);
      return;
    }
    case 'mode.state': {
      if (state.phase === 'streaming' && (!msg.session_id || msg.session_id === state.sessionId)) {
        clearTimeout(pendingModeTimer);
        pendingModeTimer = null;
        dispatch({ type: 'mode.state', payload: msg.payload || {} });
        log('← mode.state：' + describeModeState(msg.payload));
      }
      return;
    }
    case 'stream.state': {
      if (state.phase === 'streaming' && (!msg.session_id || msg.session_id === state.sessionId)) {
        dispatch({ type: 'stream.state', payload: msg.payload || {} });
      }
      return;
    }
    case 'cursor.state': {
      if (state.phase === 'streaming' && (!msg.session_id || msg.session_id === state.sessionId)) {
        applyLiveCursor(msg.payload);
      }
      return;
    }
    case '__invalid__':
      log('收到无法解析的控制帧：' + (msg.payload && msg.payload.error));
      return;
    default:
      log('← 未处理的消息类型：' + msg.type);
  }
}

function handleError(msg) {
  const p = msg.payload && typeof msg.payload === 'object' ? msg.payload : {};
  const code = typeof p.code === 'string' ? p.code : 'INTERNAL_ERROR';
  const detail = typeof p.message === 'string' ? p.message : '';
  const ref = typeof p.ref === 'string' ? p.ref : '';
  const text = describeError(code, detail);
  log(`← error ${code}${ref ? ' ref=' + ref : ''}：${text}`);

  if (ref === 'h-1') {
    dispatch({ type: 'notice', kind: 'error', text });
    return;
  }
  if (pendingRequest && ref === pendingRequest.id) {
    clearRequestTimer();
    pendingRequest = null;
    dispatch({ type: 'request.failed', code, text });
    showToast(text, 'error', 3000);
    return;
  }
  if (ref && pendingInputs.has(ref)) {
    pendingInputs.delete(ref);
    if (code === 'RATE_LIMITED') toastThrottled('操作过于频繁，部分输入已被中继限流', 'warn');
    else if (code === 'UNSUPPORTED_ACTION' || code === 'ACTION_FAILED' || code === 'FORBIDDEN') toastThrottled('主机拒绝输入：' + text, 'error');
    else toastThrottled('输入错误：' + text, 'error');
    return;
  }
  if (ref && pendingIds.has(ref)) {
    const kind = pendingIds.get(ref);
    pendingIds.delete(ref);
    if (kind === 'mode') {
      clearTimeout(pendingModeTimer);
      pendingModeTimer = null;
      dispatch({ type: 'mode.request', mode: null });
      setSheetNotice('error', '模式切换失败：' + text);
    } else if (kind === 'stream') {
      setSheetNotice('error', '画质切换失败：' + text);
    } else if (kind === 'modeget') {
      setSheetNotice('error', '查询模式失败：' + text);
    } else {
      toastThrottled(text, 'error');
    }
    return;
  }
  toastThrottled(text, code === 'RATE_LIMITED' ? 'warn' : 'error');
  log('未匹配 ref 的错误帧：' + text);
}

// ---------------------------------------------------------------------------
// Frame rendering (JPEG → canvas, letterboxed, latest-frame-wins)
// ---------------------------------------------------------------------------

function clearCanvas() {
  const ctx = ui.screen.getContext('2d');
  if (ctx) {
    ctx.fillStyle = '#000';
    ctx.fillRect(0, 0, ui.screen.width, ui.screen.height);
  }
}

const view = { cssW: 0, cssH: 0, dpr: 1 };

function syncCanvas() {
  const rect = ui.stage.getBoundingClientRect();
  const dpr = Math.min(window.devicePixelRatio || 1, 3);
  view.cssW = Math.max(1, rect.width);
  view.cssH = Math.max(1, rect.height);
  view.dpr = dpr;
  const bw = Math.max(1, Math.round(rect.width * dpr));
  const bh = Math.max(1, Math.round(rect.height * dpr));
  if (ui.screen.width !== bw || ui.screen.height !== bh) {
    ui.screen.width = bw;
    ui.screen.height = bh;
    redrawLast();
  }
  positionCursors();
}

function drawSource(src, sw, sh) {
  const ctx = ui.screen.getContext('2d');
  if (!ctx) return;
  const cw = ui.screen.width;
  const ch = ui.screen.height;
  ctx.fillStyle = '#000';
  ctx.fillRect(0, 0, cw, ch);
  if (!sw || !sh) return;
  const r = computeContainRect(cw, ch, sw, sh);
  ctx.imageSmoothingEnabled = true;
  ctx.imageSmoothingQuality = 'medium';
  ctx.drawImage(src, r.x, r.y, r.w, r.h);
}

function redrawLast() {
  if (lastBitmap) drawSource(lastBitmap, frameDims.w || lastBitmap.width, frameDims.h || lastBitmap.height);
  else if (lastImg) drawSource(lastImg, frameDims.w || lastImg.naturalWidth, frameDims.h || lastImg.naturalHeight);
  else clearCanvas();
}

// ---------------------------------------------------------------------------
// P2P transport (PROTOCOL.md §10): WebRTC DataChannel carries video frames
// only. Control/input always stays on the WS relay; any P2P failure falls
// back to WS relay frames without touching the session.
// ---------------------------------------------------------------------------

function updateTransportBadge() {
  if (!ui.transportBadge) return;
  ui.transportBadge.textContent = transportLabel(transportState);
  ui.transportBadge.dataset.state = transportState;
  ui.transportBadge.dataset.kind =
    transportState === P2P_STATES.CONNECTED
      ? 'ok'
      : transportState === P2P_STATES.CONNECTING
        ? 'warn'
        : 'info';
}

function setTransportState(next) {
  transportState =
    next === P2P_STATES.CONNECTING || next === P2P_STATES.CONNECTED ? next : P2P_STATES.RELAY;
  updateTransportBadge();
  if (sheetOpen) updateStatsTable();
}

function stopP2P() {
  const p = p2p;
  p2p = null;
  hideRemoteVideo();
  if (p) {
    try {
      p.close();
    } catch {
      /* ignore */
    }
  }
  setTransportState(P2P_STATES.RELAY);
}

function hideRemoteVideo() {
  const v = ui.remoteVideo;
  if (!v) return;
  if (videoFrameCb != null && typeof v.cancelVideoFrameCallback === 'function') {
    try {
      v.cancelVideoFrameCallback(videoFrameCb);
    } catch {
      /* ignore */
    }
  }
  videoFrameCb = null;
  v.hidden = true;
  try {
    v.srcObject = null;
  } catch {
    /* ignore */
  }
}

function startVideoFrameStats(v) {
  if (typeof v.requestVideoFrameCallback !== 'function') return;
  const tick = (now, meta) => {
    if (ui.remoteVideo !== v || v.hidden) return;
    stats.onVideoFrame(Number.isFinite(now) ? now : nowMs(), meta);
    scheduleHud();
    videoFrameCb = v.requestVideoFrameCallback(tick);
  };
  videoFrameCb = v.requestVideoFrameCallback(tick);
}

function attachRemoteVideo(track) {
  const v = ui.remoteVideo;
  if (!v || !track) return;
  if (videoFrameCb != null && typeof v.cancelVideoFrameCallback === 'function') {
    try {
      v.cancelVideoFrameCallback(videoFrameCb);
    } catch {
      /* ignore */
    }
  }
  videoFrameCb = null;
  try {
    v.srcObject = new MediaStream([track]);
    v.hidden = false;
    const p = typeof v.play === 'function' ? v.play() : null;
    if (p && typeof p.catch === 'function') p.catch(() => {});
    startVideoFrameStats(v);
    log('P2P 视频轨道已就绪，切换到 H.264 解码');
  } catch (err) {
    log('视频轨道挂载失败：' + (err && err.message ? err.message : String(err)));
  }
}

function startP2P(sid, caps) {
  stopP2P();
  if (!sid || !shouldAttemptP2P(caps)) {
    log('P2P：主机未声明 p2p 或浏览器不支持 WebRTC，继续走中继');
    return;
  }
  let client = null;
  client = createP2P({
    sessionId: sid,
    sendSignal: (type, payload) => {
      if (!ws || !ws.ready) return;
      ws.send(buildP2PEnvelope(type, sid, payload, `p2p-${++msgSeq}`));
    },
    onFrame: (buf) => {
      if (state.phase !== 'streaming') return;
      onBinaryFrame(new Uint8Array(buf));
    },
    onVideoTrack: (track) => {
      if (p2p !== client || state.phase !== 'streaming') return;
      attachRemoteVideo(track);
    },
    onState: (st, detail) => {
      if (p2p !== client) return;
      const prev = transportState;
      setTransportState(st);
      if (st !== P2P_STATES.CONNECTED) hideRemoteVideo();
      if (st === prev) return;
      if (st === P2P_STATES.CONNECTING) log('P2P：已发起直连（8 秒内未建立则回退中继）');
      else if (st === P2P_STATES.CONNECTED) log('P2P 直连已建立，视频帧改走 DataChannel');
      else if (prev !== P2P_STATES.RELAY) {
        log(`P2P 未建立（${(detail && detail.reason) || 'unknown'}），继续使用中继`);
      }
    },
  });
  p2p = client;
  Promise.resolve(client.start(sid))
    .then((ok) => {
      if (p2p === client && ok) log('→ p2p.offer 已发送（等待主机 answer）');
    })
    .catch(() => {});
}

function onBinaryFrame(u8) {
  if (state.phase !== 'streaming') return;
  const r = parseFrame(u8);
  if (!r.ok) {
    stats.onInvalid();
    log('丢弃非法帧：' + r.error);
    return;
  }
  const h = r.header;
  stats.onFrame(h.seq, h.totalBytes, nowMs());
  stats.onFrameSize(h.width, h.height);
  const dimsChanged = frameDims.w !== h.width || frameDims.h !== h.height;
  frameDims.w = h.width;
  frameDims.h = h.height;
  if (dimsChanged) positionCursors();
  // Latest-frame-wins: the decoder is slower than the network; never queue.
  queuedFrame = { bytes: r.jpeg.slice(), w: h.width, h: h.height };
  if (!decoding) pumpDecode();
  scheduleHud();
}

async function pumpDecode() {
  if (decoding) return;
  decoding = true;
  try {
    while (queuedFrame) {
      const f = queuedFrame;
      queuedFrame = null;
      const t0 = nowMs();
      try {
        const blob = new Blob([f.bytes], { type: 'image/jpeg' });
        if (typeof createImageBitmap === 'function') {
          const bmp = await createImageBitmap(blob);
          const prev = lastBitmap;
          lastBitmap = bmp;
          lastImg = null;
          if (prev && typeof prev.close === 'function') prev.close();
          drawSource(bmp, f.w, f.h);
        } else {
          const url = URL.createObjectURL(blob);
          try {
            const img = new Image();
            img.src = url;
            if (typeof img.decode === 'function') await img.decode();
            else
              await new Promise((res, rej) => {
                img.onload = res;
                img.onerror = () => rej(new Error('decode failed'));
              });
            lastImg = img;
            lastBitmap = null;
            drawSource(img, f.w, f.h);
          } finally {
            URL.revokeObjectURL(url);
          }
        }
        stats.onDecode(nowMs() - t0);
      } catch (err) {
        stats.onInvalid();
        log('帧解码失败：' + (err && err.message ? err.message : String(err)));
      }
    }
  } finally {
    decoding = false;
  }
}

// ---------------------------------------------------------------------------
// Input plumbing: capability gate + validation + pacing + ids
// ---------------------------------------------------------------------------

function actionAllowedByPlan(a, plan) {
  switch (a.kind) {
    case 'pointer.move':
      return plan.pointer.includes('move');
    case 'pointer.click':
      return plan.pointer.includes('click');
    case 'pointer.down':
      return plan.pointer.includes('down');
    case 'pointer.up':
      return plan.pointer.includes('up');
    case 'pointer.scroll':
      return plan.pointer.includes('scroll');
    case 'pointer.drag':
      return plan.pointer.includes('drag');
    case 'key':
      return plan.canKeys && plan.keys.includes(a.code);
    case 'text':
      return plan.canText;
    default:
      return false;
  }
}

function sendInput(action, attempt = 0) {
  if (!action) return false;
  if (state.phase !== 'streaming' || ending || !ws || !ws.ready || !state.sessionId) return false;
  const plan = planRef;
  if (!plan || !actionAllowedByPlan(action, plan)) return false; // never send undeclared input
  if (plan.watchOnly) return false; // watch-only sessions never send input
  const invalid = input.validateAction(action);
  if (invalid) {
    log('拒绝发送非法动作：' + invalid);
    return false;
  }
  if (!pacer.allow(nowMs())) {
    if (action.kind === 'pointer.move') return false;
    if (attempt < 3) {
      setTimeout(() => sendInput(action, attempt + 1), 25);
      return false;
    }
    return false;
  }
  const id = `i${++msgSeq}`;
  const ok = ws.send(inputEnvelope(state.sessionId, action, id));
  if (ok) {
    pendingInputs.set(id, { kind: action.kind, at: Date.now() });
    if (pendingInputs.size > 64) pendingInputs.delete(pendingInputs.keys().next().value);
  }
  return ok;
}

// ---------------------------------------------------------------------------
// Canvas geometry & gestures
// ---------------------------------------------------------------------------

function contentRect() {
  const r = ui.stage.getBoundingClientRect();
  const fw = frameDims.w || 16;
  const fh = frameDims.h || 9;
  const c = computeContainRect(r.width, r.height, fw, fh);
  return { x: r.left + c.x, y: r.top + c.y, w: c.w, h: c.h };
}

function eventPoint(ev) {
  return normalizePoint(ev.clientX, ev.clientY, contentRect());
}

/** Remote frame rectangle in stage-local CSS px (same contain math as canvas). */
function stageLocalRect() {
  const r = ui.stage.getBoundingClientRect();
  const c = computeContainRect(r.width, r.height, frameDims.w || 16, frameDims.h || 9);
  return { x: c.x, y: c.y, w: c.w, h: c.h };
}

function positionCursorEl(el, useEl, sprite, x, y) {
  if (!el) return;
  const r = stageLocalRect();
  const px = r.x + x * r.w;
  const py = r.y + y * r.h;
  el.style.transform = `translate3d(${px.toFixed(1)}px, ${py.toFixed(1)}px, 0)`;
  if (useEl) {
    const href = `#cur-${sprite}`;
    if (useEl.getAttribute('href') !== href) useEl.setAttribute('href', href);
  }
}

/** Reposition / show / hide the live-host and virtual cursors. */
function positionCursors() {
  const streaming = state.phase === 'streaming';
  const showLive = streaming && liveCursorOn && liveCursor.visible;
  if (ui.liveCursor) {
    ui.liveCursor.hidden = !showLive;
    if (showLive) positionCursorEl(ui.liveCursor, ui.liveCursorUse, CURSOR_SPRITES[liveCursor.shape] || 'arrow', liveCursor.x, liveCursor.y);
  }
  const showVirtual = streaming && mode === 'trackpad';
  if (ui.virtualCursor) {
    ui.virtualCursor.hidden = !showVirtual;
    if (showVirtual) positionCursorEl(ui.virtualCursor, ui.virtualCursorUse, 'arrow', cursor.x, cursor.y);
  }
}

function applyLiveCursor(payload) {
  const p = payload && typeof payload === 'object' ? payload : {};
  const x = typeof p.x === 'number' && Number.isFinite(p.x) ? Math.min(1, Math.max(0, p.x)) : liveCursor.x;
  const y = typeof p.y === 'number' && Number.isFinite(p.y) ? Math.min(1, Math.max(0, p.y)) : liveCursor.y;
  const shape = typeof p.shape === 'string' && CURSOR_SHAPES.includes(p.shape) ? p.shape : 'arrow';
  liveCursor = { x, y, visible: p.visible !== false, shape, at: nowMs() };
  positionCursors();
}

function noteActivity() {
  if (!autoHide || state.phase !== 'streaming') return;
  clearTimeout(autoHideTimer);
  autoHideTimer = setTimeout(() => {
    autoHideTimer = null;
    if (!autoHide || state.phase !== 'streaming') return;
    if (!dockCollapsed || activePop) {
      activePop = null;
      dockCollapsed = true;
      render();
    }
  }, AUTO_HIDE_MS);
}

function stopAutoHide() {
  clearTimeout(autoHideTimer);
  autoHideTimer = null;
}

function centroid() {
  let sx = 0;
  let sy = 0;
  let n = 0;
  for (const p of g.active.values()) {
    sx += p.cx;
    sy += p.cy;
    n += 1;
  }
  return n ? { cx: sx / n, cy: sy / n } : null;
}

const g = {
  active: new Map(), // pointerId → {cx, cy}
  mode: 'idle', // idle | pending | down | drag | moved | scroll | pad1 | pad-scroll
  start: null, // touch: {pt, cx, cy, t0} | pad: {ox, oy, lx, ly, t0}
  downSent: false,
  longPressTimer: null,
  longPressFired: false,
  moved: false,
  scroll: null,
  tapTimer: null,
  lastTap: null,
  lastMoveAt: 0,
  suppressUntil: 0,
};

let cursorMoveTimer = null;
let pendingMove = null;
let mouseMoveTimer = null;

/** Trailing throttle (~MOVE_THROTTLE_MS) for desktop mouse moves. */
function queuePointerMove(pt) {
  if (!pt || !planRef || !planRef.canMove || planRef.watchOnly) return;
  pendingMove = pt;
  const wait = input.MOVE_THROTTLE_MS - (nowMs() - g.lastMoveAt);
  if (wait <= 0) flushPointerMove();
  else if (!mouseMoveTimer) {
    mouseMoveTimer = setTimeout(() => {
      mouseMoveTimer = null;
      flushPointerMove();
    }, wait);
  }
}

function flushPointerMove() {
  if (!pendingMove) return;
  const pt = pendingMove;
  pendingMove = null;
  if (state.phase !== 'streaming' || !planRef || planRef.watchOnly || !planRef.canMove) return;
  g.lastMoveAt = nowMs();
  sendInput(input.makeMove(pt.x, pt.y));
}

function resetGestures() {
  clearTimeout(g.longPressTimer);
  g.longPressTimer = null;
  clearTimeout(mouseMoveTimer);
  mouseMoveTimer = null;
  pendingMove = null;
  clearTimeout(g.tapTimer);
  g.tapTimer = null;
  clearTimeout(cursorMoveTimer);
  cursorMoveTimer = null;
  g.active.clear();
  g.mode = 'idle';
  g.start = null;
  g.downSent = false;
  g.longPressFired = false;
  g.moved = false;
  g.scroll = null;
  g.lastTap = null;
  g.lastMoveAt = 0;
  g.suppressUntil = 0;
  mouse = null;
}

function emitTap(pt) {
  if (!planRef) return;
  if (planRef.canClick) {
    sendInput(input.makeClick(pt.x, pt.y, { button: 'left', count: 1 }));
  } else if (planRef.canDownUp) {
    sendInput(input.makeDown(pt.x, pt.y, 'left'));
    sendInput(input.makeUp(pt.x, pt.y, 'left'));
  } else if (planRef.canDrag) {
    sendInput(input.makeDrag(pt.x, pt.y, pt.x, pt.y, 60));
  }
}

function scheduleTap(pt) {
  const now = nowMs();
  if (g.lastTap && now - g.lastTap.t <= input.DOUBLE_TAP_MS && Math.hypot(pt.x - g.lastTap.x, pt.y - g.lastTap.y) < 0.04) {
    clearTimeout(g.tapTimer);
    g.tapTimer = null;
    g.lastTap = null;
    if (planRef && planRef.canClick) sendInput(input.makeClick(pt.x, pt.y, { button: 'left', count: 2 }));
    else emitTap(pt);
    return;
  }
  g.lastTap = { t: now, x: pt.x, y: pt.y };
  clearTimeout(g.tapTimer);
  g.tapTimer = setTimeout(() => {
    g.tapTimer = null;
    const t = g.lastTap;
    g.lastTap = null;
    if (t && state.phase === 'streaming') emitTap(t);
  }, input.DOUBLE_TAP_MS);
}

function clickCursor(button = 'left', count = 1) {
  if (!planRef) return;
  if (planRef.canClick) {
    sendInput(input.makeClick(cursor.x, cursor.y, { button, count }));
  } else if (planRef.canDownUp && button === 'left' && count === 1) {
    sendInput(input.makeDown(cursor.x, cursor.y, 'left'));
    sendInput(input.makeUp(cursor.x, cursor.y, 'left'));
  }
}

function moveCursorThrottled() {
  const t = nowMs();
  const dt = t - g.lastMoveAt;
  if (dt >= input.MOVE_THROTTLE_MS) {
    g.lastMoveAt = t;
    sendInput(input.makeMove(cursor.x, cursor.y));
  } else if (!cursorMoveTimer) {
    cursorMoveTimer = setTimeout(() => {
      cursorMoveTimer = null;
      g.lastMoveAt = nowMs();
      sendInput(input.makeMove(cursor.x, cursor.y));
    }, input.MOVE_THROTTLE_MS - dt);
  }
}

// --- touch / TV mode -------------------------------------------------------

function onTouchDown(ev) {
  if (g.active.size === 1) {
    const pt = eventPoint(ev);
    if (!pt) return;
    g.mode = 'pending';
    g.start = { pt, cx: ev.clientX, cy: ev.clientY, t0: nowMs() };
    g.moved = false;
    g.longPressFired = false;
    g.downSent = false;
    clearTimeout(g.longPressTimer);
    g.longPressTimer = setTimeout(() => {
      g.longPressTimer = null;
      if (g.mode === 'pending' && !g.moved && g.active.size === 1) g.longPressFired = true;
    }, input.LONG_PRESS_MS);
  } else if (g.active.size === 2 && (g.mode === 'pending' || g.mode === 'down')) {
    clearTimeout(g.longPressTimer);
    g.longPressTimer = null;
    if (g.downSent && g.start) {
      sendInput(input.makeUp(g.start.pt.x, g.start.pt.y, 'left'));
      g.downSent = false;
    }
    g.mode = 'scroll';
    const c = centroid();
    const anchor = (c && normalizePoint(c.cx, c.cy, contentRect())) || { x: 0.5, y: 0.5 };
    g.scroll = { cx: c.cx, cy: c.cy, anchor, acc: input.createScrollAccumulator() };
    g.start = null;
  }
}

function moveTouch(ev) {
  const t = nowMs();
  if (t - g.lastMoveAt < input.MOVE_THROTTLE_MS) return;
  const pt = eventPoint(ev);
  if (!pt) return;
  g.lastMoveAt = t;
  sendInput(input.makeMove(pt.x, pt.y));
}

function onTouchMove(ev) {
  if (g.mode === 'scroll' && g.scroll) {
    if (g.active.size < 2) return;
    const c = centroid();
    if (!c) return;
    const dx = c.cx - g.scroll.cx;
    const dy = c.cy - g.scroll.cy;
    g.scroll.cx = c.cx;
    g.scroll.cy = c.cy;
    const out = g.scroll.acc.fromFinger(dx, dy);
    if (out.dx || out.dy) sendInput(input.makeScroll(g.scroll.anchor.x, g.scroll.anchor.y, out.dx, out.dy));
    return;
  }
  if (g.mode === 'pending' && g.start) {
    const dist = Math.hypot(ev.clientX - g.start.cx, ev.clientY - g.start.cy);
    if (dist > input.TAP_SLOP_PX) {
      g.moved = true;
      clearTimeout(g.longPressTimer);
      g.longPressTimer = null;
      if (planRef.canDownUp) {
        g.mode = 'down';
        g.downSent = true;
        sendInput(input.makeDown(g.start.pt.x, g.start.pt.y, 'left'));
        g.lastMoveAt = 0;
        moveTouch(ev);
      } else if (planRef.canDrag) {
        g.mode = 'drag';
      } else {
        g.mode = 'moved';
      }
    }
    return;
  }
  if (g.mode === 'down') moveTouch(ev);
}

function onTouchUp(ev) {
  const start = g.start;
  const now = nowMs();
  const pt = eventPoint(ev);
  if (g.mode === 'down') {
    if (pt) sendInput(input.makeUp(pt.x, pt.y, 'left'));
    g.mode = 'idle';
    g.start = null;
    g.downSent = false;
    return;
  }
  if (g.mode === 'drag' && start && pt) {
    const dur = Math.round(Math.min(3000, Math.max(50, now - start.t0)));
    sendInput(input.makeDrag(start.pt.x, start.pt.y, pt.x, pt.y, dur));
    g.mode = 'idle';
    g.start = null;
    return;
  }
  if (g.mode === 'pending' && start) {
    g.mode = 'idle';
    g.start = null;
    if (now < g.suppressUntil) return;
    const p = pt || start.pt;
    if (g.longPressFired) {
      g.longPressFired = false;
      if (planRef && planRef.canClick) sendInput(input.makeClick(p.x, p.y, { button: 'right' }));
      return;
    }
    scheduleTap(p);
    return;
  }
  g.mode = 'idle';
  g.start = null;
}

// --- trackpad mode ---------------------------------------------------------

function padDown(ev) {
  clearTimeout(g.longPressTimer);
  g.longPressTimer = null;
  if (g.active.size === 1) {
    g.mode = 'pad1';
    g.start = { ox: ev.clientX, oy: ev.clientY, lx: ev.clientX, ly: ev.clientY, t0: nowMs() };
    g.moved = false;
  } else if (g.active.size === 2) {
    g.mode = 'pad-scroll';
    const c = centroid();
    g.scroll = { cx: c.cx, cy: c.cy, anchor: { x: cursor.x, y: cursor.y }, acc: input.createScrollAccumulator() };
    g.start = null;
  }
}

function padMove(ev) {
  if (g.mode === 'pad-scroll' && g.scroll) {
    if (g.active.size < 2) return;
    const c = centroid();
    if (!c) return;
    const dx = c.cx - g.scroll.cx;
    const dy = c.cy - g.scroll.cy;
    g.scroll.cx = c.cx;
    g.scroll.cy = c.cy;
    const out = g.scroll.acc.fromFinger(dx, dy);
    if (out.dx || out.dy) sendInput(input.makeScroll(g.scroll.anchor.x, g.scroll.anchor.y, out.dx, out.dy));
    return;
  }
  if (g.mode !== 'pad1' || !g.start) return;
  const r = contentRect();
  if (!r.w || !r.h) return;
  if (Math.hypot(ev.clientX - g.start.ox, ev.clientY - g.start.oy) > input.TAP_SLOP_PX) g.moved = true;
  const dx = ev.clientX - g.start.lx;
  const dy = ev.clientY - g.start.ly;
  g.start.lx = ev.clientX;
  g.start.ly = ev.clientY;
  if (!dx && !dy) return;
  // Relative movement: finger travel over the stage → normalized cursor delta.
  const gain = 1.5;
  const nx = input.clamp01(cursor.x + (dx / r.w) * gain);
  const ny = input.clamp01(cursor.y + (dy / r.h) * gain);
  if (nx === cursor.x && ny === cursor.y) return;
  cursor.x = nx;
  cursor.y = ny;
  moveCursorThrottled();
}

function padUp(ev) {
  if (g.mode === 'pad-scroll') {
    if (g.active.size < 2) {
      g.mode = 'idle';
      g.scroll = null;
      g.suppressUntil = nowMs() + 250;
    }
    return;
  }
  if (g.mode === 'pad1' && g.active.size === 0 && g.start) {
    const dur = nowMs() - g.start.t0;
    const moved = g.moved;
    g.mode = 'idle';
    g.start = null;
    g.moved = false;
    if (nowMs() < g.suppressUntil) return;
    if (!moved && dur < 450) clickCursor(ev.button === 2 ? 'right' : 'left', 1);
  }
}

// --- pointer entry points --------------------------------------------------

let mouse = null; // {pt, ox, oy, t0, moved, downSent, isDrag}

function onCanvasPointerDown(ev) {
  if (state.phase !== 'streaming' || !planRef || !planRef.canPointer) return;
  noteActivity();
  if (activePop) {
    // First tap on the remote picture just dismisses the open panel.
    activePop = null;
    render();
    ev.preventDefault();
    return;
  }
  if (ev.pointerType === 'mouse') {
    if (mode === 'trackpad') {
      if (ev.button === 2) {
        ev.preventDefault();
        clickCursor('right');
        return;
      }
      if (ev.button !== 0) return;
    } else {
      onMouseDown(ev);
      return;
    }
  }
  ev.preventDefault();
  try {
    ui.screen.setPointerCapture(ev.pointerId);
  } catch {
    /* ignore */
  }
  g.active.set(ev.pointerId, { cx: ev.clientX, cy: ev.clientY });
  if (mode === 'trackpad') padDown(ev);
  else onTouchDown(ev);
}

function onCanvasPointerMove(ev) {
  if (state.phase !== 'streaming' || !planRef || !planRef.canPointer) return;
  if (ev.pointerType === 'mouse') {
    if (mode === 'trackpad') {
      if (g.active.has(ev.pointerId)) {
        const p = g.active.get(ev.pointerId);
        p.cx = ev.clientX;
        p.cy = ev.clientY;
        padMove(ev);
      }
      return;
    }
    onMouseMove(ev);
    return;
  }
  const p = g.active.get(ev.pointerId);
  if (!p) return;
  p.cx = ev.clientX;
  p.cy = ev.clientY;
  if (mode === 'trackpad') padMove(ev);
  else onTouchMove(ev);
}

function onCanvasPointerUp(ev) {
  if (ev.pointerType === 'mouse') {
    if (mode === 'trackpad') {
      if (!g.active.has(ev.pointerId)) return;
      g.active.delete(ev.pointerId);
      padUp(ev);
      return;
    }
    onMouseUp(ev);
    return;
  }
  if (!g.active.has(ev.pointerId)) return;
  g.active.delete(ev.pointerId);
  if (mode === 'trackpad') {
    padUp(ev);
    return;
  }
  if (g.mode === 'scroll') {
    if (g.active.size < 2) {
      g.mode = 'idle';
      g.scroll = null;
      g.suppressUntil = nowMs() + 250;
    }
    return;
  }
  if (g.active.size > 0) return; // wait for the remaining fingers
  clearTimeout(g.longPressTimer);
  g.longPressTimer = null;
  onTouchUp(ev);
}

function onCanvasPointerCancel(ev) {
  if (ev.pointerType === 'mouse') {
    if (mouse) mouse = null;
    return;
  }
  const had = g.active.delete(ev.pointerId);
  if (!had) return;
  if (g.mode === 'down' && g.start && g.downSent) {
    sendInput(input.makeUp(g.start.pt.x, g.start.pt.y, 'left'));
  }
  if (g.active.size === 0) {
    clearTimeout(g.longPressTimer);
    g.longPressTimer = null;
    g.mode = 'idle';
    g.start = null;
    g.scroll = null;
    g.downSent = false;
    g.longPressFired = false;
  }
}

function onMouseDown(ev) {
  const pt = eventPoint(ev);
  if (ev.button === 2) {
    ev.preventDefault();
    if (pt && planRef.canClick) sendInput(input.makeClick(pt.x, pt.y, { button: 'right' }));
    return;
  }
  if (ev.button !== 0 || !pt) return;
  ev.preventDefault();
  mouse = { pt, ox: ev.clientX, oy: ev.clientY, t0: nowMs(), moved: false, downSent: false, isDrag: false, detail: Math.max(1, Number(ev.detail) || 1) };
  g.lastMoveAt = 0;
  try {
    ui.screen.setPointerCapture(ev.pointerId);
  } catch {
    /* ignore */
  }
}

function onMouseMove(ev) {
  const pt = eventPoint(ev);
  if (!pt) return;
  if (!mouse) {
    // Hover: desktop hosts see the pointer move even without a button.
    queuePointerMove(pt);
    return;
  }
  if (!mouse.moved && Math.hypot(ev.clientX - mouse.ox, ev.clientY - mouse.oy) > 4) {
    mouse.moved = true;
    if (planRef.canDownUp) {
      mouse.downSent = true;
      sendInput(input.makeDown(mouse.pt.x, mouse.pt.y, 'left'));
    } else if (planRef.canDrag) {
      mouse.isDrag = true;
    }
  }
  if (mouse.downSent) {
    queuePointerMove(pt);
  }
}

function onMouseUp(ev) {
  if (ev.button !== 0 || !mouse) return;
  const m = mouse;
  mouse = null;
  const pt = eventPoint(ev);
  if (m.isDrag && pt) {
    const dur = Math.round(Math.min(3000, Math.max(50, nowMs() - m.t0)));
    sendInput(input.makeDrag(m.pt.x, m.pt.y, pt.x, pt.y, dur));
  } else if (m.downSent) {
    if (pt) sendInput(input.makeUp(pt.x, pt.y, 'left'));
  } else {
    const p = pt || m.pt;
    const count = m.detail >= 2 ? 2 : 1;
    sendInput(input.makeClick(p.x, p.y, { button: 'left', count }));
  }
}

function onCanvasWheel(ev) {
  if (state.phase !== 'streaming' || !planRef || !planRef.canPointer || !planRef.canScroll) return;
  ev.preventDefault();
  const scale = input.wheelUnitScale(ev.deltaMode, ui.stage.clientHeight || 800);
  const out = wheelAcc.fromWheel(ev.deltaX, ev.deltaY, scale);
  if (!out.dx && !out.dy) return;
  const anchor = mode === 'trackpad' ? { x: cursor.x, y: cursor.y } : eventPoint(ev) || { x: 0.5, y: 0.5 };
  sendInput(input.makeScroll(anchor.x, anchor.y, out.dx, out.dy));
}

// ---------------------------------------------------------------------------
// Keyboard: hardware keys, sticky modifiers, on-screen keys, text bar
// ---------------------------------------------------------------------------

function isTypingTarget(t) {
  if (!t || !t.tagName) return false;
  return t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT' || t.isContentEditable === true;
}

function renderSticky() {
  for (const b of ui.modRow.querySelectorAll('[data-mod]')) {
    const on = !!sticky[b.dataset.mod];
    b.setAttribute('aria-pressed', on ? 'true' : 'false');
    b.classList.toggle('active', on);
  }
}

function toggleSticky(mod) {
  if (!(mod in sticky)) return;
  sticky[mod] = !sticky[mod];
  renderSticky();
}

function clearSticky() {
  let any = false;
  for (const k of Object.keys(sticky)) {
    if (sticky[k]) {
      sticky[k] = false;
      any = true;
    }
  }
  if (any) renderSticky();
}

function pressKey(code) {
  if (!planRef || !planRef.canKeys || !planRef.keys.includes(code)) return;
  sendInput(input.makeKey(code, { action: 'press', modifiers: input.modifierCodesFor(sticky) }));
  clearSticky();
}

let shortcutHintAt = 0;
function hintShortcutOnce() {
  const t = nowMs();
  if (t - shortcutHintAt < 4000) return;
  shortcutHintAt = t;
  toastThrottled('协议 v1 暂不支持 Ctrl/⌘/Alt + 字母组合键；文字请用「⌨ 文字 / 键盘输入」发送', 'info');
}

const BROWSER_KEYS = new Set(['F5', 'F11', 'F12']);

function onKeyDown(ev) {
  if (state.phase !== 'streaming' || !planRef) return;
  if (isTypingTarget(ev.target)) return;
  if (ev.isComposing || ev.keyCode === 229) return;
  if (!planRef.canKeys && !planRef.canText) return;

  if (desktopMode) {
    // Browser shortcuts stay with the browser (refresh / devtools / fullscreen).
    if (BROWSER_KEYS.has(ev.code) || BROWSER_KEYS.has(ev.key)) return;
    const resolved = planRef.canKeys ? input.resolveKeyEvent(ev, planRef.keys, { action: 'down', sticky }) : null;
    if (resolved) {
      if (BROWSER_KEYS.has(resolved.code)) return;
      ev.preventDefault();
      if (ev.repeat) return;
      sendInput(input.makeKey(resolved.code, { action: resolved.action, modifiers: resolved.modifiers }));
      clearSticky();
      return;
    }
    // Unsupported key code: fall back to text for printable characters.
    if (planRef.canText) {
      const ch = input.printableFromKey(ev.key, ev);
      if (ch) {
        const clean = input.sanitizeText(ch);
        if (clean) {
          ev.preventDefault();
          if (ev.repeat) return;
          sendInput({ kind: 'text', text: clean });
        }
      }
    }
    return;
  }

  const code = planRef.canKeys ? input.resolveKeyCode(ev.key, planRef.keys) : null;
  const hasMod = ev.ctrlKey || ev.metaKey || ev.altKey;

  if (code) {
    ev.preventDefault();
    if (ev.repeat) return;
    const mods = input.mergeModifiers(input.modifiersFromEvent(ev), sticky);
    sendInput(input.makeKey(code, { action: 'down', modifiers: mods }));
    clearSticky();
    return;
  }
  if (hasMod) {
    const ch = input.printableFromKey(ev.key, ev);
    if (ch) hintShortcutOnce();
    return;
  }
  if (planRef.canText) {
    const ch = input.printableFromKey(ev.key, ev);
    if (ch) {
      const clean = input.sanitizeText(ch);
      if (clean) {
        ev.preventDefault();
        if (ev.repeat) return;
        sendInput({ kind: 'text', text: clean });
      }
    }
  }
}

function onKeyUp(ev) {
  if (state.phase !== 'streaming' || !planRef || !planRef.canKeys) return;
  if (isTypingTarget(ev.target)) return;
  if (desktopMode) {
    if (BROWSER_KEYS.has(ev.code) || BROWSER_KEYS.has(ev.key)) return;
    const resolved = input.resolveKeyEvent(ev, planRef.keys, { action: 'up', sticky });
    if (!resolved) return;
    ev.preventDefault();
    sendInput(input.makeKey(resolved.code, { action: 'up', modifiers: resolved.modifiers }));
    return;
  }
  const code = input.resolveKeyCode(ev.key, planRef.keys);
  if (!code) return;
  ev.preventDefault();
  sendInput(input.makeKey(code, { action: 'up' }));
}

// --- text bar --------------------------------------------------------------

let textOpen = false;
let composing = false;
let textPrev = '';

function setCaretEnd() {
  try {
    const n = ui.textInput.value.length;
    ui.textInput.setSelectionRange(n, n);
  } catch {
    /* ignore */
  }
}

function resetTextBar() {
  textPrev = '';
  composing = false;
  textOpen = false;
  if (ui.textInput) ui.textInput.value = input.withSentinel('');
  if (ui.textBar) ui.textBar.hidden = true;
  if (ui.btnKeyboard) ui.btnKeyboard.setAttribute('aria-pressed', 'false');
}

function openTextBar() {
  if (!planRef || !planRef.canText || state.phase !== 'streaming') return;
  textOpen = true;
  ui.textBar.hidden = false;
  ui.btnKeyboard.setAttribute('aria-pressed', 'true');
  ui.textInput.value = input.withSentinel(textPrev);
  ui.textInput.focus({ preventScroll: true });
  setCaretEnd();
}

function closeTextBar() {
  textOpen = false;
  if (ui.textInput) ui.textInput.blur();
  if (ui.textBar) ui.textBar.hidden = true;
  if (ui.btnKeyboard) ui.btnKeyboard.setAttribute('aria-pressed', 'false');
}

function applyTextEdit() {
  if (!planRef || !planRef.canText) return;
  let val = ui.textInput.value;
  if (!val.startsWith(input.TEXT_SENTINEL)) {
    val = input.withSentinel(val);
    ui.textInput.value = val;
    setCaretEnd();
  }
  const next = input.stripSentinel(val);
  const diff = input.textDiff(textPrev, next, { canBackspace: planRef.canBackspace });
  if (diff.unsupported) {
    toastThrottled('主机不支持退格键，只能追加文字；已还原输入框', 'info');
    ui.textInput.value = input.withSentinel(textPrev);
    setCaretEnd();
    return;
  }
  for (const a of diff.actions) sendInput(a);
  textPrev = diff.value;
  if (ui.textInput.value !== input.withSentinel(textPrev)) {
    ui.textInput.value = input.withSentinel(textPrev);
    setCaretEnd();
  }
}

function sendEnter() {
  if (!planRef) return;
  if (planRef.canKeys && planRef.keys.includes('Enter')) {
    pressKey('Enter');
    return;
  }
  if (planRef.canText) {
    // Text-only host: a newline is sent as a one-off text action. It is kept
    // out of the diff model (an <input> cannot hold '\n'); acceptable for MVP.
    sendInput({ kind: 'text', text: '\n' });
  }
}

// ---------------------------------------------------------------------------
// Sheet (settings / stats / logs)
// ---------------------------------------------------------------------------

function openSheet() {
  sheetOpen = true;
  document.body.classList.add('sheet-open');
  ui.sheet.classList.add('open');
  ui.sheet.inert = false;
  ui.sheet.setAttribute('aria-hidden', 'false');
  ui.sheetBackdrop.hidden = false;
  ui.sheetBackdrop.setAttribute('aria-hidden', 'false');
  renderSheet();
  if (!sheetStatsTimer) {
    sheetStatsTimer = setInterval(() => {
      if (!sheetOpen) return;
      updateStatsTable();
      updateHud();
    }, 500);
  }
}

function closeSheet() {
  sheetOpen = false;
  document.body.classList.remove('sheet-open');
  ui.sheet.classList.remove('open');
  ui.sheet.inert = true;
  ui.sheet.setAttribute('aria-hidden', 'true');
  ui.sheetBackdrop.hidden = true;
  ui.sheetBackdrop.setAttribute('aria-hidden', 'true');
  if (sheetStatsTimer) {
    clearInterval(sheetStatsTimer);
    sheetStatsTimer = null;
  }
}

function onBackendClick(ev) {
  const btn = ev.target.closest('button[data-backend]');
  if (!btn) return;
  if (state.phase !== 'streaming' || !state.sessionId) return;
  const mc = selectModeControl(state);
  if (!mc.enabled) {
    setSheetNotice('warn', '主机禁止远程切换模式（remote_switch_allowed=false）');
    return;
  }
  if (mc.pending) return;
  const m = btn.dataset.backend;
  if (!BACKEND_MODES.includes(m)) return;
  const id = `m${++msgSeq}`;
  if (!ws || !ws.ready || !ws.send(modeSetEnvelope(state.sessionId, m, id))) {
    setSheetNotice('error', '中继未连接，无法切换模式');
    return;
  }
  pendingIds.set(id, 'mode');
  dispatch({ type: 'mode.request', mode: m });
  clearTimeout(pendingModeTimer);
  pendingModeTimer = setTimeout(() => {
    pendingModeTimer = null;
    if (state.pendingMode) {
      dispatch({ type: 'mode.request', mode: null });
      setSheetNotice('warn', '主机未响应模式切换请求（5 秒超时）');
    }
  }, 5000);
  setSheetNotice('info', `已请求主机切换到「${MODE_LABELS[m]}」模式，等待主机确认…`);
  log(`→ mode.set ${m}`);
}

function onModeGet() {
  if (state.phase !== 'streaming' || !state.sessionId) return;
  const id = `m${++msgSeq}`;
  if (!ws || !ws.ready || !ws.send(modeGetEnvelope(state.sessionId, id))) {
    setSheetNotice('error', '中继未连接');
    return;
  }
  pendingIds.set(id, 'modeget');
  setSheetNotice('info', '已请求主机上报当前模式…');
}

/**
 * Send the COMPLETE stream spec (preset + fps + long_edge + quality +
 * max_bitrate_kbps). The relay rebases every configure on `preset`, so an
 * omitted field would snap back to the preset value.
 */
function sendStreamConfigure(notice) {
  if (state.phase !== 'streaming' || !state.sessionId) return false;
  const spec = currentStreamSpec();
  const id = `s${++msgSeq}`;
  if (!ws || !ws.ready || !ws.send(streamConfigureEnvelope(state.sessionId, spec, id))) {
    setSheetNotice('error', '中继未连接');
    return false;
  }
  pendingIds.set(id, 'stream');
  lsSet(LS.preset, spec.preset);
  if (notice) setSheetNotice('info', notice);
  log(`→ stream.configure ${JSON.stringify(spec)}`);
  return true;
}

function onStreamApply() {
  const preset = ui.streamPreset.value;
  if (!PRESET_NAMES.includes(preset)) return;
  const spec = currentStreamSpec();
  if (!sendStreamConfigure(`已请求主机应用：${describeStreamSpec(spec)}（下次连接将沿用）`)) return;
}

/** fps/quality/bitrate selects: persist the choice and configure immediately. */
function onStreamOverrideChange(kind) {
  if (kind === 'fps' && ui.streamFps) {
    if (ui.streamFps.value === '') lsDel(LS.fps);
    else lsSet(LS.fps, ui.streamFps.value);
  } else if (kind === 'quality' && ui.streamQuality) {
    if (ui.streamQuality.value === '') lsDel(LS.quality);
    else lsSet(LS.quality, ui.streamQuality.value);
  } else if (kind === 'bitrate' && ui.streamBitrate) {
    if (ui.streamBitrate.value === '') lsDel(LS.bitrate);
    else lsSet(LS.bitrate, ui.streamBitrate.value);
  }
  if (state.phase !== 'streaming') return;
  sendStreamConfigure(`已请求主机应用：${describeStreamSpec(currentStreamSpec())}`);
}

function onApplyRelay() {
  const raw = ui.relayUrl.value.trim();
  const resolved = normalizeRelayBase(raw, location.origin);
  if (!resolved.ok) {
    setSheetNotice('error', '中继地址无效：' + resolved.error);
    return;
  }
  if (raw === '') lsDel(LS.relay);
  else lsSet(LS.relay, raw);
  relayBase = resolved.base;
  api = createApi(relayBase);
  reconnect.cancel();
  if (ws) {
    ws.destroy();
    ws = null;
  }
  if (state.token && accountToken) {
    startSocket();
    refreshHosts();
  }
  setSheetNotice('info', '已保存中继地址并重新连接：' + relayBase + '（页面需与中继同源，或中继允许当前来源）');
  log('中继地址已更新：' + relayBase);
}

function onResetRelay() {
  lsDel(LS.relay);
  ui.relayUrl.value = '';
  const resolved = normalizeRelayBase('', location.origin);
  relayBase = resolved.base;
  api = createApi(relayBase);
  reconnect.cancel();
  if (ws) {
    ws.destroy();
    ws = null;
  }
  if (state.token && accountToken) {
    startSocket();
    refreshHosts();
  }
  setSheetNotice('info', '已恢复同源中继地址：' + relayBase);
  log('中继地址已恢复同源：' + relayBase);
}

async function onForget() {
  if (!window.confirm('解除本机全部配对？将清除本机凭据并删除控制端与所有主机的配对关系，需要重新输入配对码。')) return;
  const token = state.token;
  if (token) {
    for (const h of formatDeviceList(state.hosts)) {
      if (!canUnpairDevice(h)) continue;
      try {
        await api.deletePairing(token, h.device_id);
      } catch {
        /* best effort: clearing the local credential is what matters */
      }
    }
  }
  reconnect.cancel();
  stopPing();
  if (ws) {
    ws.destroy();
    ws = null;
  }
  clearIdentityStorage();
  stopSessionLocal();
  dispatch({ type: 'logout' });
  closeSheet();
  pairOverride = false;
  setSheetNotice(null);
  showToast('已解除本机全部配对', 'info', 2600);
  log('已解除本机全部配对并清除凭据');
  render();
}

// ---------------------------------------------------------------------------
// Admin view (#viewAdmin, role === "admin" only)
// ---------------------------------------------------------------------------

function adminPill(text, kind = 'info') {
  const span = document.createElement('span');
  span.className = 'pill';
  span.dataset.kind = kind;
  span.textContent = text;
  return span;
}

function adminUserRow(u) {
  const row = document.createElement('div');
  row.className = `admin-row${u.disabled ? ' is-disabled' : ''}${u.is_self ? ' is-self' : ''}`;
  row.setAttribute('role', 'listitem');
  row.dataset.userId = u.user_id;

  const main = document.createElement('div');
  main.className = 'admin-row-main';
  const title = document.createElement('div');
  title.className = 'admin-row-title';
  const name = document.createElement('strong');
  name.textContent = u.username || u.user_id;
  title.append(name, adminPill(u.role_label, u.role === 'admin' ? 'ok' : 'info'), adminPill(u.status_label, u.disabled ? 'error' : 'ok'));
  if (u.is_self) title.append(adminPill('当前账号', 'warn'));
  const meta = document.createElement('div');
  meta.className = 'admin-row-meta';
  meta.textContent = `设备 ${u.devices} · 控制端 ${u.controllers} · 注册于 ${u.created_label}`;
  main.append(title, meta);

  const actions = document.createElement('div');
  actions.className = 'admin-row-actions';
  const toggle = document.createElement('button');
  toggle.type = 'button';
  toggle.className = 'btn';
  toggle.dataset.action = 'toggle-user';
  toggle.textContent = u.disabled ? '启用' : '禁用';
  toggle.disabled = !u.can_toggle || adminBusy;
  if (!u.can_toggle) toggle.title = '不能操作当前登录账号';
  const del = document.createElement('button');
  del.type = 'button';
  del.className = 'btn btn-danger';
  del.dataset.action = 'delete-user';
  del.textContent = '删除';
  del.disabled = !u.can_delete || adminBusy;
  if (!u.can_delete) del.title = '不能操作当前登录账号';
  actions.append(toggle, del);

  row.append(main, actions);
  return row;
}

function adminDeviceRow(d) {
  const row = document.createElement('div');
  row.className = `admin-row${d.online ? '' : ' is-offline'}`;
  row.setAttribute('role', 'listitem');
  row.dataset.deviceId = d.device_id;

  const main = document.createElement('div');
  main.className = 'admin-row-main';
  const title = document.createElement('div');
  title.className = 'admin-row-title';
  const name = document.createElement('strong');
  name.textContent = d.name;
  title.append(name, adminPill(d.platform || '未知平台', 'info'), adminPill(d.status_label, d.online ? 'ok' : 'warn'));
  const meta = document.createElement('div');
  meta.className = 'admin-row-meta';
  meta.textContent = `归属 ${d.owner_label}${d.owner_is_self ? '（当前账号）' : ''} · 版本 ${d.version_label} · 最近在线 ${d.last_seen_label} · 创建于 ${d.created_label}`;
  main.append(title, meta);

  const actions = document.createElement('div');
  actions.className = 'admin-row-actions';
  const del = document.createElement('button');
  del.type = 'button';
  del.className = 'btn btn-danger';
  del.dataset.action = 'delete-device';
  del.textContent = '删除';
  del.disabled = adminBusy;
  actions.append(del);

  row.append(main, actions);
  return row;
}

function renderAdmin() {
  if (!ui.viewAdmin) return;
  if (document.body.dataset.view !== 'admin' && !adminLoaded) return;
  if (ui.adminSub) {
    ui.adminSub.textContent = accountRole === 'admin'
      ? `管理员 ${accountUsername || ''} · 用户 ${adminData.users.length} · 设备 ${adminData.devices.length}`
      : '需要管理员权限';
  }
  ui.adminOverview.textContent = '';
  for (const c of formatOverview(adminData.overview || {})) {
    const card = document.createElement('div');
    card.className = 'admin-stat';
    card.dataset.key = c.key;
    const value = document.createElement('div');
    value.className = 'admin-stat-value';
    value.textContent = String(c.value);
    const label = document.createElement('div');
    label.className = 'admin-stat-label';
    label.textContent = c.label;
    card.append(value, label);
    ui.adminOverview.appendChild(card);
  }

  ui.adminMsg.hidden = !adminError && !adminLoading;
  if (adminError) {
    ui.adminMsg.textContent = `${adminError.code}：${adminError.message}`;
    ui.adminMsg.dataset.kind = 'error';
  } else if (adminLoading) {
    ui.adminMsg.textContent = '正在加载管理数据…';
    ui.adminMsg.dataset.kind = 'info';
  }

  const users = formatAdminUserList(adminData.users, accountUserId);
  ui.adminUsersEmpty.hidden = users.length > 0 || adminLoading;
  ui.adminUsersList.textContent = '';
  for (const u of users) ui.adminUsersList.appendChild(adminUserRow(u));

  const devices = formatAdminDeviceList(adminData.devices, accountUserId);
  ui.adminDevicesEmpty.hidden = devices.length > 0 || adminLoading;
  ui.adminDevicesList.textContent = '';
  for (const d of devices) ui.adminDevicesList.appendChild(adminDeviceRow(d));

  if (ui.btnAdminRefresh) ui.btnAdminRefresh.disabled = adminLoading || adminBusy;
}

async function loadAdminData() {
  if (adminLoading || adminBusy || accountRole !== 'admin' || !accountToken) return;
  adminLoading = true;
  adminError = null;
  renderAdmin();
  try {
    const [overview, users, devices] = await Promise.all([
      api.adminOverview(accountToken),
      api.adminUsers(accountToken),
      api.adminDevices(accountToken),
    ]);
    adminData = { overview, users, devices };
    adminLoaded = true;
  } catch (err) {
    if (err instanceof ApiError && err.status === 401 && isAccountAuthError(err)) {
      adminLoading = false;
      handleAccountAuthLost('登录已失效，请重新登录');
      return;
    }
    adminError = formatAdminError(err);
    log('管理数据加载失败：' + adminError.code + ' ' + adminError.message);
  } finally {
    adminLoading = false;
    renderAdmin();
  }
}

function openAdmin() {
  if (accountRole !== 'admin') return;
  adminOpen = true;
  pairOverride = false;
  closeSheet();
  render();
  loadAdminData();
}

function closeAdmin() {
  adminOpen = false;
  render();
  refreshHosts();
}

async function onAdminListClick(ev) {
  const btn = ev.target.closest('button[data-action]');
  if (!btn || btn.disabled || adminBusy) return;
  const action = btn.dataset.action;
  const userRow = btn.closest('[data-user-id]');
  const deviceRow = btn.closest('[data-device-id]');
  let ok = false;
  adminError = null;
  if (action === 'toggle-user' || action === 'delete-user') {
    const id = userRow && userRow.dataset.userId;
    const user = formatAdminUserList(adminData.users, accountUserId).find((u) => u.user_id === id);
    if (!user) return;
    if (!user.can_toggle) {
      showToast('不能对当前登录账号执行此操作', 'info', 2000);
      return;
    }
    adminBusy = true;
    renderAdmin();
    try {
      if (action === 'toggle-user') {
        const next = !user.disabled;
        await api.adminSetUserDisabled(accountToken, id, next);
        showToast(next ? `已禁用用户「${user.username}」` : `已启用用户「${user.username}」`, 'info', 1900);
      } else {
        if (!user.can_delete) return;
        if (!window.confirm(`删除用户「${user.username}」？该操作不可恢复，其名下设备也将不可用。`)) return;
        await api.adminDeleteUser(accountToken, id);
        showToast(`已删除用户「${user.username}」`, 'info', 1900);
      }
      ok = true;
    } catch (err) {
      adminError = formatAdminError(err);
      showToast(`操作失败：${adminError.message}`, 'error');
    } finally {
      adminBusy = false;
      renderAdmin();
    }
  } else if (action === 'delete-device') {
    const id = deviceRow && deviceRow.dataset.deviceId;
    const dev = formatAdminDeviceList(adminData.devices, accountUserId).find((d) => d.device_id === id);
    if (!dev) return;
    if (!window.confirm(`删除设备「${dev.name}」？该操作不可恢复。`)) return;
    adminBusy = true;
    renderAdmin();
    try {
      await api.adminDeleteDevice(accountToken, id);
      showToast(`已删除设备「${dev.name}」`, 'info', 1900);
      ok = true;
    } catch (err) {
      adminError = formatAdminError(err);
      showToast(`操作失败：${adminError.message}`, 'error');
    } finally {
      adminBusy = false;
      renderAdmin();
    }
  }
  if (ok) await loadAdminData();
  else renderAdmin();
}

// ---------------------------------------------------------------------------
// Fullscreen, wake lock, lifecycle
// ---------------------------------------------------------------------------

function updateFullscreenBtn() {
  const on = isFullscreenNow();
  ui.btnFullscreen.setAttribute('aria-pressed', on ? 'true' : 'false');
  ui.btnFullscreen.setAttribute('aria-label', on ? '退出全屏' : '全屏');
}

async function onFullscreenClick() {
  if (isFullscreenNow()) {
    await exitAppFullscreen();
    updateFullscreenBtn();
    return;
  }
  const r = await requestAppFullscreen();
  if (r === 'none') {
    const msg = '当前浏览器不支持元素全屏（iPhone Safari 无全屏 API）：请用“分享 → 添加到主屏幕”以独立窗口打开，或使用 iOS App 壳。';
    if (sheetOpen) setSheetNotice('info', msg);
    else showToast(msg, 'info', 4200);
  }
  updateFullscreenBtn();
}

async function acquireWakeLock() {
  if (hasNativeBridge()) {
    postNative({ op: 'wake', value: true });
    return;
  }
  if (!features || !features.hasWakeLock) return;
  if (document.visibilityState !== 'visible') return;
  if (wakeLock) return;
  try {
    wakeLock = await navigator.wakeLock.request('screen');
    wakeLock.addEventListener('release', () => {
      wakeLock = null;
    });
  } catch (err) {
    wakeLock = null;
    log('屏幕常亮申请失败：' + (err && err.message ? err.message : String(err)));
  }
}

function releaseWakeLock() {
  if (hasNativeBridge()) {
    postNative({ op: 'wake', value: false });
    return;
  }
  if (wakeLock) {
    try {
      wakeLock.release();
    } catch {
      /* ignore */
    }
    wakeLock = null;
  }
}

function registerSw() {
  if (!('serviceWorker' in navigator)) return;
  if (!window.isSecureContext) {
    log('非安全上下文：Service Worker 不可用（需 HTTPS 或 localhost）');
    return;
  }
  const doReg = () =>
    navigator.serviceWorker
      .register('./sw.js?v=20261225a')
      .then((reg) => log('Service Worker 已注册（作用域 ' + (reg.scope || './') + '）'))
      .catch((err) => log('Service Worker 注册失败：' + (err && err.message ? err.message : String(err))));
  if (document.readyState === 'complete') doReg();
  else window.addEventListener('load', doReg, { once: true });
}

function onVisibility() {
  if (document.visibilityState !== 'visible') return;
  if (!state.token || !accountToken) return;
  if (!ws) {
    reconnect.cancel();
    startSocket();
  } else if (state.link === 'closed') {
    startSocket();
  }
  if (state.phase === 'streaming') acquireWakeLock();
  if (state.phase === 'hosts') refreshHosts();
}

function onPageHide() {
  // Best effort: tell the relay we are leaving so the host can end the session
  // now. No ack is awaited — the socket is destroyed right after.
  if (state.phase === 'streaming' && state.sessionId && ws && ws.ready) {
    try {
      ws.send(sessionCloseEnvelope(state.sessionId, 'user_closed', `c${++msgSeq}`));
    } catch {
      /* ignore */
    }
  }
  clearTimeout(endingTimer);
  endingTimer = null;
  stopSessionLocal();
  if (ws) {
    ws.destroy();
    ws = null;
  }
  reconnect.cancel();
  stopPing();
  dispatch({ type: 'suspend' });
}

// ---------------------------------------------------------------------------
// Wiring
// ---------------------------------------------------------------------------

function bindUI() {
  // Account (relay login / register / logout)
  ui.authForm.addEventListener('submit', onAuthSubmit);
  ui.tabLogin.addEventListener('click', () => setAuthTab('login'));
  ui.tabRegister.addEventListener('click', () => setAuthTab('register'));
  ui.btnLogout.addEventListener('click', onLogout);

  // Pairing
  ui.pairForm.addEventListener('submit', onPairSubmit);
  ui.pairCode.addEventListener('input', () => {
    ui.pairCode.value = ui.pairCode.value.replace(/[^0-9]/g, '').slice(0, 6);
  });
  ui.btnPairBack.addEventListener('click', () => {
    pairOverride = false;
    setPairMsg('', '');
    render();
  });
  const openPairForm = (hint) => {
    ui.pairCode.value = '';
    ui.ctlName.value = state.controllerName || defaultControllerName();
    setPairMsg('info', hint);
    showPairView();
    ui.pairCode.focus();
  };
  ui.btnPairNew.addEventListener('click', () => openPairForm(''));
  ui.btnAddHost.addEventListener('click', () => openPairForm(state.token ? '输入新主机的 6 位配对码；配对成功后将替换当前控制端凭据' : ''));

  // Hosts
  ui.btnRefresh.addEventListener('click', () => refreshHosts());
  ui.hostList.addEventListener('click', (ev) => {
    const btn = ev.target.closest('button[data-action]');
    const card = btn ? btn.closest('.host-card') : ev.target.closest('.host-card');
    const id = card && card.dataset.deviceId;
    const host = state.hosts.find((h) => h.device_id === id);
    if (!host) return;
    if (btn) {
      if (btn.disabled) return;
      if (btn.dataset.action === 'connect') connectHost(host);
      else if (btn.dataset.action === 'unpair') unpairHost(host);
      return;
    }
    if (card.dataset.action === 'connect') connectHost(host);
    else showToast(`「${host.name}」当前离线，暂时无法连接`, 'info', 2200);
  });
  ui.hostList.addEventListener('keydown', (ev) => {
    if (ev.key !== 'Enter' && ev.key !== ' ') return;
    const card = ev.target.closest && ev.target.closest('.host-card[data-action="connect"]');
    if (!card || ev.target !== card) return;
    ev.preventDefault();
    const host = state.hosts.find((h) => h.device_id === card.dataset.deviceId);
    if (host) connectHost(host);
  });

  // Admin (role === "admin" only; entry itself is hidden for other roles)
  if (ui.btnAdmin) ui.btnAdmin.addEventListener('click', openAdmin);
  if (ui.btnAdminBack) ui.btnAdminBack.addEventListener('click', closeAdmin);
  if (ui.btnAdminRefresh) ui.btnAdminRefresh.addEventListener('click', () => loadAdminData());
  if (ui.adminUsersList) ui.adminUsersList.addEventListener('click', onAdminListClick);
  if (ui.adminDevicesList) ui.adminDevicesList.addEventListener('click', onAdminListClick);

  // Session bar
  ui.btnBack.addEventListener('click', () => endSession('user_closed'));
  ui.btnEndSession.addEventListener('click', () => endSession('user_closed'));

  // Canvas gestures
  ui.screen.addEventListener('pointerdown', onCanvasPointerDown);
  ui.screen.addEventListener('pointermove', onCanvasPointerMove);
  ui.screen.addEventListener('pointerup', onCanvasPointerUp);
  ui.screen.addEventListener('pointercancel', onCanvasPointerCancel);
  ui.screen.addEventListener('wheel', onCanvasWheel, { passive: false });
  ui.screen.addEventListener('contextmenu', (ev) => ev.preventDefault());

  // Session overlays (top bar, dock, popovers): one delegated handler bound to
  // the stage, since the dock and popovers live inside it.
  ui.stage.addEventListener('click', (ev) => {
    const t = ev.target.closest ? ev.target.closest('button') : null;
    if (!t) return;
    noteActivity();
    if (t.dataset.mode) {
      setMode(t.dataset.mode);
      return;
    }
    if (t.dataset.mod) {
      toggleSticky(t.dataset.mod);
      return;
    }
    if (t.dataset.key) {
      pressKey(t.dataset.key);
      return;
    }
    if (t.dataset.act) {
      onDockAct(t.dataset.act);
      return;
    }
    switch (t.id) {
      case 'btnLeft':
        clickCursor('left', 1);
        break;
      case 'btnRight':
        clickCursor('right', 1);
        break;
      case 'btnDouble':
        clickCursor('left', 2);
        break;
      case 'btnScrollUp':
        sendInput(input.makeScroll(cursor.x, cursor.y, 0, -3));
        break;
      case 'btnScrollDown':
        sendInput(input.makeScroll(cursor.x, cursor.y, 0, 3));
        break;
      case 'btnKeyboard':
        if (textOpen) closeTextBar();
        else {
          activePop = null;
          render();
          openTextBar();
        }
        break;
      case 'btnSessionSheet':
        activePop = null;
        render();
        openSheet();
        break;
      default:
        break;
    }
  });

  ui.dockFab.addEventListener('click', () => {
    dockCollapsed = false;
    render();
    noteActivity();
  });
  ui.btnCursorChip.addEventListener('click', () => {
    liveCursorOn = !liveCursorOn;
    render();
  });
  if (ui.chkLiveCursor) {
    ui.chkLiveCursor.addEventListener('change', () => {
      liveCursorOn = ui.chkLiveCursor.checked;
      render();
    });
  }
  if (ui.chkAutoHide) {
    ui.chkAutoHide.addEventListener('change', () => {
      autoHide = ui.chkAutoHide.checked;
      if (autoHide) noteActivity();
      else stopAutoHide();
      render();
    });
  }

  // Any interaction on the stage keeps the auto-hide timer alive.
  ui.stage.addEventListener('pointerdown', noteActivity, true);

  // Text bar
  ui.textInput.addEventListener('input', () => {
    if (!composing) applyTextEdit();
  });
  ui.textInput.addEventListener('compositionstart', () => {
    composing = true;
  });
  ui.textInput.addEventListener('compositionend', () => {
    composing = false;
    applyTextEdit();
  });
  ui.textInput.addEventListener('keydown', (ev) => {
    if (ev.key === 'Enter' && !ev.isComposing) {
      ev.preventDefault();
      sendEnter();
    }
  });
  ui.btnTextSend.addEventListener('click', () => sendEnter());
  ui.btnTextDone.addEventListener('click', () => closeTextBar());

  // Hardware keyboard
  window.addEventListener('keydown', onKeyDown);
  window.addEventListener('keyup', onKeyUp);
  // Desktop detection upgrade: a real mouse pointerdown on a hybrid device.
  window.addEventListener(
    'pointerdown',
    (ev) => {
      if (ev.pointerType !== 'mouse') return;
      if (isMobileUserAgent(navigator.userAgent || '')) return;
      if (desktopMode) return;
      desktopMode = true;
      render();
    },
    true,
  );

  // Topbar / sheet
  ui.btnFullscreen.addEventListener('click', onFullscreenClick);
  ui.btnSheet.addEventListener('click', () => (sheetOpen ? closeSheet() : openSheet()));
  ui.btnSheetClose.addEventListener('click', closeSheet);
  ui.sheetBackdrop.addEventListener('click', closeSheet);
  document.addEventListener('fullscreenchange', updateFullscreenBtn);
  document.addEventListener('webkitfullscreenchange', updateFullscreenBtn);

  ui.backendSeg.addEventListener('click', onBackendClick);
  ui.btnModeGet.addEventListener('click', onModeGet);
  ui.btnStreamApply.addEventListener('click', onStreamApply);
  ui.streamPreset.addEventListener('change', () => {
    const v = ui.streamPreset.value;
    if (PRESET_NAMES.includes(v)) lsSet(LS.preset, v);
  });
  if (ui.streamFps) ui.streamFps.addEventListener('change', () => onStreamOverrideChange('fps'));
  if (ui.streamQuality) ui.streamQuality.addEventListener('change', () => onStreamOverrideChange('quality'));
  if (ui.streamBitrate) ui.streamBitrate.addEventListener('change', () => onStreamOverrideChange('bitrate'));
  ui.btnApplyRelay.addEventListener('click', onApplyRelay);
  ui.btnResetRelay.addEventListener('click', onResetRelay);
  ui.btnForget.addEventListener('click', onForget);
  ui.btnResetStats.addEventListener('click', () => {
    stats.reset();
    updateStatsTable();
    updateHud();
    showToast('统计已重置', 'info', 1500);
  });
  ui.btnClearLog.addEventListener('click', () => {
    logLines = [];
    renderLog();
  });

  // Layout / lifecycle
  if (typeof ResizeObserver === 'function') new ResizeObserver(() => syncCanvas()).observe(ui.stage);
  window.addEventListener('resize', () => syncCanvas());
  if (window.visualViewport) window.visualViewport.addEventListener('resize', () => syncCanvas());
  document.addEventListener('visibilitychange', onVisibility);
  window.addEventListener('pagehide', onPageHide);
  window.addEventListener('pageshow', () => onVisibility());
  window.addEventListener('online', () => {
    if (accountToken) refreshHosts();
  });
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden && accountToken) refreshHosts();
  });
}

function setMode(m) {
  if (state.phase !== 'streaming' || !planRef) return;
  const modes = input.allowedModes(planRef, state.host && state.host.platform);
  if (!modes.includes(m) || m === mode) return;
  mode = m;
  lsSet(LS.mode, m);
  resetGestures();
  render();
  const label = m === 'touch' ? '触摸' : m === 'trackpad' ? '触控板' : 'TV 遥控';
  log('输入模式切换：' + label);
  noteActivity();
}

// Dock buttons (data-act): touch | pad | keys | tv | full | more | collapse.
function onDockAct(act) {
  if (state.phase !== 'streaming' || !planRef) return;
  const modes = input.allowedModes(planRef, state.host && state.host.platform);
  switch (act) {
    case 'touch':
      activePop = null;
      if (mode !== 'touch' && modes.includes('touch')) setMode('touch');
      else render();
      break;
    case 'pad': {
      const next = activePop === 'pad' ? null : 'pad';
      activePop = next;
      if (next && mode !== 'trackpad' && modes.includes('trackpad')) setMode('trackpad');
      else render();
      break;
    }
    case 'keys':
      activePop = activePop === 'keys' ? null : 'keys';
      render();
      break;
    case 'tv': {
      const next = activePop === 'tv' ? null : 'tv';
      activePop = next;
      if (next && mode !== 'tv' && modes.includes('tv')) setMode('tv');
      else render();
      break;
    }
    case 'full':
      onFullscreenClick();
      break;
    case 'more':
      activePop = activePop === 'more' ? null : 'more';
      render();
      break;
    case 'collapse':
      activePop = null;
      dockCollapsed = true;
      render();
      break;
    default:
      break;
  }
  noteActivity();
}

// ---------------------------------------------------------------------------
// Boot
// ---------------------------------------------------------------------------

async function boot() {
  features = detectFeatures();
  desktopMode = detectDesktopModeFromWindow();

  const rawRelay = lsGet(LS.relay) || '';
  const resolved = normalizeRelayBase(rawRelay, location.origin);
  if (!resolved.ok) {
    relayBase = location.origin;
    log('已保存的中继地址无效，已回退同源：' + resolved.error);
  } else {
    relayBase = resolved.base;
  }
  api = createApi(relayBase);
  accountReady = false;
  accountChecking = !!lsGet(LS.accountToken);

  const token = lsGet(LS.token) || '';
  const id = lsGet(LS.id) || '';
  const storedPlatform = lsGet(LS.platform) || '';
  const name = lsGet(LS.name) || '';
  const curPlatform = controllerPlatform(navigator.userAgent || '', hasNativeBridge());
  const haveIdentity = !!(token && id && storedPlatform);
  dispatch({
    type: 'config.loaded',
    token: haveIdentity ? token : '',
    controllerId: haveIdentity ? id : '',
    platform: storedPlatform || curPlatform,
    controllerName: name,
    relayBase,
  });
  if (!haveIdentity && (token || id)) clearIdentityStorage();

  ui.relayUrl.value = rawRelay;
  ui.ctlName.value = name || defaultControllerName();
  syncCanvas();
  initStreamControls();
  bindUI();
  render();
  log(`控制端已启动（协议 v1.5 · 中继 ${relayBase || location.origin}）`);
  renderCapabilities();
  registerSw();
  postNative({ op: 'ready', platform: state.platform, version: CLIENT_VERSION });

  await resolveAccountAtBoot();
  render();
  if (accountToken) log(`中继账号：${accountUsername}`);

  if (accountToken) {
    await refreshHosts();
    if (state.token) startSocket();
    render();
  }
  if (hostsRefreshTimer) clearInterval(hostsRefreshTimer);
  hostsRefreshTimer = setInterval(() => {
    if (document.hidden || !accountToken || adminBusy) return;
    refreshHosts();
  }, 8000);
  updateFullscreenBtn();
}

boot().catch((err) => {
  try {
    log('启动失败：' + (err && err.message ? err.message : String(err)));
  } catch {
    /* ignore */
  }
});
