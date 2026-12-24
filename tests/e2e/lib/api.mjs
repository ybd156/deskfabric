// REST + WS actor helpers built on the frozen protocol (docs/PROTOCOL.md v1.1).
import assert from 'node:assert/strict';
import { RawWS } from './wsraw.mjs';

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

export function wsUrl(base, p = '/ws') {
  return base.replace(/^http/, 'ws') + p;
}

export class Api {
  constructor(base) {
    this.base = base;
  }

  async req(method, p, { token, body, headers = {}, raw = false } = {}) {
    const h = { ...headers };
    if (token) h.Authorization = `Bearer ${token}`;
    let payload;
    if (body !== undefined) {
      h['Content-Type'] = 'application/json';
      payload = typeof body === 'string' ? body : JSON.stringify(body);
    }
    const res = await fetch(this.base + p, { method, headers: h, body: payload, signal: AbortSignal.timeout(10000) });
    const text = await res.text();
    let json = null;
    try {
      json = text ? JSON.parse(text) : null;
    } catch {}
    if (raw) return { status: res.status, json, text, headers: res.headers };
    return { status: res.status, json, text };
  }

  healthz() {
    return this.req('GET', '/healthz');
  }

  register({ name, platform, client_version, enrollSecret, accountToken, headers } = {}) {
    const h = { ...(headers || {}) };
    if (enrollSecret) h['X-Enroll-Secret'] = enrollSecret;
    if (accountToken) h.Authorization = `Bearer ${accountToken}`;
    return this.req('POST', '/api/v1/devices/register', {
      body: { name, platform, ...(client_version !== undefined ? { client_version } : {}) },
      headers: h,
    });
  }

  rotate(token) {
    return this.req('POST', '/api/v1/devices/token/rotate', { token, body: {} });
  }

  createCode(token) {
    return this.req('POST', '/api/v1/pairing/codes', { token, body: {} });
  }

  claim({ code, controller, accountToken }) {
    return this.req('POST', '/api/v1/pairing/claim', { body: { code, controller }, token: accountToken });
  }

  // --- relay accounts (PROTOCOL §4.7, 2026-12-24) ---
  registerAccount({ username, password, signupCode, headers } = {}) {
    return this.req('POST', '/api/v1/auth/register', {
      body: { username, password, ...(signupCode !== undefined ? { signup_code: signupCode } : {}) },
      headers: headers || {},
    });
  }

  loginAccount({ username, password } = {}) {
    return this.req('POST', '/api/v1/auth/login', { body: { username, password } });
  }

  meAccount(token) {
    return this.req('GET', '/api/v1/auth/me', { token });
  }

  logoutAccount(token) {
    return this.req('POST', '/api/v1/auth/logout', { token, body: {} });
  }

  hostPairings(token) {
    return this.req('GET', '/api/v1/host/pairings', { token });
  }

  controllerPairings(token) {
    return this.req('GET', '/api/v1/controller/pairings', { token });
  }

  deleteHostPairing(token, controllerId) {
    return this.req('DELETE', `/api/v1/host/pairings/${controllerId}`, { token });
  }

  deleteControllerPairing(token, deviceId) {
    return this.req('DELETE', `/api/v1/controller/pairings/${deviceId}`, { token });
  }
}

export function expectRestError(res, { status, code }) {
  assert.equal(res.status, status, `expected HTTP ${status} (${code}), got ${res.status}: ${res.text}`);
  assert.equal(res.json?.error?.code, code, `expected error.code ${code}, got ${res.text}`);
}

let _seq = 0;
export function uniq(prefix) {
  _seq += 1;
  return `${prefix}-${process.pid % 10000}-${_seq}`;
}

/** Register a host; returns identity {device_id, token, name, platform}. */
export async function registerHost(api, { name = uniq('host'), platform = 'windows', client_version = '0.1.0', enrollSecret, accountToken } = {}) {
  const res = await api.register({ name, platform, client_version, enrollSecret, accountToken });
  assert.equal(res.status, 201, `register failed: ${res.status} ${res.text}`);
  assert.match(res.json.device_id, /^dev_[0-9a-f]{16}$/);
  assert.match(res.json.device_token, /^rdt_[A-Za-z0-9_-]{43}$/);
  assert.equal(res.json.proto, 1);
  return { device_id: res.json.device_id, token: res.json.device_token, name, platform };
}

/** Create a pairing code for `host` and claim it as a controller. */
export async function pairController(api, host, { name = uniq('ctl'), platform = 'web', accountToken } = {}) {
  const c = await api.createCode(host.token);
  assert.equal(c.status, 201, `createCode failed: ${c.status} ${c.text}`);
  assert.match(c.json.code, /^[0-9]{6}$/);
  const r = await api.claim({ code: c.json.code, controller: { name, platform }, accountToken });
  assert.equal(r.status, 200, `claim failed: ${r.status} ${r.text}`);
  assert.match(r.json.controller_id, /^ctl_[0-9a-f]{16}$/);
  assert.match(r.json.controller_token, /^rdt_[A-Za-z0-9_-]{43}$/);
  return {
    controller_id: r.json.controller_id,
    token: r.json.controller_token,
    name,
    platform,
    host: r.json.host,
    code: c.json.code,
  };
}

/** Register an account and return { user_id, username, token, expires_at }. */
export async function registerAccount(api, { username = uniq('user').toLowerCase().replace(/[^a-z0-9_.-]/g, '-'), password = 'correct-horse-battery', signupCode } = {}) {
  const res = await api.registerAccount({ username, password, signupCode });
  assert.equal(res.status, 201, `account register failed: ${res.status} ${res.text}`);
  assert.match(res.json.user_id, /^usr_[0-9a-f]{16}$/);
  assert.match(res.json.user_token, /^rdu_[A-Za-z0-9_-]{43}$/);
  assert.equal(res.json.proto, 1);
  return { user_id: res.json.user_id, username: res.json.username, token: res.json.user_token, password, expires_at: res.json.expires_at };
}

export const DEFAULT_CAPS = {
  backend: {
    requested: 'auto',
    active: 'nonroot',
    root_available: false,
    fallback_reason: 'root_not_granted',
    remote_switch_allowed: true,
  },
  capture: { backend: 'media_projection', max_fps: 15, max_long_edge: 1280, secure_content_black: true },
  input: {
    pointer: ['click', 'scroll', 'drag'],
    keys: ['DpadUp', 'DpadDown', 'DpadLeft', 'DpadRight', 'DpadCenter', 'Back', 'Home', 'Menu', 'Enter'],
    key_injection: 'accessibility_nodes',
    text: 'accessibility',
  },
};

export const DEFAULT_STREAM = { preset: 'balanced', fps: 60, long_edge: 960, quality: 60, max_bitrate_kbps: 12000 };

/** Connect WS and perform `hello`. Resolves with the RawWS after hello.ok. */
export async function wsHello(base, { role, id, token, client, proto = 1, headers, timeoutMs = 5000, path = '/ws', helloId = 'h-1' } = {}) {
  const ws = await RawWS.connect(wsUrl(base, path), { headers, timeoutMs });
  const payload = { proto, role, token, client };
  if (role === 'host') payload.device_id = id;
  else payload.controller_id = id;
  ws.sendJson({ type: 'hello', id: helloId, payload });
  return ws;
}

export async function connectHost(base, host, opts = {}) {
  const ws = await wsHello(base, {
    role: 'host',
    id: host.device_id,
    token: host.token,
    client: opts.client || { name: host.name, platform: host.platform, version: '0.1.0' },
    ...opts,
  });
  const { json } = await ws.waitJson('hello.ok', { timeoutMs: opts.timeoutMs || 3000 });
  assert.equal(json.payload.role, 'host');
  assert.equal(json.payload.device_id, host.device_id);
  assert.equal(json.payload.proto, 1);
  ws.hello = json;
  return ws;
}

export async function connectController(base, ctl, opts = {}) {
  const ws = await wsHello(base, {
    role: 'controller',
    id: ctl.controller_id,
    token: ctl.token,
    client: opts.client || { name: ctl.name, platform: ctl.platform, version: '0.1.0' },
    ...opts,
  });
  const { json } = await ws.waitJson('hello.ok', { timeoutMs: opts.timeoutMs || 3000 });
  assert.equal(json.payload.role, 'controller');
  assert.equal(json.payload.controller_id, ctl.controller_id);
  assert.equal(json.payload.proto, 1);
  ws.hello = json;
  return ws;
}

/** Wait for an error frame and assert code/ref. Returns the error payload. */
export async function expectError(ws, { code, ref, timeoutMs = 3000, where } = {}) {
  const { json } = await ws.waitJson('error', {
    timeoutMs,
    label: `error ${code}${ref ? ' ref=' + ref : ''}`,
    where: (j) => (!code || j.payload?.code === code) && (ref === undefined || j.payload?.ref === ref) && (!where || where(j)),
  });
  return json.payload;
}

/** Host side: wait for session.invite and accept it. Returns {session_id, invite}. */
export async function hostAcceptInvite(hostWs, { capabilities = DEFAULT_CAPS, stream = DEFAULT_STREAM, timeoutMs = 3000 } = {}) {
  const { json } = await hostWs.waitJson('session.invite', { timeoutMs });
  const session_id = json.session_id;
  hostWs.sendJson({ type: 'session.accept', session_id, payload: { capabilities, stream } });
  return { session_id, invite: json };
}

/** Host side: wait for session.invite and reject it. */
export async function hostRejectInvite(hostWs, { reason = 'user_denied', detail, timeoutMs = 3000 } = {}) {
  const { json } = await hostWs.waitJson('session.invite', { timeoutMs });
  const session_id = json.session_id;
  hostWs.sendJson({ type: 'session.reject', session_id, payload: { reason, ...(detail ? { detail } : {}) } });
  return { session_id, invite: json };
}

/**
 * Full session open: controller requests, host accepts, both get session.opened.
 * Returns {session_id, openedC, openedH, invite}.
 */
export async function openSession({ controllerWs, hostWs, hostDeviceId, preset = 'balanced', capabilities = DEFAULT_CAPS, stream = DEFAULT_STREAM, reqId = 'c-1' }) {
  controllerWs.sendJson({
    type: 'session.request',
    id: reqId,
    payload: { host_device_id: hostDeviceId, ...(preset ? { stream: { preset } } : {}) },
  });
  const inv = await hostWs.waitJson('session.invite', { timeoutMs: 3000 });
  const session_id = inv.json.session_id;
  assert.match(session_id, /^ses_[0-9a-f]{16}$/);
  hostWs.sendJson({ type: 'session.accept', session_id, payload: { capabilities, stream } });
  const openedC = await controllerWs.waitJson('session.opened', { timeoutMs: 3000 });
  const openedH = await hostWs.waitJson('session.opened', { timeoutMs: 3000 });
  assert.equal(openedC.json.session_id, session_id);
  assert.equal(openedH.json.session_id, session_id);
  return { session_id, invite: inv.json, openedC: openedC.json, openedH: openedH.json };
}

/** Default protocol caps for a given backend mode (helper for mode tests). */
export function capsWith(overrides = {}) {
  return {
    ...DEFAULT_CAPS,
    ...overrides,
    backend: { ...DEFAULT_CAPS.backend, ...(overrides.backend || {}) },
    capture: { ...DEFAULT_CAPS.capture, ...(overrides.capture || {}) },
    input: { ...DEFAULT_CAPS.input, ...(overrides.input || {}) },
  };
}
