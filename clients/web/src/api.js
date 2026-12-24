// REST client for the relay (account auth, pairing claim, pairing list, unpair).
// Same-origin by default; Authorization: Bearer <token> — the token never
// appears in a URL. Account session tokens (rdu_…) are only sent to
// /api/v1/auth/* and /api/v1/pairing/claim; controller tokens (rdt_…) are only
// sent to /api/v1/controller/*. The two token kinds never mix.

import { REST, restUrl, controllerPairingPath, parseErrorBody, describeError } from './protocol.js?v=20261224a';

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
    /** GET /api/v1/auth/me (account token) → {user_id, username, proto}. */
    async me(accountToken) {
      const r = await request('GET', REST.me, { token: accountToken });
      const j = r.json || {};
      if (typeof j.user_id !== 'string' || !j.user_id || typeof j.username !== 'string' || !j.username) {
        throw new ApiError({ code: 'INTERNAL_ERROR', status: r.status, detail: 'account response malformed' });
      }
      return {
        user_id: j.user_id,
        username: j.username,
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
    /** DELETE /api/v1/controller/pairings/{device_id}. */
    async deletePairing(token, deviceId) {
      await request('DELETE', controllerPairingPath(deviceId), { token });
    },
  };
}
