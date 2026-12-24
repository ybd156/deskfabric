// Remote Desktop controller — frozen protocol v1 (docs/PROTOCOL.md v1.1).
// Pure module: no DOM, no timers, no network. Safe to import from Node tests.
//
// Scope: constants, envelope builders, message parsing and human-readable
// mappings for close codes / error codes / session-closed reasons.

export const PROTO = 1;
export const CLIENT_VERSION = '0.1.0';
export const CLIENT_NAME = '远程桌面 Web';

/** REST paths (same-origin by default; relay sets no CORS headers). */
export const REST = Object.freeze({
  healthz: '/healthz',
  claim: '/api/v1/pairing/claim',
  controllerPairings: '/api/v1/controller/pairings',
  register: '/api/v1/auth/register',
  login: '/api/v1/auth/login',
  me: '/api/v1/auth/me',
  logout: '/api/v1/auth/logout',
  controllerSession: '/api/v1/controller/session',
  adminOverview: '/api/v1/admin/overview',
  adminUsers: '/api/v1/admin/users',
  adminDevices: '/api/v1/admin/devices',
});

/** DELETE/PATCH target for one admin user. */
export function adminUserPath(userId) {
  return `${REST.adminUsers}/${encodeURIComponent(String(userId))}`;
}

/** DELETE target for one admin device. */
export function adminDevicePath(deviceId) {
  return `${REST.adminDevices}/${encodeURIComponent(String(deviceId))}`;
}

/** DELETE target for one pairing (device_id is opaque; path-escaped). */
export function controllerPairingPath(deviceId) {
  return `${REST.controllerPairings}/${encodeURIComponent(String(deviceId))}`;
}

/**
 * Stream presets (PROTOCOL v1.5 §9). A preset is the base of every
 * `stream.configure`: the relay/host resets unspecified fields to the preset
 * value, so the controller always sends a COMPLETE spec (see buildStreamSpec).
 */
export const PRESETS = Object.freeze({
  low: Object.freeze({ preset: 'low', fps: 30, long_edge: 640, quality: 50, max_bitrate_kbps: 4000 }),
  balanced: Object.freeze({ preset: 'balanced', fps: 60, long_edge: 960, quality: 60, max_bitrate_kbps: 12000 }),
  high: Object.freeze({ preset: 'high', fps: 60, long_edge: 1280, quality: 70, max_bitrate_kbps: 25000 }),
});
export const PRESET_NAMES = Object.freeze(['low', 'balanced', 'high']);
export const PRESET_LABELS = Object.freeze({
  low: '流畅 640p·30fps',
  balanced: '均衡 960p·60fps',
  high: '清晰 1280p·60fps',
});

export function presetFor(name) {
  return PRESETS[name] || PRESETS.balanced;
}

/** Field bounds of `stream.configure` (PROTOCOL v1.5 §9). */
export const STREAM_BOUNDS = Object.freeze({
  fps: Object.freeze({ min: 1, max: 240 }),
  long_edge: Object.freeze({ min: 320, max: 1920 }),
  quality: Object.freeze({ min: 40, max: 85 }),
  max_bitrate_kbps: Object.freeze({ min: 0, max: 200000 }),
});

/** Standard frame-rate choices offered by the controller UI. */
export const FPS_OPTIONS = Object.freeze([30, 60, 120, 144, 165]);

/** Quality choices (40..85). */
export const QUALITY_OPTIONS = Object.freeze([
  Object.freeze({ value: 45, label: '流畅 45' }),
  Object.freeze({ value: 55, label: '标准 55' }),
  Object.freeze({ value: 65, label: '高清 65' }),
  Object.freeze({ value: 75, label: '超清 75' }),
  Object.freeze({ value: 85, label: '原画 85' }),
]);

/** Bitrate cap choices; 0 = unlimited. */
export const BITRATE_OPTIONS = Object.freeze([
  Object.freeze({ value: 0, label: '不限' }),
  Object.freeze({ value: 2000, label: '2 Mbps' }),
  Object.freeze({ value: 4000, label: '4 Mbps' }),
  Object.freeze({ value: 8000, label: '8 Mbps' }),
  Object.freeze({ value: 12000, label: '12 Mbps' }),
  Object.freeze({ value: 20000, label: '20 Mbps' }),
  Object.freeze({ value: 30000, label: '30 Mbps' }),
  Object.freeze({ value: 50000, label: '50 Mbps' }),
]);

function toFiniteOrNull(v) {
  if (v === null || v === undefined || v === '') return null;
  const n = Number(v);
  return Number.isFinite(n) ? n : null;
}

function clampField(v, bounds, fallback) {
  const n = toFiniteOrNull(v);
  if (n === null) return fallback;
  return Math.min(bounds.max, Math.max(bounds.min, Math.round(n)));
}

/**
 * Build a COMPLETE `stream.configure` spec: start from the preset base
 * (unknown/missing preset → balanced), apply explicit overrides, clamp to
 * STREAM_BOUNDS. The result always carries all five fields, because the
 * protocol resets omitted fields to the preset value on every configure.
 */
export function buildStreamSpec(overrides) {
  const o = overrides && typeof overrides === 'object' ? overrides : {};
  const preset = PRESET_NAMES.includes(o.preset) ? o.preset : 'balanced';
  const base = PRESETS[preset];
  return {
    preset,
    fps: clampField(o.fps, STREAM_BOUNDS.fps, base.fps),
    long_edge: clampField(o.long_edge, STREAM_BOUNDS.long_edge, base.long_edge),
    quality: clampField(o.quality, STREAM_BOUNDS.quality, base.quality),
    max_bitrate_kbps: clampField(o.max_bitrate_kbps, STREAM_BOUNDS.max_bitrate_kbps, base.max_bitrate_kbps),
  };
}

/** Human-readable one-liner of a complete stream spec. */
export function describeStreamSpec(spec) {
  const s = buildStreamSpec(spec);
  const kbps = s.max_bitrate_kbps > 0 ? `${(s.max_bitrate_kbps / 1000).toFixed(s.max_bitrate_kbps % 1000 === 0 ? 0 : 1)} Mbps` : '不限';
  return `${PRESET_LABELS[s.preset] || s.preset} · ${s.fps} fps · 长边 ${s.long_edge} · 画质 ${s.quality} · 码率 ${kbps}`;
}

/** Effective max fps: min(relay limit, host capture capability). */
export function maxFpsFor(limits, caps) {
  const relay = toFiniteOrNull(limits && limits.max_stream_fps);
  const host = toFiniteOrNull(caps && caps.capture && caps.capture.max_fps);
  const a = relay !== null && relay > 0 ? relay : LIMITS.maxStreamFps;
  const b = host !== null && host > 0 ? host : Infinity;
  return Math.max(1, Math.min(a, b));
}

/** Effective max bitrate cap (relay limit, default LIMITS.maxBitrateKbps). */
export function maxBitrateFor(limits) {
  const relay = toFiniteOrNull(limits && limits.max_bitrate_kbps);
  return relay !== null && relay >= 0 ? relay : LIMITS.maxBitrateKbps;
}

/** Format kbps for the HUD: 12000 → "12.0 Mbps", 800 → "800 kbps". */
export function formatBitrate(kbps) {
  const n = toFiniteOrNull(kbps);
  if (n === null || n < 0) return '—';
  if (n >= 1000) return `${(n / 1000).toFixed(1)} Mbps`;
  return `${Math.round(n)} kbps`;
}

/** Default relay limits (PROTOCOL §4); the relay may send its own in hello.ok. */
export const LIMITS = Object.freeze({
  helloTimeoutMs: 5000,
  heartbeatIntervalMs: 10000,
  heartbeatTimeoutMs: 30000,
  inviteTimeoutMs: 30000,
  maxControlBytes: 65536,
  maxFrameBytes: 524288,
  maxInputPerSec: 60,
  maxStreamFps: 240,
  maxBitrateKbps: 200000,
});

/** Key codes (PROTOCOL §6.2). `key` actions may only use these. */
export const KEY_CODES = Object.freeze([
  'Enter', 'Escape', 'Tab', 'Backspace', 'Delete', 'Insert',
  'Home', 'End', 'PageUp', 'PageDown',
  'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight',
  'DpadUp', 'DpadDown', 'DpadLeft', 'DpadRight', 'DpadCenter',
  'Back', 'Menu', 'Space',
  'F1', 'F2', 'F3', 'F4', 'F5', 'F6', 'F7', 'F8', 'F9', 'F10', 'F11', 'F12',
  'KeyA', 'KeyB', 'KeyC', 'KeyD', 'KeyE', 'KeyF', 'KeyG', 'KeyH', 'KeyI', 'KeyJ',
  'KeyK', 'KeyL', 'KeyM', 'KeyN', 'KeyO', 'KeyP', 'KeyQ', 'KeyR', 'KeyS', 'KeyT',
  'KeyU', 'KeyV', 'KeyW', 'KeyX', 'KeyY', 'KeyZ',
  'Digit0', 'Digit1', 'Digit2', 'Digit3', 'Digit4', 'Digit5', 'Digit6', 'Digit7', 'Digit8', 'Digit9',
  'Minus', 'Equal', 'BracketLeft', 'BracketRight', 'Backslash', 'Semicolon', 'Quote',
  'Backquote', 'Comma', 'Period', 'Slash',
]);

export const KEY_LABELS = Object.freeze({
  Enter: '↵ Enter', Escape: 'Esc', Tab: 'Tab', Backspace: '⌫ 退格', Delete: 'Del', Insert: 'Ins',
  Home: 'Home', End: 'End', PageUp: 'PgUp', PageDown: 'PgDn',
  ArrowUp: '↑', ArrowDown: '↓', ArrowLeft: '←', ArrowRight: '→',
  DpadUp: '▲', DpadDown: '▼', DpadLeft: '◀', DpadRight: '▶', DpadCenter: 'OK',
  Back: '返回', Menu: '菜单', Space: '空格',
  F1: 'F1', F2: 'F2', F3: 'F3', F4: 'F4', F5: 'F5', F6: 'F6',
  F7: 'F7', F8: 'F8', F9: 'F9', F10: 'F10', F11: 'F11', F12: 'F12',
  Minus: '-', Equal: '=', BracketLeft: '[', BracketRight: ']', Backslash: '\\',
  Semicolon: ';', Quote: "'", Backquote: '`', Comma: ',', Period: '.', Slash: '/',
});

/** Modifier codes (PROTOCOL §6.2). Modifiers are an array on `key` actions. */
export const MODIFIER_CODES = Object.freeze([
  'ShiftLeft', 'ShiftRight', 'ControlLeft', 'ControlRight',
  'AltLeft', 'AltRight', 'MetaLeft', 'MetaRight',
]);

/** Sticky modifier button id → wire modifier code. */
export const STICKY_MODIFIER_CODES = Object.freeze({
  ctrl: 'ControlLeft',
  alt: 'AltLeft',
  shift: 'ShiftLeft',
  meta: 'MetaLeft',
});

/** TV remote keys, in on-screen order. */
export const TV_KEYS = Object.freeze(['DpadUp', 'DpadDown', 'DpadLeft', 'DpadRight', 'DpadCenter', 'Back', 'Home', 'Menu']);

/** Keys shown as the "editing" row (in order); only those supported by the host render. */
export const EDIT_KEY_ORDER = Object.freeze(['Escape', 'Tab', 'Enter', 'Backspace', 'Delete', 'Space']);

/** Text action limits (PROTOCOL §6.3). */
export const TEXT_MAX_SCALARS = 1024;
export const TEXT_MAX_BYTES = 4096;

/** Input limits (PROTOCOL §6.1). */
export const SCROLL_LIMIT = 20;
export const DRAG_DURATION_MIN = 50;
export const DRAG_DURATION_MAX = 3000;

/** Controller-side pacing: stay below the relay's 60 msg/s input bucket. */
export const INPUT_RATE = 55;

export const MAX_PAIR_CODE_ATTEMPTS_HINT = 5;

// ---------------------------------------------------------------------------
// Relay base URL helpers
// ---------------------------------------------------------------------------

/**
 * Normalise a user-supplied relay base URL.
 * Empty/undefined → same origin (when `origin` is provided).
 * Accepts http:, https:, ws:, wss: only (ws→http, wss→https for REST).
 * Returns { ok: true, base } (no trailing slash) or { ok: false, error }.
 */
export function normalizeRelayBase(input, origin = '') {
  const raw = typeof input === 'string' ? input.trim() : '';
  if (raw === '') {
    if (typeof origin === 'string' && origin) return { ok: true, base: origin.replace(/\/+$/, '') };
    return { ok: false, error: '缺少中继地址' };
  }
  let u;
  try {
    u = new URL(raw);
  } catch {
    return { ok: false, error: '地址格式无效，例如 https://relay.example.com' };
  }
  if (!['http:', 'https:', 'ws:', 'wss:'].includes(u.protocol)) {
    return { ok: false, error: '仅支持 http(s):// 或 ws(s):// 地址' };
  }
  if (!u.host) return { ok: false, error: '地址缺少主机名' };
  if (u.username || u.password) return { ok: false, error: '地址不能包含用户名或密码' };
  if (u.search || u.hash) return { ok: false, error: '地址不能包含查询参数或片段' };
  const proto = u.protocol === 'ws:' ? 'http:' : u.protocol === 'wss:' ? 'https:' : u.protocol;
  const base = `${proto}//${u.host}${u.pathname.replace(/\/+$/, '')}`;
  return { ok: true, base };
}

/** WebSocket URL for the relay: base http→ws, https→wss, + `/ws`. */
export function wsUrlFor(base) {
  const b = String(base || '').replace(/\/+$/, '');
  if (/^https:/i.test(b)) return 'wss:' + b.slice('https:'.length) + '/ws';
  if (/^http:/i.test(b)) return 'ws:' + b.slice('http:'.length) + '/ws';
  if (/^wss?:/i.test(b)) return b + '/ws';
  throw new Error('relay base must be http(s):// or ws(s)://');
}

/** Absolute REST URL for a path on the relay base. */
export function restUrl(base, path) {
  return String(base || '').replace(/\/+$/, '') + path;
}

/** Controller platform value for pairing claim / hello (must stay consistent). */
export function controllerPlatform(userAgent = '', hasNativeBridge = false) {
  const ua = String(userAgent);
  if (hasNativeBridge) return 'ios';
  if (/iPad|iPhone|iPod/.test(ua)) return 'ios';
  if (/Macintosh/.test(ua) && /Mobile/.test(ua)) return 'ios';
  return 'web';
}

export function pairingCodeValid(code) {
  return typeof code === 'string' && /^[0-9]{6}$/.test(code);
}

export function controllerNameValid(name) {
  if (typeof name !== 'string') return false;
  const t = name.trim();
  return t.length >= 1 && t.length <= 64 && !/[\u0000-\u001f\u007f]/.test(t);
}

// ---------------------------------------------------------------------------
// Envelope builders (controller → relay)
// ---------------------------------------------------------------------------

export function envelope(type, payload, { id, sessionId } = {}) {
  const m = { type };
  if (id !== undefined) m.id = id;
  if (sessionId !== undefined) m.session_id = sessionId;
  m.payload = payload === undefined ? {} : payload;
  return m;
}

/** hello (PROTOCOL §5.1): proto, role=controller, controller_id, token, client. */
export function helloEnvelope({ controllerId, token, client }) {
  const c = client || {};
  return {
    type: 'hello',
    id: 'h-1',
    payload: {
      proto: PROTO,
      role: 'controller',
      controller_id: controllerId,
      token,
      client: {
        name: typeof c.name === 'string' && c.name.trim() ? c.name.trim().slice(0, 64) : CLIENT_NAME,
        platform: c.platform || 'web',
        version: c.version || CLIENT_VERSION,
      },
    },
  };
}

export function sessionRequestEnvelope(hostDeviceId, preset, id) {
  const p = { host_device_id: hostDeviceId };
  if (preset) p.stream = { preset };
  return envelope('session.request', p, { id });
}

export function sessionCloseEnvelope(sessionId, reason, id) {
  return envelope('session.close', { reason: reason || 'user_closed' }, { id, sessionId });
}

export function inputEnvelope(sessionId, action, id) {
  return envelope('input', { action }, { id, sessionId });
}

export function modeGetEnvelope(sessionId, id) {
  return envelope('mode.get', {}, { id, sessionId });
}

export function modeSetEnvelope(sessionId, mode, id) {
  return envelope('mode.set', { mode }, { id, sessionId });
}

/**
 * `stream.configure` always carries the COMPLETE spec (preset + fps +
 * long_edge + quality + max_bitrate_kbps): the relay rebases every configure
 * on `preset`, so an omitted field would silently snap back to the preset.
 */
export function streamConfigureEnvelope(sessionId, payload, id) {
  return envelope('stream.configure', buildStreamSpec(payload), { id, sessionId });
}

export function pingEnvelope(id, echo) {
  return envelope('ping', { echo }, { id });
}

// ---------------------------------------------------------------------------
// Inbound parsing
// ---------------------------------------------------------------------------

/** Parse a text frame from the relay into { ok, msg } or { ok:false, error }. */
export function parseServerMessage(text) {
  if (typeof text !== 'string' || text.length === 0) return { ok: false, error: 'empty' };
  if (text.length > LIMITS.maxControlBytes) return { ok: false, error: 'too_large' };
  let raw;
  try {
    raw = JSON.parse(text);
  } catch {
    return { ok: false, error: 'bad_json' };
  }
  if (!raw || typeof raw !== 'object' || Array.isArray(raw) || typeof raw.type !== 'string' || raw.type.length === 0) {
    return { ok: false, error: 'bad_envelope' };
  }
  return { ok: true, msg: raw };
}

/** Parse a REST error body ({error:{code,message,retryable}}). */
export function parseErrorBody(json) {
  const e = json && typeof json === 'object' ? json.error : null;
  if (!e || typeof e !== 'object' || typeof e.code !== 'string') return { code: 'UNKNOWN', message: '', retryable: false };
  return {
    code: e.code,
    message: typeof e.message === 'string' ? e.message : '',
    retryable: e.retryable === true,
  };
}

// ---------------------------------------------------------------------------
// Close codes (PROTOCOL §11)
// ---------------------------------------------------------------------------

export const CLOSE_CODES = Object.freeze({
  1000: { name: 'NORMAL', text: '连接已关闭', retry: true, clearToken: false },
  1001: { name: 'GOING_AWAY', text: '连接已离开', retry: true, clearToken: false },
  1006: { name: 'ABNORMAL', text: '网络中断', retry: true, clearToken: false },
  1009: { name: 'MESSAGE_TOO_BIG', text: '消息过大被断开', retry: true, clearToken: false },
  1011: { name: 'INTERNAL_ERROR', text: '中继内部错误', retry: true, clearToken: false },
  1012: { name: 'SERVICE_RESTART', text: '中继重启', retry: true, clearToken: false },
  4001: { name: 'AUTH_REQUIRED', text: '未完成身份验证', retry: true, clearToken: false },
  4002: { name: 'AUTH_FAILED', text: '凭据无效或已失效，请重新配对', retry: false, clearToken: true },
  4003: { name: 'PROTOCOL_ERROR', text: '协议错误（消息非法）', retry: true, clearToken: false },
  4004: { name: 'RATE_LIMITED', text: '操作过于频繁，已被限流', retry: true, clearToken: false },
  4005: { name: 'UNSUPPORTED_VERSION', text: '协议版本不兼容', retry: false, clearToken: false },
  4006: { name: 'FORBIDDEN', text: '无权访问（配对可能已被解除）', retry: false, clearToken: false },
  4007: { name: 'SESSION_BUSY', text: '已有未结束的会话', retry: false, clearToken: false },
  4008: { name: 'HOST_OFFLINE', text: '主机不在线', retry: false, clearToken: false },
  4009: { name: 'FRAME_TOO_LARGE', text: '帧过大被断开', retry: true, clearToken: false },
  4010: { name: 'PAYLOAD_TOO_LARGE', text: '控制消息过大', retry: true, clearToken: false },
  4011: { name: 'DEVICE_REPLACED', text: '本控制端已在其他窗口/设备登录', retry: false, clearToken: false },
  4012: { name: 'HEARTBEAT_TIMEOUT', text: '心跳超时，连接已断开', retry: true, clearToken: false },
  4013: { name: 'SESSION_NOT_FOUND', text: '会话不存在或已关闭', retry: false, clearToken: false },
  4014: { name: 'SHUTDOWN', text: '中继正在关闭', retry: true, clearToken: false },
});

/**
 * Describe a WebSocket close: { code, name, text, retry, clearToken }.
 * Unknown codes are treated as retryable network-ish closes (1006-like).
 */
export function describeClose(code) {
  const hit = CLOSE_CODES[code];
  if (hit) return { code, ...hit };
  return { code, name: 'UNKNOWN', text: `连接已断开（${code || 1006}）`, retry: true, clearToken: false };
}

export function isRetryableClose(code) {
  return describeClose(code).retry;
}

// ---------------------------------------------------------------------------
// Error codes → user-facing text (PROTOCOL §12 + REST §5.4)
// ---------------------------------------------------------------------------

export const ERROR_TEXT = Object.freeze({
  INVALID_REQUEST: '请求无效',
  INVALID_ACTION: '输入动作不合法（已丢弃）',
  UNSUPPORTED_ACTION: '主机不支持该操作',
  ACTION_FAILED: '主机执行该操作失败',
  UNSUPPORTED_TYPE: '中继不支持该消息类型',
  UNSUPPORTED_VERSION: '协议版本不兼容',
  AUTH_REQUIRED: '尚未完成身份验证',
  AUTH_FAILED: '凭据无效或已失效，请重新配对',
  FORBIDDEN: '无权访问：尚未与该主机配对，或主机禁止了此操作',
  NOT_FOUND: '未找到（可能已被解除）',
  HOST_OFFLINE: '主机不在线，请确认主机端已打开并联网',
  SESSION_BUSY: '对方或本机已有未结束的会话',
  SESSION_NOT_FOUND: '会话不存在或已结束',
  PAYLOAD_TOO_LARGE: '消息过大',
  FRAME_TOO_LARGE: '帧过大',
  INVALID_FRAME: '收到非法帧（已丢弃）',
  RATE_LIMITED: '操作过于频繁，请稍后再试',
  INTERNAL_ERROR: '中继内部错误',
  DEVICE_REPLACED: '本控制端已在其他窗口/设备登录',
  HEARTBEAT_TIMEOUT: '心跳超时，连接已断开',
  SHUTDOWN: '中继正在关闭',
  PAIR_CODE_INVALID: '配对码不正确',
  PAIR_CODE_EXPIRED: '配对码已过期（5 分钟有效），请在主机端重新生成',
  PAIR_CODE_USED: '配对码已被使用，请在主机端重新生成',
  PAIR_ATTEMPTS_EXCEEDED: '该配对码错误次数过多，已作废，请在主机端重新生成',
  NETWORK_ERROR: '无法连接中继，请检查网络与中继地址',
});

/** Human-readable text for a protocol/REST error code. */
export function describeError(code, detail) {
  const base = ERROR_TEXT[code];
  if (!base) return detail ? `操作失败（${code}）：${detail}` : `操作失败（${code}）`;
  return detail ? `${base}：${detail}` : base;
}

// ---------------------------------------------------------------------------
// session.closed reasons (PROTOCOL §10)
// ---------------------------------------------------------------------------

export const CLOSED_REASON_TEXT = Object.freeze({
  user_closed: '会话已结束',
  rejected: '主机拒绝了本次连接请求',
  timeout: '主机未在 30 秒内响应，请求超时',
  host_disconnected: '主机已离线，会话已断开',
  controller_disconnected: '控制端已离线，会话已断开',
  backend_lost: '主机采集/输入后端已失效，会话已结束',
  relay_shutdown: '中继正在关闭，会话已结束',
  protocol_error: '协议错误，会话已结束',
  unpaired: '配对已被解除，会话已结束',
  busy: '主机正忙，稍后再试',
  unsupported: '主机不支持本次请求',
  user_denied: '主机拒绝了本次连接请求',
});

export function describeClosedReason(reason, detail) {
  if (reason === 'rejected' && detail && CLOSED_REASON_TEXT[detail]) return CLOSED_REASON_TEXT[detail];
  return CLOSED_REASON_TEXT[reason] || `会话已结束（${reason || 'unknown'}）`;
}

// ---------------------------------------------------------------------------
// Mode / backend helpers (PROTOCOL §8)
// ---------------------------------------------------------------------------

export const BACKEND_MODES = Object.freeze(['auto', 'root', 'nonroot']);
export const MODE_LABELS = Object.freeze({ auto: '自动', root: 'root', nonroot: '非 root' });
export const FALLBACK_REASON_TEXT = Object.freeze({
  root_not_granted: '未授予 root 权限',
  root_unavailable: '设备未 root / root 不可用',
  root_denied: 'root 请求被拒绝',
  nonroot_permission_missing: '缺少无障碍/录屏权限',
  nonroot_unsupported: '设备不支持非 root 模式',
  host_forced: '主机端已锁定模式',
  user_choice: '用户选择',
});

export function describeFallbackReason(reason) {
  if (!reason) return '';
  return FALLBACK_REASON_TEXT[reason] || String(reason);
}

export const HOST_PLATFORM_LABELS = Object.freeze({
  windows: 'Windows PC',
  android_phone: 'Android 手机',
  android_tv: 'Android TV',
});
export const CONTROLLER_PLATFORM_LABELS = Object.freeze({ web: '网页', ios: 'iOS', windows: 'Windows', android: 'Android' });

export function hostPlatformLabel(platform) {
  return HOST_PLATFORM_LABELS[platform] || platform || '未知设备';
}
