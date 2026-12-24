#!/usr/bin/env node
// MOCK relay for E2E harness self-test ONLY.
// It is NOT the product relay (the product relay lives in relay/ and is implemented by relay-dev).
// Purpose: prove that tests/e2e cases + lib (wsraw/api/frames/runner) work end-to-end without
// depending on the Rust build, and act as an executable reference of the protocol edge cases
// the harness asserts. Behaviour follows docs/PROTOCOL.md v1.1 (jpeg_bytes u32 BE @20..23).
//
// Usage: RELAY_PORT=0 RELAY_BIND=127.0.0.1 node tests/e2e/mock/mock-relay.mjs
//        (also accepted as --relay-cmd "tests/e2e/mock/mock-relay.mjs")
import http from 'node:http';
import crypto from 'node:crypto';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const LIMITS = {
  hello_timeout_ms: 5000,
  heartbeat_interval_ms: 10000,
  heartbeat_timeout_ms: 30000,
  invite_timeout_ms: 30000,
  max_control_bytes: 65536,
  max_frame_bytes: 524288,
  max_input_msg_per_sec: 60,
};
const HOST_PLATFORMS = new Set(['windows', 'android_phone', 'android_tv']);
const CTL_PLATFORMS = new Set(['web', 'ios', 'windows', 'android']);
const KEY_CODES = new Set(
  ('Enter Escape Tab Backspace Delete Insert Home End PageUp PageDown ' +
    'ArrowUp ArrowDown ArrowLeft ArrowRight DpadUp DpadDown DpadLeft DpadRight DpadCenter Back Menu Space ' +
    'F1 F2 F3 F4 F5 F6 F7 F8 F9 F10 F11 F12 ' +
    'KeyA KeyB KeyC KeyD KeyE KeyF KeyG KeyH KeyI KeyJ KeyK KeyL KeyM KeyN KeyO KeyP KeyQ KeyR KeyS KeyT KeyU KeyV KeyW KeyX KeyY KeyZ ' +
    'Digit0 Digit1 Digit2 Digit3 Digit4 Digit5 Digit6 Digit7 Digit8 Digit9 ' +
    'Minus Equal BracketLeft BracketRight Backslash Semicolon Quote Backquote Comma Period Slash').split(' '),
);
const MODIFIERS = new Set(['ShiftLeft', 'ShiftRight', 'ControlLeft', 'ControlRight', 'AltLeft', 'AltRight', 'MetaLeft', 'MetaRight']);
const randToken = () => 'rdt_' + crypto.randomBytes(32).toString('base64url');
const randId = (p) => p + '_' + crypto.randomBytes(8).toString('hex');
const now = () => Date.now();
const nowSec = () => now() / 1000;

// ---------------------------------------------------------------------------
// WS framing (server side; RFC 6455, no extensions)
// ---------------------------------------------------------------------------
function encodeFrame(opcode, payload) {
  const len = payload.length;
  let head;
  if (len < 126) {
    head = Buffer.from([0x80 | opcode, len]);
  } else if (len < 65536) {
    head = Buffer.alloc(4);
    head[0] = 0x80 | opcode;
    head[1] = 126;
    head.writeUInt16BE(len, 2);
  } else {
    head = Buffer.alloc(10);
    head[0] = 0x80 | opcode;
    head[1] = 127;
    head.writeBigUInt64BE(BigInt(len), 2);
  }
  return Buffer.concat([head, payload]);
}

function tryParseFrames(buf) {
  const frames = [];
  let off = 0;
  while (buf.length - off >= 2) {
    const b0 = buf[off];
    const b1 = buf[off + 1];
    const opcode = b0 & 0x0f;
    const masked = (b1 & 0x80) !== 0;
    let len = b1 & 0x7f;
    let p = off + 2;
    if (len === 126) {
      if (buf.length - p < 2) break;
      len = buf.readUInt16BE(p);
      p += 2;
    } else if (len === 127) {
      if (buf.length - p < 8) break;
      const big = buf.readBigUInt64BE(p);
      if (big > BigInt(64 * 1024 * 1024)) throw new Error('ws frame too big');
      len = Number(big);
      p += 8;
    }
    const maskLen = masked ? 4 : 0;
    if (buf.length - p < maskLen + len) break;
    const mask = masked ? buf.subarray(p, p + 4) : null;
    p += maskLen;
    const payload = Buffer.from(buf.subarray(p, p + len));
    if (mask) for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i & 3];
    frames.push({ opcode, payload });
    off = p + len;
  }
  return { frames, rest: buf.subarray(off) };
}

// ---------------------------------------------------------------------------
export function createMockRelay({ port = 0, pairTtlMs = 300000, quiet = true } = {}) {
  const devices = new Map(); // device_id -> {device_id, token, name, platform, ws, pairings: Map(cid -> {paired_at})}
  const controllers = new Map(); // controller_id -> {controller_id, token, name, platform, ws, hosts: Map(did -> {paired_at})}
  const codes = new Map(); // code -> {device_id, created_at, expires_at, used, burned}
  const sessions = new Map(); // sid -> session
  const hostSession = new Map(); // device_id -> sid (PENDING/ACTIVE)
  const ctlSession = new Map(); // controller_id -> sid
  const ipFailures = new Map(); // ip -> [ts] wrong-claim failures (sliding 60s)
  const ipClaims = new Map(); // ip -> [ts] claim attempts (10/min)
  const ipRegister = new Map(); // ip -> [ts] (5/min)
  const codeCreateByDevice = new Map(); // device_id -> [ts] (1/5s, 10/h)
  const registerByIp = ipRegister;
  const log = (...a) => {
    if (!quiet || process.env.MOCK_RELAY_LOG === '1') console.error('[mock-relay]', ...a);
  };

  const sendJson = (conn, obj) => sendRawWs(conn, 1, Buffer.from(JSON.stringify(obj), 'utf8'));

  function sendRawWs(conn, opcode, payload) {
    if (!conn || conn.destroyed) return;
    try {
      conn.socket.write(encodeFrame(opcode, payload));
    } catch {}
  }

  let errSeq = 0;
  function sendError(conn, code, { ref, message = '', retryable = false, extra } = {}) {
    errSeq += 1;
    const payload = { code, message: message || code.toLowerCase(), retryable };
    if (ref !== undefined && ref !== null) payload.ref = ref;
    if (extra) Object.assign(payload, extra);
    sendJson(conn, { type: 'error', id: `e-${errSeq}`, payload });
  }

  function closeConn(conn, code, reason = '') {
    if (!conn || conn.closed) return;
    conn.closed = true;
    const rb = Buffer.from(reason, 'utf8');
    const payload = Buffer.alloc(2 + rb.length);
    payload.writeUInt16BE(code, 0);
    rb.copy(payload, 2);
    sendRawWs(conn, 8, payload);
    cleanupConn(conn);
    try {
      conn.socket.end();
      setTimeout(() => {
        try {
          conn.socket.destroy();
        } catch {}
      }, 150).unref?.();
    } catch {}
  }

  function cleanupConn(conn) {
    if (conn.cleaned) return;
    conn.cleaned = true;
    if (conn.timer) clearTimeout(conn.timer);
    if (!conn.authed) return;
    const ident = conn.role === 'host' ? devices.get(conn.id) : controllers.get(conn.id);
    if (ident && ident.ws === conn) {
      ident.ws = null;
      for (const s of [...sessions.values()]) {
        if (s.state === 'CLOSED') continue;
        if (conn.role === 'host' && s.hostId === conn.id) closeSession(s, 'host_disconnected', null);
        else if (conn.role === 'controller' && s.controllerId === conn.id) closeSession(s, 'controller_disconnected', null);
      }
    }
  }

  // --- session helpers ------------------------------------------------------
  function closeSession(s, reason, detail = null) {
    if (!s || s.state === 'CLOSED') return;
    s.state = 'CLOSED';
    if (s.timer) clearTimeout(s.timer);
    sessions.delete(s.sid);
    if (hostSession.get(s.hostId) === s.sid) hostSession.delete(s.hostId);
    if (ctlSession.get(s.controllerId) === s.sid) ctlSession.delete(s.controllerId);
    const msg = { type: 'session.closed', session_id: s.sid, payload: { reason, detail: detail ?? null } };
    sendHost(s.hostId, msg);
    sendController(s.controllerId, msg);
  }

  function sendHost(deviceId, obj) {
    const d = devices.get(deviceId);
    if (d?.ws && d.ws.authed && !d.ws.closed) sendJson(d.ws, obj);
  }
  function sendController(cid, obj) {
    const c = controllers.get(cid);
    if (c?.ws && c.ws.authed && !c.ws.closed) sendJson(c.ws, obj);
  }
  function peekHost(deviceId) {
    const d = devices.get(deviceId);
    return d?.ws && !d.ws.closed ? d.ws : null;
  }
  function peekController(cid) {
    const c = controllers.get(cid);
    return c?.ws && !c.ws.closed ? c.ws : null;
  }

  function hostView(d) {
    return { device_id: d.device_id, name: d.name, platform: d.platform };
  }
  function ctlView(c) {
    return { controller_id: c.controller_id, name: c.name, platform: c.platform };
  }

  function endSessionByOwner(s, reason) {
    closeSession(s, reason, null);
  }

  // --- input validation (§6) ------------------------------------------------
  function num01(v) {
    return typeof v === 'number' && Number.isFinite(v) && v >= 0 && v <= 1;
  }
  function isInt(v) {
    return typeof v === 'number' && Number.isInteger(v);
  }
  function validateAction(a) {
    if (!a || typeof a !== 'object' || Array.isArray(a)) return 'action must be an object';
    switch (a.kind) {
      case 'pointer.move':
        if (!num01(a.x) || !num01(a.y)) return 'move x/y out of range';
        return null;
      case 'pointer.click':
        if (!num01(a.x) || !num01(a.y)) return 'click x/y out of range';
        if (a.button !== undefined && !['left', 'right', 'middle'].includes(a.button)) return 'bad button';
        if (a.count !== undefined && ![1, 2].includes(a.count)) return 'bad count';
        return null;
      case 'pointer.down':
      case 'pointer.up':
        if (!num01(a.x) || !num01(a.y)) return 'x/y out of range';
        if (a.button !== undefined && !['left', 'right', 'middle'].includes(a.button)) return 'bad button';
        return null;
      case 'pointer.scroll': {
        if (!num01(a.x) || !num01(a.y)) return 'scroll x/y out of range';
        const dx = a.delta_x === undefined ? 0 : a.delta_x;
        const dy = a.delta_y === undefined ? 0 : a.delta_y;
        if (!isInt(dx) || !isInt(dy)) return 'delta must be int';
        if (dx < -20 || dx > 20 || dy < -20 || dy > 20) return 'delta out of range';
        if (dx === 0 && dy === 0) return 'delta both zero';
        return null;
      }
      case 'pointer.drag':
        if (!num01(a.from_x) || !num01(a.from_y) || !num01(a.to_x) || !num01(a.to_y)) return 'drag coords out of range';
        if (a.duration_ms !== undefined && (!isInt(a.duration_ms) || a.duration_ms < 50 || a.duration_ms > 3000)) return 'duration_ms out of range';
        return null;
      case 'key': {
        if (typeof a.code !== 'string' || !KEY_CODES.has(a.code)) return 'unknown key code';
        if (a.action !== undefined && !['press', 'down', 'up'].includes(a.action)) return 'bad key action';
        if (a.modifiers !== undefined) {
          if (!Array.isArray(a.modifiers)) return 'modifiers must be array';
          if (a.modifiers.length > 4) return 'too many modifiers';
          const seen = new Set();
          for (const m of a.modifiers) {
            if (!MODIFIERS.has(m)) return 'bad modifier';
            if (seen.has(m)) return 'duplicate modifier';
            seen.add(m);
          }
        }
        return null;
      }
      case 'text': {
        if (typeof a.text !== 'string') return 'text must be string';
        const scalars = [...a.text];
        if (scalars.length < 1 || scalars.length > 1024) return 'text length out of range';
        if (Buffer.byteLength(a.text, 'utf8') > 4096) return 'text utf8 too large';
        for (const ch of scalars) {
          const cp = ch.codePointAt(0);
          if (cp === 0x09 || cp === 0x0a) continue;
          if (cp < 0x20 || (cp >= 0x7f && cp <= 0x9f)) return 'control char not allowed';
        }
        return null;
      }
      default:
        return 'unknown kind';
    }
  }

  // --- frame validation (§7) ------------------------------------------------
  function validateFrame(buf) {
    if (buf.length > 524288) return { code: 'FRAME_TOO_LARGE' };
    if (buf.length < 28) return { invalid: 'too short' };
    if (buf[0] !== 0x52 || buf[1] !== 0x44) return { invalid: 'bad magic' };
    if (buf[2] !== 1) return { invalid: 'bad version' };
    if ((buf[3] & 0xfe) !== 0 || (buf[3] & 1) !== 1) return { invalid: 'bad flags' };
    const seq = buf.readUInt32BE(4);
    void seq;
    const w = buf.readUInt16BE(16);
    const h = buf.readUInt16BE(18);
    if (w < 1 || w > 7680 || h < 1 || h > 7680) return { invalid: 'bad dimensions' };
    const jb = buf.readUInt32BE(20);
    if (jb < 4 || jb > 524264) return { invalid: 'bad jpeg_bytes' };
    if (jb !== buf.length - 24) return { invalid: 'jpeg_bytes != len-24' };
    if (buf[24] !== 0xff || buf[25] !== 0xd8) return { invalid: 'missing SOI' };
    if (buf[buf.length - 2] !== 0xff || buf[buf.length - 1] !== 0xd9) return { invalid: 'missing EOI' };
    return null;
  }

  // --- sessions -------------------------------------------------------------
  let sessionSeq = 0;
  function handleSessionRequest(conn, msg) {
    const c = controllers.get(conn.id);
    const p = msg.payload || {};
    const hostId = p.host_device_id;
    const ref = msg.id;
    if (typeof hostId !== 'string') return sendError(conn, 'INVALID_REQUEST', { ref });
    const host = devices.get(hostId);
    if (!host || !c.hosts.has(hostId)) return sendError(conn, 'FORBIDDEN', { ref, message: 'not paired with host' });
    if (!peekHost(hostId)) return sendError(conn, 'HOST_OFFLINE', { ref, retryable: true, message: 'host offline' });
    if (hostSession.has(hostId)) return sendError(conn, 'SESSION_BUSY', { ref, message: 'host busy' });
    if (ctlSession.has(c.controller_id)) return sendError(conn, 'SESSION_BUSY', { ref, message: 'controller busy' });
    let preset = p.stream?.preset ?? 'balanced';
    if (!['low', 'balanced', 'high'].includes(preset)) preset = 'balanced';
    sessionSeq += 1;
    const sid = 'ses_' + crypto.randomBytes(8).toString('hex');
    const s = {
      sid,
      hostId,
      controllerId: c.controller_id,
      state: 'PENDING',
      preset,
      createdAt: now(),
      caps: null,
      stream: null,
      timer: null,
      // per-session rate limiters
      inputTokens: 120,
      inputRefillAt: nowSec(),
      inputOverSince: 0,
      cfgTimes: [],
      modeSetTimes: [],
    };
    sessions.set(sid, s);
    hostSession.set(hostId, sid);
    ctlSession.set(c.controller_id, sid);
    s.timer = setTimeout(() => {
      closeSession(s, 'timeout', null);
    }, LIMITS.invite_timeout_ms);
    s.timer.unref?.();
    sendHost(hostId, {
      type: 'session.invite',
      session_id: sid,
      payload: { controller: ctlView(c), requested: { preset } },
    });
  }

  function handleSessionAccept(conn, msg) {
    const s = sessions.get(msg.session_id);
    const p = msg.payload || {};
    if (!s || s.hostId !== conn.id) return sendError(conn, 'SESSION_NOT_FOUND', { ref: msg.id });
    if (s.state !== 'PENDING') return sendError(conn, 'INVALID_REQUEST', { ref: msg.id, message: 'not pending' });
    if (!p.capabilities || typeof p.capabilities !== 'object' || !p.stream || typeof p.stream !== 'object') {
      return sendError(conn, 'INVALID_REQUEST', { ref: msg.id });
    }
    if (s.timer) clearTimeout(s.timer);
    s.state = 'ACTIVE';
    s.caps = p.capabilities;
    const st = p.stream;
    s.stream = {
      preset: st.preset ?? s.preset,
      fps: st.fps ?? 12,
      long_edge: st.long_edge ?? 960,
      quality: st.quality ?? 65,
      actual_fps: st.actual_fps ?? 0,
      frame_seq: st.frame_seq ?? 0,
      dropped: st.dropped ?? 0,
      adaptive: st.adaptive ?? 'none',
    };
    const host = devices.get(s.hostId);
    const c = controllers.get(s.controllerId);
    const basePayload = {
      host: hostView(host),
      controller: ctlView(c),
      capabilities: s.caps,
      stream: s.stream,
      limits: { max_frame_bytes: 524288, max_stream_fps: 20, max_input_msg_per_sec: 60 },
    };
    sendController(s.controllerId, { type: 'session.opened', session_id: s.sid, payload: basePayload });
    sendHost(s.hostId, { type: 'session.opened', session_id: s.sid, payload: basePayload });
  }

  function handleSessionReject(conn, msg) {
    const s = sessions.get(msg.session_id);
    const p = msg.payload || {};
    if (!s || s.hostId !== conn.id) return sendError(conn, 'SESSION_NOT_FOUND', { ref: msg.id });
    if (s.state !== 'PENDING') return sendError(conn, 'INVALID_REQUEST', { ref: msg.id });
    const reason = ['user_denied', 'busy', 'unsupported'].includes(p.reason) ? p.reason : 'user_denied';
    closeSession(s, 'rejected', reason);
  }

  function handleSessionClose(conn, msg) {
    const s = sessions.get(msg.session_id);
    if (!s) return sendError(conn, 'SESSION_NOT_FOUND', { ref: msg.id });
    const isMember = (conn.role === 'host' && s.hostId === conn.id) || (conn.role === 'controller' && s.controllerId === conn.id);
    if (!isMember) return sendError(conn, 'SESSION_NOT_FOUND', { ref: msg.id, message: 'not a session member' });
    const reason = msg.payload?.reason || 'user_closed';
    closeSession(s, reason === 'user_closed' ? 'user_closed' : reason, null);
  }

  function requireActiveSession(conn, msg, { hostSide = false } = {}) {
    const s = sessions.get(msg.session_id);
    const ref = msg.id;
    if (!s || s.state !== 'ACTIVE') {
      sendError(conn, 'SESSION_NOT_FOUND', { ref });
      return null;
    }
    const member = hostSide ? conn.role === 'host' && s.hostId === conn.id : conn.role === 'controller' && s.controllerId === conn.id;
    if (!member) {
      sendError(conn, 'SESSION_NOT_FOUND', { ref, message: 'not a session member' });
      return null;
    }
    return s;
  }

  // --- authed message handlers ----------------------------------------------
  function handleAuthedText(conn, msg, rawLen) {
    const type = msg.type;
    const ref = msg.id;
    if (rawLen > LIMITS.max_control_bytes) {
      return sendError(conn, 'PAYLOAD_TOO_LARGE', { ref, message: 'control message exceeds 64KiB' });
    }
    if (typeof type !== 'string' || !msg.payload || typeof msg.payload !== 'object') {
      return sendError(conn, 'INVALID_REQUEST', { ref });
    }

    switch (type) {
      case 'ping':
        return sendJson(conn, { type: 'pong', id: ref, payload: msg.payload });
      case 'session.request': {
        if (conn.role !== 'controller') return sendError(conn, 'FORBIDDEN', { ref, message: 'only controller can request a session' });
        return handleSessionRequest(conn, msg);
      }
      case 'session.accept': {
        if (conn.role !== 'host') return sendError(conn, 'FORBIDDEN', { ref });
        return handleSessionAccept(conn, msg);
      }
      case 'session.reject': {
        if (conn.role !== 'host') return sendError(conn, 'FORBIDDEN', { ref });
        return handleSessionReject(conn, msg);
      }
      case 'session.close':
        return handleSessionClose(conn, msg);
      case 'session.cancel': {
        const s = sessions.get(msg.session_id);
        if (!s || conn.role !== 'controller' || s.controllerId !== conn.id) return sendError(conn, 'SESSION_NOT_FOUND', { ref });
        return closeSession(s, 'user_closed', null);
      }
      case 'input': {
        const s = requireActiveSession(conn, msg);
        if (!s) return;
        const action = msg.payload?.action;
        const bad = validateAction(action);
        if (bad) return sendError(conn, 'INVALID_ACTION', { ref, message: bad });
        // 1 s sliding window over inbound input messages: >60/s → RATE_LIMITED (drop);
        // continuously over the limit for 5 s → close 4004.
        const t = now();
        if (!Array.isArray(s.inputTimes)) s.inputTimes = [];
        s.inputTimes = s.inputTimes.filter((x) => t - x < 1000);
        s.inputTimes.push(t);
        if (s.inputTimes.length > 60) {
          if (!s.inputOverSince) s.inputOverSince = t;
          sendError(conn, 'RATE_LIMITED', { ref, retryable: true, message: 'input rate exceeded' });
          if (t - s.inputOverSince >= 5000) {
            log('input flood → close 4004', 'over since', s.inputOverSince, 'now', t);
            closeConn(conn, 4004, 'RATE_LIMITED');
          }
          return;
        }
        s.inputOverSince = 0;
        return sendHost(s.hostId, { type: 'input', id: ref, session_id: s.sid, payload: msg.payload });
      }
      case 'stream.configure': {
        const s = requireActiveSession(conn, msg);
        if (!s) return;
        const t = now();
        s.cfgTimes = s.cfgTimes.filter((x) => t - x < 1000);
        if (s.cfgTimes.length >= 5) {
          return sendError(conn, 'RATE_LIMITED', { ref, retryable: true, message: 'stream.configure rate exceeded', extra: { retry_after_ms: 1000 - (t - s.cfgTimes[0]) } });
        }
        s.cfgTimes.push(t);
        return sendHost(s.hostId, { type: 'stream.configure', id: ref, session_id: s.sid, payload: msg.payload });
      }
      case 'stream.state': {
        const s = requireActiveSession(conn, msg, { hostSide: true });
        if (!s) return;
        return sendController(s.controllerId, { type: 'stream.state', session_id: s.sid, payload: msg.payload });
      }
      case 'mode.get':
      case 'mode.set': {
        const s = requireActiveSession(conn, msg);
        if (!s) return;
        if (type === 'mode.set') {
          const t = now();
          s.modeSetTimes = s.modeSetTimes.filter((x) => t - x < 2000);
          if (s.modeSetTimes.length >= 1) {
            return sendError(conn, 'RATE_LIMITED', { ref, retryable: true, message: 'mode.set rate exceeded', extra: { retry_after_ms: 2000 - (t - s.modeSetTimes[0]) } });
          }
          s.modeSetTimes.push(t);
          const mode = msg.payload?.mode;
          if (!['auto', 'root', 'nonroot'].includes(mode)) return sendError(conn, 'INVALID_REQUEST', { ref, message: 'bad mode' });
          if (s.caps?.backend?.remote_switch_allowed === false) {
            sendError(conn, 'FORBIDDEN', { ref, message: 'remote switching disabled by host' });
            return sendController(s.controllerId, {
              type: 'mode.state',
              session_id: s.sid,
              payload: {
                requested: s.caps.backend.requested,
                active: s.caps.backend.active,
                root_available: s.caps.backend.root_available,
                fallback_reason: s.caps.backend.fallback_reason,
                remote_switch_allowed: false,
                since: now(),
                capabilities: s.caps,
              },
            });
          }
        }
        return sendHost(s.hostId, { type, id: ref, session_id: s.sid, payload: msg.payload });
      }
      case 'mode.state': {
        const s = requireActiveSession(conn, msg, { hostSide: true });
        if (!s) return;
        return sendController(s.controllerId, { type: 'mode.state', session_id: s.sid, payload: msg.payload });
      }
      case 'error': {
        // host -> relay -> controller (e.g. UNSUPPORTED_ACTION for an input)
        const s = sessions.get(msg.session_id);
        if (!s) return;
        if (conn.role === 'host' && s.hostId === conn.id) {
          return sendController(s.controllerId, { type: 'error', id: ref, session_id: s.sid, payload: msg.payload });
        }
        return;
      }
      default:
        return sendError(conn, 'UNSUPPORTED_TYPE', { ref, message: `unknown type ${type}` });
    }
  }

  function handleHostBinary(conn, buf) {
    const v = validateFrame(buf);
    const ref = undefined;
    if (v) {
      const verdict = v.code === 'FRAME_TOO_LARGE' ? 'FRAME_TOO_LARGE' : 'INVALID_FRAME';
      // rate-limit INVALID_FRAME errors to 1/s per connection
      conn.invalidFrames = (conn.invalidFrames || []).filter((t) => now() - t < 10000);
      conn.invalidFrames.push(now());
      const canEmit = !conn.lastInvalidErrAt || now() - conn.lastInvalidErrAt >= 1000;
      if (canEmit) {
        conn.lastInvalidErrAt = now();
        sendError(conn, verdict, { ref, retryable: verdict === 'INVALID_FRAME' ? false : false, message: v.invalid || verdict });
      }
      if (verdict === 'FRAME_TOO_LARGE') {
        closeConn(conn, 4009, 'FRAME_TOO_LARGE');
        return;
      }
      if (conn.invalidFrames.length >= 10) {
        closeConn(conn, 4003, 'PROTOCOL_ERROR');
      }
      return;
    }
    // find the host's ACTIVE session
    const sid = hostSession.get(conn.id);
    const s = sid ? sessions.get(sid) : null;
    if (!s || s.state !== 'ACTIVE') return; // frames outside a session are dropped
    sendRawWs(peekController(s.controllerId), 2, buf);
  }

  // --- WS connect -----------------------------------------------------------
  function onConnection(socket) {
    const conn = {
      socket,
      buf: Buffer.alloc(0),
      authed: false,
      role: null,
      id: null,
      closed: false,
      cleaned: false,
      destroyed: false,
      invalidFrames: [],
      lastInvalidErrAt: 0,
      timer: null,
    };
    conn.timer = setTimeout(() => {
      if (!conn.authed && !conn.closed) {
        sendError(conn, 'AUTH_REQUIRED', { message: 'hello timeout' });
        closeConn(conn, 4001, 'AUTH_REQUIRED');
      }
    }, LIMITS.hello_timeout_ms);
    conn.timer.unref?.();

    socket.on('data', (chunk) => {
      conn.buf = Buffer.concat([conn.buf, chunk]);
      let parsed;
      try {
        parsed = tryParseFrames(conn.buf);
      } catch {
        socket.destroy();
        conn.destroyed = true;
        cleanupConn(conn);
        return;
      }
      conn.buf = parsed.rest;
      for (const f of parsed.frames) {
        if (conn.closed) break;
        onWsFrame(conn, f);
      }
    });
    socket.on('close', () => {
      log('socket close', conn.role, conn.id, Date.now() % 100000);
      conn.destroyed = true;
      cleanupConn(conn);
    });
    socket.on('end', () => {
      log('socket end', conn.role, conn.id);
      conn.destroyed = true;
      cleanupConn(conn);
      try {
        socket.end();
      } catch {}
    });
    socket.on('error', (e) => {
      log('socket error', conn.role, conn.id, e && e.message);
      conn.destroyed = true;
      cleanupConn(conn);
    });
  }

  function onWsFrame(conn, f) {
    if (f.opcode === 0x8) {
      // client close
      if (!conn.closed) {
        conn.closed = true;
        try {
          sendRawWs(conn, 8, f.payload.subarray(0, 2));
          conn.socket.end();
        } catch {}
      }
      cleanupConn(conn);
      return;
    }
    if (f.opcode === 0x9) {
      sendRawWs(conn, 0xa, f.payload);
      return;
    }
    if (f.opcode === 0xa) return;
    if (f.opcode === 2) {
      // binary
      if (f.payload.length > 1048576) return closeConn(conn, 1009, 'message too big');
      if (!conn.authed) {
        sendError(conn, 'AUTH_REQUIRED', {});
        return closeConn(conn, 4001, 'AUTH_REQUIRED');
      }
      if (conn.role === 'controller') {
        sendError(conn, 'FORBIDDEN', { message: 'controller must not send binary frames' });
        return closeConn(conn, 4006, 'FORBIDDEN');
      }
      return handleHostBinary(conn, f.payload);
    }
    if (f.opcode === 1) {
      if (f.payload.length > 1048576) return closeConn(conn, 1009, 'message too big');
      onText(conn, f.payload);
      return;
    }
    // ping from client uses opcode 9; ignore others
  }

  function onText(conn, payload) {
    let msg;
    try {
      msg = JSON.parse(payload.toString('utf8'));
    } catch {
      if (!conn.authed) return closeConn(conn, 4003, 'PROTOCOL_ERROR');
      return sendError(conn, 'INVALID_REQUEST', { message: 'malformed json' });
    }
    if (!msg || typeof msg !== 'object' || Array.isArray(msg)) {
      if (!conn.authed) return closeConn(conn, 4003, 'PROTOCOL_ERROR');
      return sendError(conn, 'INVALID_REQUEST', {});
    }
    if (!conn.authed) return handleHello(conn, msg);
    return handleAuthedText(conn, msg, payload.length);
  }

  function handleHello(conn, msg) {
    const p = msg.payload || {};
    if (msg.type !== 'hello') {
      sendError(conn, 'AUTH_REQUIRED', { message: 'first message must be hello' });
      return closeConn(conn, 4001, 'AUTH_REQUIRED');
    }
    if (p.proto !== 1) {
      sendError(conn, 'UNSUPPORTED_VERSION', { message: 'proto must be 1' });
      return closeConn(conn, 4005, 'UNSUPPORTED_VERSION');
    }
    const fail = (why) => {
      sendError(conn, 'AUTH_FAILED', { message: why });
      closeConn(conn, 4002, 'AUTH_FAILED');
    };
    if (p.role !== 'host' && p.role !== 'controller') return fail('bad role');
    if (typeof p.token !== 'string' || p.token.length === 0) return fail('missing token');
    if (!p.client || typeof p.client !== 'object' || typeof p.client.platform !== 'string' || typeof p.client.name !== 'string') {
      return fail('bad client');
    }
    if (p.role === 'host') {
      if (typeof p.device_id !== 'string') return fail('missing device_id');
      if ('controller_id' in p) return fail('host hello carries controller_id');
      const d = devices.get(p.device_id);
      if (!d || d.token !== p.token) return fail('bad token/device');
      if (p.client.platform !== d.platform) return fail('platform mismatch');
      // replace existing connection
      const old = d.ws;
      conn.authed = true;
      conn.role = 'host';
      conn.id = d.device_id;
      if (conn.timer) clearTimeout(conn.timer);
      d.ws = conn;
      if (old && old !== conn && !old.closed) {
        old.replaced = true;
        closeConn(old, 4011, 'DEVICE_REPLACED');
      }
      sendJson(conn, {
        type: 'hello.ok',
        id: msg.id,
        payload: { proto: 1, role: 'host', device_id: d.device_id, server_time: now(), limits: LIMITS },
      });
      return;
    }
    // controller
    if (typeof p.controller_id !== 'string') return fail('missing controller_id');
    if ('device_id' in p) return fail('controller hello carries device_id');
    const c = controllers.get(p.controller_id);
    if (!c || c.token !== p.token) return fail('bad token/controller');
    if (p.client.platform !== c.platform) return fail('platform mismatch');
    const old = c.ws;
    conn.authed = true;
    conn.role = 'controller';
    conn.id = c.controller_id;
    if (conn.timer) clearTimeout(conn.timer);
    c.ws = conn;
    if (old && old !== conn && !old.closed) {
      old.replaced = true;
      closeConn(old, 4011, 'DEVICE_REPLACED');
    }
    sendJson(conn, {
      type: 'hello.ok',
      id: msg.id,
      payload: { proto: 1, role: 'controller', controller_id: c.controller_id, server_time: now(), limits: LIMITS },
    });
  }

  // -------------------------------------------------------------------------
  // HTTP (REST)
  // -------------------------------------------------------------------------
  function writeJson(res, status, obj) {
    const body = JSON.stringify(obj);
    res.writeHead(status, { 'Content-Type': 'application/json; charset=utf-8', 'Content-Length': Buffer.byteLength(body) });
    res.end(body);
  }
  function restError(res, status, code, message, retryable = false, headers = undefined) {
    if (headers) for (const [k, v] of Object.entries(headers)) res.setHeader(k, v);
    writeJson(res, status, { error: { code, message, retryable } });
  }
  function readBody(req) {
    return new Promise((resolve) => {
      const chunks = [];
      let n = 0;
      req.on('data', (c) => {
        n += c.length;
        if (n > 1024 * 1024) {
          req.destroy();
          return;
        }
        chunks.push(c);
      });
      req.on('end', () => resolve(Buffer.concat(chunks).toString('utf8')));
      req.on('error', () => resolve(''));
    });
  }
  function clientIp(req) {
    return req.socket.remoteAddress || '127.0.0.1';
  }
  function bearer(req) {
    const h = req.headers['authorization'] || '';
    const m = /^Bearer\s+(.+)$/.exec(h);
    return m ? m[1] : null;
  }
  function authRole(req, res, role) {
    const tok = bearer(req);
    if (!tok) {
      restError(res, 401, 'AUTH_REQUIRED', 'missing bearer token');
      return null;
    }
    if (role === 'host') {
      const d = [...devices.values()].find((x) => x.token === tok);
      if (!d) {
        const c = [...controllers.values()].find((x) => x.token === tok);
        if (c) {
          restError(res, 403, 'FORBIDDEN', 'controller token cannot access host endpoint');
          return null;
        }
        restError(res, 401, 'AUTH_FAILED', 'invalid token');
        return null;
      }
      return { role: 'host', ident: d };
    }
    const c = [...controllers.values()].find((x) => x.token === tok);
    if (!c) {
      const d = [...devices.values()].find((x) => x.token === tok);
      if (d) {
        restError(res, 403, 'FORBIDDEN', 'host token cannot access controller endpoint');
        return null;
      }
      restError(res, 401, 'AUTH_FAILED', 'invalid token');
      return null;
    }
    return { role: 'controller', ident: c };
  }
  function windowAdd(map, key, windowMs) {
    const t = now();
    const arr = (map.get(key) || []).filter((x) => t - x < windowMs);
    map.set(key, arr);
    return arr;
  }

  async function handleHttp(req, res) {
    const url = new URL(req.url, 'http://x');
    const p = url.pathname;
    const method = req.method;

    if (method === 'GET' && p === '/healthz') {
      let online = 0;
      for (const d of devices.values()) if (d.ws && !d.ws.closed) online += 1;
      return writeJson(res, 200, { status: 'ok', proto: 1, time: now(), devices_online: online });
    }

    if (method === 'POST' && p === '/api/v1/devices/register') {
      const ip = clientIp(req);
      const reg = windowAdd(registerByIp, ip, 60000);
      if (reg.length >= 5) return restError(res, 429, 'RATE_LIMITED', 'register rate exceeded', true);
      reg.push(now());
      const raw = await readBody(req);
      let body;
      try {
        body = JSON.parse(raw || '{}');
      } catch {
        return restError(res, 400, 'INVALID_REQUEST', 'malformed json');
      }
      const name = typeof body.name === 'string' ? body.name.trim() : '';
      if (name.length < 1 || name.length > 64 || /[\u0000-\u001f\u007f]/.test(name)) return restError(res, 400, 'INVALID_REQUEST', 'bad name');
      if (!HOST_PLATFORMS.has(body.platform)) return restError(res, 400, 'INVALID_REQUEST', 'bad platform');
      if (body.client_version !== undefined && (typeof body.client_version !== 'string' || body.client_version.length > 32)) {
        return restError(res, 400, 'INVALID_REQUEST', 'bad client_version');
      }
      const d = {
        device_id: randId('dev'),
        token: randToken(),
        name,
        platform: body.platform,
        ws: null,
        pairings: new Map(),
      };
      devices.set(d.device_id, d);
      return writeJson(res, 201, { device_id: d.device_id, device_token: d.token, proto: 1, server_time: now() });
    }

    if (method === 'POST' && p === '/api/v1/devices/token/rotate') {
      const a = authRole(req, res, 'host');
      if (!a) return;
      const d = a.ident;
      const oldWs = d.ws;
      d.token = randToken();
      if (oldWs && !oldWs.closed) {
        oldWs.superseded = true;
        closeConn(oldWs, 4002, 'AUTH_FAILED');
      }
      return writeJson(res, 200, { device_id: d.device_id, device_token: d.token });
    }

    if (method === 'POST' && p === '/api/v1/pairing/codes') {
      const a = authRole(req, res, 'host');
      if (!a) return;
      const d = a.ident;
      const t = now();
      const perDev = (codeCreateByDevice.get(d.device_id) || []).filter((x) => t - x < 3600000);
      if (perDev.some((x) => t - x < 5000)) {
        const wait = 5000 - (t - perDev[perDev.length - 1]);
        return restError(res, 429, 'RATE_LIMITED', 'pairing code rate exceeded', true, { 'Retry-After': String(Math.ceil(wait / 1000)) });
      }
      if (perDev.length >= 10) return restError(res, 429, 'RATE_LIMITED', 'pairing code hourly limit exceeded', true);
      perDev.push(t);
      codeCreateByDevice.set(d.device_id, perDev);
      // creating a new code invalidates any previous unused codes of this device
      for (const [code, rec] of codes) {
        if (rec.device_id === d.device_id && !rec.used) codes.delete(code);
      }
      let code;
      do {
        code = String(crypto.randomInt(0, 1000000)).padStart(6, '0');
      } while (codes.has(code));
      const expires_at = t + pairTtlMs;
      codes.set(code, { device_id: d.device_id, created_at: t, expires_at, used: false, burned: false });
      return writeJson(res, 201, { code, expires_at, ttl_s: Math.round(pairTtlMs / 1000) });
    }

    if (method === 'POST' && p === '/api/v1/pairing/claim') {
      const ip = clientIp(req);
      const claims = windowAdd(ipClaims, ip, 60000);
      if (claims.length >= 10) return restError(res, 429, 'RATE_LIMITED', 'claim rate exceeded', true);
      claims.push(now());
      const raw = await readBody(req);
      let body;
      try {
        body = JSON.parse(raw || '{}');
      } catch {
        return restError(res, 400, 'INVALID_REQUEST', 'malformed json');
      }
      if (typeof body.code !== 'string' || !/^[0-9]{6}$/.test(body.code)) return restError(res, 400, 'INVALID_REQUEST', 'bad code format');
      const ctl = body.controller;
      if (
        !ctl ||
        typeof ctl !== 'object' ||
        typeof ctl.name !== 'string' ||
        ctl.name.trim().length < 1 ||
        ctl.name.trim().length > 64 ||
        /[\u0000-\u001f\u007f]/.test(ctl.name) ||
        !CTL_PLATFORMS.has(ctl.platform)
      ) {
        return restError(res, 400, 'INVALID_REQUEST', 'bad controller');
      }
      const rec = codes.get(body.code);
      if (!rec) {
        const fails = windowAdd(ipFailures, ip, 60000);
        fails.push(now());
        return restError(res, 400, 'PAIR_CODE_INVALID', 'pairing code is incorrect');
      }
      if (rec.used) return restError(res, 409, 'PAIR_CODE_USED', 'pairing code already used');
      // failures since the code was created count as attempts against it
      const fails = windowAdd(ipFailures, ip, 60000);
      const priorFails = fails.filter((x) => x >= rec.created_at).length;
      if (rec.burned || priorFails >= 5) {
        rec.burned = true;
        return restError(res, 429, 'PAIR_ATTEMPTS_EXCEEDED', 'too many failed attempts for this code');
      }
      if (now() >= rec.expires_at) return restError(res, 410, 'PAIR_CODE_EXPIRED', 'pairing code expired');
      const host = devices.get(rec.device_id);
      if (!host) return restError(res, 400, 'PAIR_CODE_INVALID', 'pairing code is incorrect');
      rec.used = true;
      const c = {
        controller_id: randId('ctl'),
        token: randToken(),
        name: ctl.name.trim(),
        platform: ctl.platform,
        ws: null,
        hosts: new Map(),
      };
      controllers.set(c.controller_id, c);
      const paired_at = now();
      c.hosts.set(host.device_id, { paired_at });
      host.pairings.set(c.controller_id, { paired_at });
      return writeJson(res, 200, {
        controller_id: c.controller_id,
        controller_token: c.token,
        host: { device_id: host.device_id, name: host.name, platform: host.platform },
        proto: 1,
      });
    }

    if (method === 'GET' && p === '/api/v1/host/pairings') {
      const a = authRole(req, res, 'host');
      if (!a) return;
      const d = a.ident;
      const controllersList = [...d.pairings.entries()].map(([cid, rec]) => {
        const c = controllers.get(cid);
        return {
          controller_id: cid,
          name: c?.name ?? 'unknown',
          platform: c?.platform ?? 'web',
          paired_at: rec.paired_at,
          online: !!(c?.ws && !c.ws.closed),
        };
      });
      return writeJson(res, 200, { controllers: controllersList });
    }

    if (method === 'GET' && p === '/api/v1/controller/pairings') {
      const a = authRole(req, res, 'controller');
      if (!a) return;
      const c = a.ident;
      const hostsList = [...c.hosts.entries()].map(([did, rec]) => {
        const d = devices.get(did);
        return {
          device_id: did,
          name: d?.name ?? 'unknown',
          platform: d?.platform ?? 'windows',
          paired_at: rec.paired_at,
          online: !!(d?.ws && !d.ws.closed),
        };
      });
      return writeJson(res, 200, { hosts: hostsList });
    }

    const delHost = /^\/api\/v1\/host\/pairings\/([^/]+)$/.exec(p);
    if (method === 'DELETE' && delHost) {
      const a = authRole(req, res, 'host');
      if (!a) return;
      const d = a.ident;
      const cid = decodeURIComponent(delHost[1]);
      if (!d.pairings.has(cid)) return restError(res, 404, 'NOT_FOUND', 'pairing not found');
      d.pairings.delete(cid);
      const c = controllers.get(cid);
      c?.hosts.delete(d.device_id);
      for (const s of [...sessions.values()]) {
        if (s.hostId === d.device_id && s.controllerId === cid) closeSession(s, 'rejected', 'unpaired');
      }
      res.writeHead(204);
      return res.end();
    }

    const delCtl = /^\/api\/v1\/controller\/pairings\/([^/]+)$/.exec(p);
    if (method === 'DELETE' && delCtl) {
      const a = authRole(req, res, 'controller');
      if (!a) return;
      const c = a.ident;
      const did = decodeURIComponent(delCtl[1]);
      if (!c.hosts.has(did)) return restError(res, 404, 'NOT_FOUND', 'pairing not found');
      c.hosts.delete(did);
      const d = devices.get(did);
      d?.pairings.delete(c.controller_id);
      for (const s of [...sessions.values()]) {
        if (s.hostId === did && s.controllerId === c.controller_id) closeSession(s, 'rejected', 'unpaired');
      }
      res.writeHead(204);
      return res.end();
    }

    return restError(res, 404, 'NOT_FOUND', 'route not found');
  }

  // -------------------------------------------------------------------------
  const server = http.createServer((req, res) => {
    handleHttp(req, res).catch((e) => {
      try {
        restError(res, 500, 'INTERNAL', String(e && e.message));
      } catch {}
    });
  });

  server.on('upgrade', (req, socket) => {
    let url;
    try {
      url = new URL(req.url, 'http://x');
    } catch {
      socket.destroy();
      return;
    }
    if (url.pathname !== '/ws') {
      socket.write('HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n');
      socket.destroy();
      return;
    }
    const key = req.headers['sec-websocket-key'];
    if (!key) {
      socket.write('HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n');
      socket.destroy();
      return;
    }
    const accept = crypto.createHash('sha1').update(key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64');
    socket.write(
      'HTTP/1.1 101 Switching Protocols\r\n' +
        'Upgrade: websocket\r\n' +
        'Connection: Upgrade\r\n' +
        `Sec-WebSocket-Accept: ${accept}\r\n` +
        '\r\n',
    );
    socket.setNoDelay(true);
    onConnection(socket);
  });

  return new Promise((resolve, reject) => {
    server.on('error', reject);
    server.listen(port, '127.0.0.1', () => {
      const actual = server.address().port;
      resolve({
        port: actual,
        base: `http://127.0.0.1:${actual}`,
        close: () =>
          new Promise((r) => {
            for (const s of [...sessions.values()]) closeSession(s, 'relay_shutdown', null);
            server.close(() => r());
            // close active sockets
            for (const d of devices.values()) if (d.ws) closeConn(d.ws, 4014, 'SHUTDOWN');
            for (const c of controllers.values()) if (c.ws) closeConn(c.ws, 4014, 'SHUTDOWN');
            setTimeout(() => {
              try {
                server.closeAllConnections?.();
              } catch {}
            }, 50).unref?.();
          }),
        _state: { devices, controllers, sessions, codes },
      });
    });
  });
}

// ---- CLI entry -------------------------------------------------------------
if (process.argv[1] && fileURLToPath(import.meta.url) === path.resolve(process.argv[1])) {
  const port = Number(process.env.RELAY_PORT || process.env.PORT || 27183);
  const bind = process.env.RELAY_BIND || '127.0.0.1';
  const ttl = Number(process.env.RELAY_PAIR_TTL_S || 300) * 1000;
  createMockRelay({ port, pairTtlMs: ttl }).then((m) => {
    // bind is honoured by the helper on 127.0.0.1; for other binds this mock is not intended
    console.log(`mock-relay listening on ${bind}:${m.port} (proto 1, MOCK — not the product relay)`);
    const shutdown = () => m.close().then(() => process.exit(0));
    process.on('SIGTERM', shutdown);
    process.on('SIGINT', shutdown);
  });
}
