// Controller state machine. Pure reducer: (state, event) → new state.
//
// `phase` is the UI flow:
//   pairing       – no controller credential (show pairing form)
//   hosts         – credential present, device list (WS may connect in background)
//   requesting    – session.request sent, waiting for host accept / session.opened
//   streaming     – session.opened; frames, input, mode/stream controls available
//   reconnecting  – WS dropped while a session was wanted; auto re-request after hello.ok
//
// `link` is the relay WebSocket state: closed | connecting | authenticating | ready.

import { describeClosedReason, buildStreamSpec, PRESET_NAMES } from './protocol.js?v=20261225b';
import { resolveInputPlan } from './input.js?v=20261225b';

/** Numeric `stream.state` fields (protocol v1.5 adds max_bitrate_kbps, actual_kbps). */
const STREAM_NUMERIC_FIELDS = Object.freeze([
  'fps', 'long_edge', 'quality', 'max_bitrate_kbps', 'actual_fps', 'actual_kbps', 'frame_seq', 'dropped',
]);

/** Coerce numeric stream fields from wire strings; unknown fields pass through. */
export function normalizeStream(raw) {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const out = { ...raw };
  for (const k of STREAM_NUMERIC_FIELDS) {
    if (out[k] === undefined || out[k] === null) continue;
    const n = Number(out[k]);
    if (Number.isFinite(n)) out[k] = n;
  }
  return out;
}

export function initialState(overrides = {}) {
  return {
    phase: 'pairing',
    link: 'closed',
    // identity
    token: null,
    controllerId: null,
    platform: 'web',
    controllerName: '',
    relayBase: '',
    // relay link
    limits: null,
    // data
    hosts: [],
    hostsLoaded: false,
    // session
    desired: null, // {hostDeviceId, hostName, hostPlatform, preset}
    sessionId: null,
    host: null,
    controller: null,
    caps: null,
    stream: null,
    mode: null, // last mode.state payload
    pendingMode: null, // mode requested via mode.set, cleared on next mode.state
    lastClosed: null, // {reason, detail, text}
    // reconnect / notices
    reconnectAttempt: 0,
    reconnectScheduled: false,
    lastClose: null, // {code, name, text, retry}
    notice: null, // {kind:'info'|'error', text}
    ...overrides,
  };
}

function withIdentity(state) {
  return { ...state, phase: state.token ? 'hosts' : 'pairing' };
}

function clearSession(state, patch = {}) {
  return {
    ...state,
    phase: state.token ? 'hosts' : 'pairing',
    desired: null,
    sessionId: null,
    host: null,
    controller: null,
    caps: null,
    stream: null,
    mode: null,
    pendingMode: null,
    reconnectScheduled: false,
    ...patch,
  };
}

function modeFromCaps(caps) {
  const b = caps && typeof caps.backend === 'object' && caps.backend ? caps.backend : null;
  if (!b) return null;
  return {
    requested: b.requested ?? 'auto',
    active: b.active ?? 'none',
    root_available: b.root_available === true,
    fallback_reason: b.fallback_reason ?? null,
    remote_switch_allowed: b.remote_switch_allowed !== false,
    since: null,
    capabilities: caps,
  };
}

/**
 * Reducer. Unknown events return the same state object.
 * Events:
 *   config.loaded {token, controllerId, platform, controllerName, relayBase}
 *   pairing.ok {controllerId, token, platform, controllerName}
 *   logout
 *   ws.connecting | ws.open
 *   ws.hello.ok {limits}
 *   ws.closed {code, name, text, retry, clearToken}
 *   hosts.loaded {hosts}
 *   session.request {hostDeviceId, hostName, hostPlatform, preset}
 *   session.cancel
 *   session.opened {sessionId, host, controller, capabilities, stream}
 *   session.closed {reason, detail}
 *   request.failed {code, text}
 *   mode.request {mode}
 *   mode.state {payload}
 *   stream.state {payload}
 *   notice {kind, text} | notice.clear
 *   reconnect.scheduled | reconnect.unknown
 */
export function reducer(state, ev) {
  if (!ev || typeof ev.type !== 'string') return state;
  switch (ev.type) {
    case 'config.loaded': {
      const token = typeof ev.token === 'string' && ev.token ? ev.token : null;
      const next = {
        ...state,
        token,
        controllerId: token ? ev.controllerId || null : null,
        platform: ev.platform || 'web',
        controllerName: ev.controllerName || '',
        relayBase: ev.relayBase || state.relayBase,
        authLost: false,
      };
      return withIdentity(next);
    }
    case 'pairing.ok': {
      return {
        ...state,
        token: ev.token || null,
        controllerId: ev.controllerId || null,
        platform: ev.platform || state.platform,
        controllerName: ev.controllerName || state.controllerName,
        phase: 'hosts',
        lastClosed: null,
        notice: null,
        authLost: false,
      };
    }
    case 'logout': {
      return initialState({ relayBase: state.relayBase, platform: state.platform });
    }
    case 'ws.connecting': {
      return { ...state, link: 'connecting', reconnectScheduled: false };
    }
    case 'ws.open': {
      return { ...state, link: 'authenticating' };
    }
    case 'ws.hello.ok': {
      let phase = state.phase;
      let reconnectAttempt = 0;
      if (phase === 'reconnecting') phase = state.desired ? 'requesting' : 'hosts';
      const next = { ...state, link: 'ready', limits: ev.limits || state.limits, reconnectAttempt, reconnectScheduled: false, phase };
      return next;
    }
    case 'ws.closed': {
      const clearToken = ev.clearToken === true;
      const base = {
        ...state,
        link: 'closed',
        reconnectScheduled: false,
        lastClose: { code: ev.code, name: ev.name || '', text: ev.text || '', retry: ev.retry !== false },
      };
      if (clearToken) {
        return {
          ...clearSession(base, { authLost: true, notice: { kind: 'error', text: ev.text || '凭据已失效，请重新配对' } }),
          phase: 'pairing', // credential is gone: clearSession saw the old token and picked 'hosts'
          token: null,
          controllerId: null,
          hosts: [],
        };
      }
      const inSession = state.phase === 'streaming' || state.phase === 'requesting';
      if (inSession && ev.retry !== false) {
        return { ...base, phase: 'reconnecting' };
      }
      if (inSession) {
        return clearSession(base, {
          lastClosed: { reason: ev.name || 'connection_lost', detail: null, text: ev.text || '连接已断开' },
          notice: { kind: 'error', text: ev.text || '连接已断开' },
        });
      }
      if (ev.retry === false) {
        return { ...base, notice: { kind: 'error', text: ev.text || '连接已断开' } };
      }
      return base;
    }
    case 'reconnect.scheduled': {
      return { ...state, reconnectScheduled: true, reconnectAttempt: (state.reconnectAttempt || 0) + 1 };
    }
    case 'hosts.loaded': {
      return { ...state, hosts: Array.isArray(ev.hosts) ? ev.hosts : [], hostsLoaded: true };
    }
    case 'session.request': {
      return {
        ...state,
        phase: 'requesting',
        desired: {
          hostDeviceId: ev.hostDeviceId,
          hostName: ev.hostName || '',
          hostPlatform: ev.hostPlatform || '',
          preset: ev.preset || 'balanced',
        },
        sessionId: null,
        host: null,
        controller: null,
        caps: null,
        stream: null,
        mode: null,
        pendingMode: null,
        lastClosed: null,
        reconnectScheduled: false,
      };
    }
    case 'session.cancel': {
      return clearSession(state);
    }
    case 'suspend': {
      // pagehide: the WS is being torn down without waiting for the relay. Keep
      // the desired session so the next hello.ok re-requests it automatically.
      if (state.phase !== 'streaming' && state.phase !== 'requesting') return { ...state, link: 'closed' };
      return {
        ...state,
        phase: state.desired ? 'reconnecting' : 'hosts',
        link: 'closed',
        sessionId: null,
        host: null,
        controller: null,
        caps: null,
        stream: null,
        mode: null,
        pendingMode: null,
        reconnectScheduled: false,
      };
    }
    case 'session.opened': {
      const caps = ev.capabilities || null;
      return {
        ...state,
        phase: 'streaming',
        sessionId: ev.sessionId || null,
        host: ev.host || null,
        controller: ev.controller || null,
        caps,
        stream: normalizeStream(ev.stream),
        mode: modeFromCaps(caps),
        pendingMode: null,
        lastClosed: null,
        notice: null,
      };
    }
    case 'session.closed': {
      const text = describeClosedReason(ev.reason, ev.detail);
      return clearSession(state, { lastClosed: { reason: ev.reason || 'unknown', detail: ev.detail ?? null, text } });
    }
    case 'request.failed': {
      return clearSession(state, { lastClosed: { reason: ev.code || 'error', detail: null, text: ev.text || '连接失败' } });
    }
    case 'mode.request': {
      return { ...state, pendingMode: ev.mode || null };
    }
    case 'mode.state': {
      const payload = ev.payload && typeof ev.payload === 'object' ? ev.payload : null;
      if (!payload) return state;
      return {
        ...state,
        mode: { ...payload },
        caps: payload.capabilities && typeof payload.capabilities === 'object' ? payload.capabilities : state.caps,
        pendingMode: null,
      };
    }
    case 'stream.state': {
      const payload = ev.payload && typeof ev.payload === 'object' ? ev.payload : null;
      const patch = normalizeStream(payload);
      if (!patch) return state;
      return { ...state, stream: { ...(state.stream || {}), ...patch } };
    }
    case 'notice': {
      return { ...state, notice: { kind: ev.kind === 'error' ? 'error' : 'info', text: String(ev.text ?? '') } };
    }
    case 'notice.clear': {
      return state.notice ? { ...state, notice: null } : state;
    }
    default:
      return state;
  }
}

/** Apply a sequence of events (test helper). */
export function reduceAll(state, events) {
  return events.reduce((s, e) => reducer(s, e), state);
}

// ---------------------------------------------------------------------------
// Selectors
// ---------------------------------------------------------------------------

export function selectInputPlan(state) {
  return resolveInputPlan(state.caps);
}

export function selectWatchOnly(state) {
  return state.phase === 'streaming' && selectInputPlan(state).watchOnly;
}

/** Complete stream spec the host is believed to be applying right now. */
export function selectStreamSpec(state) {
  const st = state.stream && typeof state.stream === 'object' ? state.stream : {};
  const preset = PRESET_NAMES.includes(st.preset)
    ? st.preset
    : (state.desired && PRESET_NAMES.includes(state.desired.preset) ? state.desired.preset : 'balanced');
  return buildStreamSpec({
    preset,
    fps: st.fps,
    long_edge: st.long_edge,
    quality: st.quality,
    max_bitrate_kbps: st.max_bitrate_kbps,
  });
}

/** Numbers shown in the HUD / stats panel (actual fps, bitrate, quality). */
export function selectStreamMeters(state) {
  const st = state.stream && typeof state.stream === 'object' ? state.stream : {};
  const num = (v) => {
    if (v === null || v === undefined || v === '') return null;
    const n = Number(v);
    return Number.isFinite(n) ? n : null;
  };
  return {
    preset: typeof st.preset === 'string' ? st.preset : null,
    fps: num(st.fps),
    actualFps: num(st.actual_fps),
    actualKbps: num(st.actual_kbps),
    maxBitrateKbps: num(st.max_bitrate_kbps),
    quality: num(st.quality),
    longEdge: num(st.long_edge),
    adaptive: typeof st.adaptive === 'string' ? st.adaptive : null,
  };
}

/** Capabilities that permit remote backend-mode switching. */
export function selectModeControl(state) {
  const mode = state.mode;
  if (state.phase !== 'streaming' || !mode) return { visible: false, enabled: false, requested: 'auto', active: 'none', remoteSwitchAllowed: false, pending: null };
  const allowed = mode.remote_switch_allowed !== false;
  return {
    visible: true,
    enabled: allowed,
    requested: mode.requested || 'auto',
    active: mode.active || 'none',
    rootAvailable: mode.root_available === true,
    fallbackReason: mode.fallback_reason || null,
    remoteSwitchAllowed: allowed,
    pending: state.pendingMode,
  };
}

export function selectLinkLabel(state) {
  switch (state.link) {
    case 'ready':
      return state.reconnectAttempt > 0 ? `已重连（第 ${state.reconnectAttempt} 次）` : '已连接中继';
    case 'connecting':
      return state.reconnectAttempt > 0 ? `重连中（第 ${state.reconnectAttempt} 次）…` : '连接中继中…';
    case 'authenticating':
      return '验证身份中…';
    default:
      return state.token ? '中继未连接' : '未配对';
  }
}

/** Text for stage overlay when a session is not streaming. */
export function selectStageMessage(state) {
  if (state.phase === 'requesting') {
    const n = state.desired && state.desired.hostName ? state.desired.hostName : '主机';
    return { kind: 'info', text: `正在请求连接 ${n}…`, sub: '请在主机端点击“接受”' };
  }
  if (state.phase === 'reconnecting') {
    return { kind: 'info', text: '连接中断，正在重连…', sub: '网络恢复后将自动重新发起会话请求' };
  }
  if (state.phase === 'streaming' && state.stream && state.stream.screen_available === false) {
    return {
      kind: 'warn',
      text: '主机屏幕暂不可用',
      sub: '主机可能已锁屏或显示器休眠；解锁后会自动恢复画面',
    };
  }
  if (state.phase === 'streaming' && state.caps && selectInputPlan(state).watchOnly) {
    return null; // watch-only uses the banner, not the stage overlay
  }
  if (state.lastClosed && state.phase === 'hosts') {
    return null;
  }
  return null;
}
