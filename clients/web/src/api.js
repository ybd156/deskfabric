// REST client for the relay (account auth, pairing claim, pairing list, unpair).
// Same-origin by default; Authorization: Bearer <token> — the token never
// appears in a URL. Account session tokens (rdu_…) are only sent to
// /api/v1/auth/* and /api/v1/pairing/claim; controller tokens (rdt_…) are only
// sent to /api/v1/controller/*. The two token kinds never mix.

import { REST, restUrl, controllerPairingPath, adminUserPath, adminDevicePath, parseErrorBody, describeError } from './protocol.js?v=20261224g';

export class ApiError extends Error {
  constructor({ code, status = 0, retryable = false, detail = '' }) {
    super(describeError(code, detail));
    this.name = 'ApiError';
    this.code = code;
    this.status = status;
    this.retryable = retryable;
    this.detail = detail;
  }
}

export function createApi(baseUrl, { fetchImpl, timeoutMs = 10000 } = {}) {
  const doFetch = fetchImpl || ((...args) => globalThis.fetch(...args));
  const timeoutSignal = () => (typeof AbortSignal !== 'undefined' && typeof AbortSignal.timeout === 'function' ? AbortSignal.timeout(timeoutMs) : undefined);

  function accountSession(r) {
    const j = r.json || {};
    if (typeof j.user_token !== 'string' || !j.user_token || typeof j.username !== 'string' || !j.username) {
      throw new ApiError({ code: 'INTERNAL_ERROR', status: r.status, detail: 'account response malformed' });
    }
    return {
      user_id: typeof j.user_id === 'string' ? j.user_id : '',
      username: j.username,
      user_token: j.user_token,
      expires_at: j.expires_at ?? null,
      proto: j.proto ?? null,
    };
  }

  async function request(method, path, { token, body } = {}) {
    const headers = {};
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    let res;
    try {
      res = await doFetch(restUrl(baseUrl, path), {
        method,
        headers,
        body: body !== undefined ? JSON.stringify(body) : undefined,
        signal: timeoutSignal(),
        credentials: 'omit',
        cache: 'no-store',
      });
    } catch (err) {
      const e = new ApiError({ code: 'NETWORK_ERROR', status: 0, retryable: true });
      e.cause = err;
      throw e;
    }
    const text = await res.text().catch(() => '');
    let json = null;
    if (text) {
      try {
        json = JSON.parse(text);
      } catch {
        json = null;
      }
    }
    if (!res.ok) {
      const pe = parseErrorBody(json);
      throw new ApiError({ code: pe.code, status: res.status, retryable: pe.retryable, detail: pe.message });
    }
    return { status: res.status, json };
  }

  return {
    /** POST /api/v1/auth/register → {user_id, username, user_token, expires_at, proto}. */
    async register(username, password, signupCode) {
      const body = { username, password };
      if (typeof signupCode === 'string' && signupCode) body.signup_code = signupCode;
      const r = await request('POST', REST.register, { body });
      return accountSession(r);
    },
    /** POST /api/v1/auth/login → same session shape as register. */
    async login(username, password) {
      const r = await request('POST', REST.login, { body: { username, password } });
      return accountSession(r);
    },
    /** GET /api/v1/auth/me (account token) → {user_id, username, role, created_at, proto}. */
    async me(accountToken) {
      const r = await request('GET', REST.me, { token: accountToken });
      const j = r.json || {};
      if (typeof j.user_id !== 'string' || !j.user_id || typeof j.username !== 'string' || !j.username) {
        throw new ApiError({ code: 'INTERNAL_ERROR', status: r.status, detail: 'account response malformed' });
      }
      return {
        user_id: j.user_id,
        username: j.username,
        role: typeof j.role === 'string' ? j.role : 'user',
        created_at: j.created_at ?? null,
        proto: j.proto ?? null,
      };
    },
    /**
     * POST /api/v1/controller/session (account token) → {controller_id, controller_token, proto}.
     * Mints a web controller bound to the account (account devices are visible).
     * Pass the generated `controllerId` saved from an earlier call to rotate
     * that same controller's token; identity is the id, never the name.
     */
    async controllerSession(accountToken, name = '网页控制端', platform = 'web', controllerId = null) {
      const body = { name, platform };
      if (typeof controllerId === 'string' && controllerId.startsWith('ctl_')) body.controller_id = controllerId;
      const r = await request('POST', REST.controllerSession, { token: accountToken, body });
      const j = r.json || {};
      if (typeof j.controller_id !== 'string' || !j.controller_id || typeof j.controller_token !== 'string' || !j.controller_token) {
        throw new ApiError({ code: 'INTERNAL_ERROR', status: r.status, detail: 'controller session response malformed' });
      }
      return {
        controller_id: j.controller_id,
        controller_token: j.controller_token,
        proto: j.proto ?? null,
      };
    },
    /** POST /api/v1/auth/logout (account token). Best-effort revoke. */
    async logout(accountToken) {
      const r = await request('POST', REST.logout, { token: accountToken });
      return r.json || { ok: true };
    },
    /**
     * POST /api/v1/pairing/claim → {controller_id, controller_token, host, proto}.
     * When the relay requires accounts the claim carries the account session
     * token; the controller token is only issued in the response.
     */
    async claim(code, controller, accountToken) {
      const r = await request('POST', REST.claim, { token: accountToken, body: { code, controller } });
      const j = r.json || {};
      if (typeof j.controller_id !== 'string' || typeof j.controller_token !== 'string' || !j.controller_id || !j.controller_token) {
        throw new ApiError({ code: 'INTERNAL_ERROR', status: r.status, detail: 'claim response malformed' });
      }
      return j;
    },
    /** GET /api/v1/controller/pairings → array of hosts. */
    async listHosts(token) {
      const r = await request('GET', REST.controllerPairings, { token });
      const hosts = r.json && Array.isArray(r.json.hosts) ? r.json.hosts : [];
      return hosts.filter((h) => h && typeof h.device_id === 'string').map((h) => ({
        device_id: h.device_id,
        name: typeof h.name === 'string' ? h.name : '未命名主机',
        platform: typeof h.platform === 'string' ? h.platform : '',
        paired_at: typeof h.paired_at === 'number' ? h.paired_at : 0,
        online: h.online === true,
      }));
    },
    /**
     * GET /api/v1/controller/pairings → every device visible to this controller:
     * paired devices and same-account devices, with their source.
     */
    async listDevices(token) {
      const r = await request('GET', REST.controllerPairings, { token });
      const hosts = r.json && Array.isArray(r.json.hosts) ? r.json.hosts : [];
      return hosts.filter((h) => h && typeof h.device_id === 'string').map((h) => ({
        device_id: h.device_id,
        name: typeof h.name === 'string' ? h.name : '未命名主机',
        platform: typeof h.platform === 'string' ? h.platform : '',
        paired_at: typeof h.paired_at === 'number' ? h.paired_at : null,
        online: h.online === true,
        source: h.source === 'account' ? 'account' : 'pairing',
      }));
    },
    /** DELETE /api/v1/controller/pairings/{device_id}. */
    async deletePairing(token, deviceId) {
      await request('DELETE', controllerPairingPath(deviceId), { token });
    },
    /** GET /api/v1/admin/overview (account token, admin only). */
    async adminOverview(token) {
      const r = await request('GET', REST.adminOverview, { token });
      const j = r.json || {};
      const n = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : 0);
      return {
        users: n(j.users),
        devices: n(j.devices),
        online_devices: n(j.online_devices),
        controllers: n(j.controllers),
        active_sessions: n(j.active_sessions),
      };
    },
    /** GET /api/v1/admin/users → {users:[...]}. */
    async adminUsers(token) {
      const r = await request('GET', REST.adminUsers, { token });
      const list = r.json && Array.isArray(r.json.users) ? r.json.users : [];
      return list.filter((u) => u && typeof u.user_id === 'string').map((u) => ({
        user_id: u.user_id,
        username: typeof u.username === 'string' ? u.username : '',
        role: typeof u.role === 'string' ? u.role : 'user',
        disabled: u.disabled === true,
        created_at: u.created_at ?? null,
        devices: typeof u.devices === 'number' ? u.devices : 0,
        controllers: typeof u.controllers === 'number' ? u.controllers : 0,
      }));
    },
    /** PATCH /api/v1/admin/users/{user_id} {disabled} → {user_id, disabled}. */
    async adminSetUserDisabled(token, userId, disabled) {
      const r = await request('PATCH', adminUserPath(userId), { token, body: { disabled: disabled === true } });
      const j = r.json || {};
      return {
        user_id: typeof j.user_id === 'string' ? j.user_id : userId,
        disabled: j.disabled === true,
      };
    },
    /** DELETE /api/v1/admin/users/{user_id}. */
    async adminDeleteUser(token, userId) {
      await request('DELETE', adminUserPath(userId), { token });
    },
    /** GET /api/v1/admin/devices → {devices:[...]}. */
    async adminDevices(token) {
      const r = await request('GET', REST.adminDevices, { token });
      const list = r.json && Array.isArray(r.json.devices) ? r.json.devices : [];
      return list.filter((d) => d && typeof d.device_id === 'string').map((d) => ({
        device_id: d.device_id,
        name: typeof d.name === 'string' ? d.name : '未命名设备',
        platform: typeof d.platform === 'string' ? d.platform : '',
        client_version: typeof d.client_version === 'string' ? d.client_version : '',
        online: d.online === true,
        owner_user_id: typeof d.owner_user_id === 'string' && d.owner_user_id ? d.owner_user_id : null,
        owner_username: typeof d.owner_username === 'string' && d.owner_username ? d.owner_username : null,
        last_seen_at: d.last_seen_at ?? null,
        created_at: d.created_at ?? null,
      }));
    },
    /** DELETE /api/v1/admin/devices/{device_id}. */
    async adminDeleteDevice(token, deviceId) {
      await request('DELETE', adminDevicePath(deviceId), { token });
    },
  };
}
