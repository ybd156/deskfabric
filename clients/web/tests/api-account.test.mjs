// Unit tests for the relay account endpoints in clients/web/src/api.js.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createApi, ApiError } from '../src/api.js';

const BASE = 'https://relay.example.test';
const ACCOUNT_TOKEN = 'rdu_' + 'b'.repeat(43);
const CTL = 'ctl_0123456789abcdef';
const HOST = 'dev_fedcba9876543210';

function jsonResponse(status, body) {
  return {
    ok: status >= 200 && status < 300,
    status,
    async text() {
      return body === undefined ? '' : JSON.stringify(body);
    },
  };
}

function recordingApi(responder) {
  const calls = [];
  const api = createApi(BASE, {
    fetchImpl: async (url, init) => {
      calls.push({ url, init, body: init && init.body ? JSON.parse(init.body) : undefined });
      return responder(calls.length, url, init);
    },
  });
  return { api, calls };
}

test('api(account): register posts credentials + optional signup code and returns the session token', async () => {
  const { api, calls } = recordingApi(() =>
    jsonResponse(201, {
      user_id: 'usr_1',
      username: 'alice',
      user_token: ACCOUNT_TOKEN,
      expires_at: '2030-01-01T00:00:00Z',
      proto: 1,
    }),
  );

  const res = await api.register('Alice', 'password123', 'INVITE-1');
  assert.equal(res.user_token, ACCOUNT_TOKEN);
  assert.equal(res.username, 'alice');
  assert.equal(res.user_id, 'usr_1');
  assert.equal(res.expires_at, '2030-01-01T00:00:00Z');
  assert.equal(res.proto, 1);

  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, `${BASE}/api/v1/auth/register`);
  assert.equal(calls[0].init.method, 'POST');
  assert.equal(calls[0].init.headers['Content-Type'], 'application/json');
  assert.equal(calls[0].init.headers.Authorization, undefined, 'register must not send a bearer token');
  assert.deepEqual(calls[0].body, { username: 'Alice', password: 'password123', signup_code: 'INVITE-1' });

  // No signup code → the field is omitted entirely.
  await api.register('bob', 'password456', '');
  assert.deepEqual(calls[1].body, { username: 'bob', password: 'password456' });
});

test('api(account): login posts username/password and returns the session token', async () => {
  const { api, calls } = recordingApi(() =>
    jsonResponse(200, {
      user_id: 'usr_1',
      username: 'alice',
      user_token: ACCOUNT_TOKEN,
      expires_at: '2030-01-01T00:00:00Z',
      proto: 1,
    }),
  );

  const res = await api.login('alice', 'password123');
  assert.equal(res.user_token, ACCOUNT_TOKEN);
  assert.equal(res.username, 'alice');
  assert.equal(calls[0].url, `${BASE}/api/v1/auth/login`);
  assert.equal(calls[0].init.method, 'POST');
  assert.equal(calls[0].init.headers.Authorization, undefined);
  assert.deepEqual(calls[0].body, { username: 'alice', password: 'password123' });
});

test('api(account): login 401 surfaces the relay error message', async () => {
  const { api } = recordingApi(() =>
    jsonResponse(401, { error: { code: 'AUTH_FAILED', message: 'invalid username or password', retryable: false } }),
  );

  await assert.rejects(
    () => api.login('alice', 'wrong-password'),
    (err) => {
      assert.ok(err instanceof ApiError);
      assert.equal(err.code, 'AUTH_FAILED');
      assert.equal(err.status, 401);
      assert.equal(err.detail, 'invalid username or password');
      assert.match(err.message, /invalid username or password/);
      return true;
    },
  );
});

test('api(account): register 409 duplicate username surfaces the relay message', async () => {
  const { api } = recordingApi(() =>
    jsonResponse(409, { error: { code: 'INVALID_REQUEST', message: 'username is already taken', retryable: false } }),
  );

  await assert.rejects(
    () => api.register('alice', 'password123'),
    (err) => {
      assert.ok(err instanceof ApiError);
      assert.equal(err.code, 'INVALID_REQUEST');
      assert.equal(err.status, 409);
      assert.equal(err.detail, 'username is already taken');
      assert.match(err.message, /username is already taken/);
      return true;
    },
  );
});

test('api(account): claim sends Authorization: Bearer <account token> and keeps the claim body unchanged', async () => {
  const { api, calls } = recordingApi(() =>
    jsonResponse(200, {
      controller_id: CTL,
      controller_token: 'rdt_' + 'c'.repeat(43),
      host: { device_id: HOST, name: 'My PC', platform: 'windows' },
      proto: 1,
    }),
  );

  const res = await api.claim('123456', { name: 'My Browser', platform: 'web' }, ACCOUNT_TOKEN);
  assert.equal(res.controller_id, CTL);
  assert.equal(res.host.device_id, HOST);
  assert.equal(calls[0].url, `${BASE}/api/v1/pairing/claim`);
  assert.equal(calls[0].init.headers.Authorization, `Bearer ${ACCOUNT_TOKEN}`);
  assert.deepEqual(calls[0].body, { code: '123456', controller: { name: 'My Browser', platform: 'web' } });

  // Without an account token no Authorization header is attached (legacy relays).
  await api.claim('123456', { name: 'My Browser', platform: 'web' });
  assert.equal(calls[1].init.headers.Authorization, undefined);
});

test('api(account): logout posts with the account token; me sends the account token', async () => {
  const { api, calls } = recordingApi((n) => {
    if (n === 1) return jsonResponse(200, { ok: true });
    return jsonResponse(200, { user_id: 'usr_1', username: 'alice', proto: 1 });
  });

  await api.logout(ACCOUNT_TOKEN);
  assert.equal(calls[0].url, `${BASE}/api/v1/auth/logout`);
  assert.equal(calls[0].init.method, 'POST');
  assert.equal(calls[0].init.headers.Authorization, `Bearer ${ACCOUNT_TOKEN}`);

  const me = await api.me(ACCOUNT_TOKEN);
  assert.equal(me.user_id, 'usr_1');
  assert.equal(me.username, 'alice');
  assert.equal(calls[1].url, `${BASE}/api/v1/auth/me`);
  assert.equal(calls[1].init.method, 'GET');
  assert.equal(calls[1].init.headers.Authorization, `Bearer ${ACCOUNT_TOKEN}`);
});

test('api(account): me 401 AUTH_REQUIRED / malformed responses map to ApiError', async () => {
  const expired = createApi(BASE, {
    fetchImpl: async () =>
      jsonResponse(401, {
        error: { code: 'AUTH_FAILED', message: 'invalid or expired account session; please log in again', retryable: false },
      }),
  });
  await assert.rejects(
    () => expired.me(ACCOUNT_TOKEN),
    (err) => err instanceof ApiError && err.status === 401 && err.code === 'AUTH_FAILED' && /expired account session/.test(err.detail),
  );

  const malformed = createApi(BASE, {
    fetchImpl: async () => jsonResponse(200, { ok: true }),
  });
  await assert.rejects(
    () => malformed.login('alice', 'password123'),
    (err) => err instanceof ApiError && err.code === 'INTERNAL_ERROR' && /malformed/.test(err.detail),
  );
});

test('api(account): controllerSession sends name+platform and optional controller_id (identity is the generated id)', async () => {
  const { api, calls } = recordingApi(() =>
    jsonResponse(201, { controller_id: CTL, controller_token: 'rdt_' + 'c'.repeat(43), proto: 1 }),
  );

  const created = await api.controllerSession(ACCOUNT_TOKEN, 'My Browser', 'web');
  assert.equal(created.controller_id, CTL);
  assert.equal(created.controller_token, 'rdt_' + 'c'.repeat(43));
  assert.equal(calls[0].url, `${BASE}/api/v1/controller/session`);
  assert.equal(calls[0].init.headers.Authorization, `Bearer ${ACCOUNT_TOKEN}`);
  assert.deepEqual(calls[0].body, { name: 'My Browser', platform: 'web' });

  // Presenting the previously issued controller id asks the relay to rotate
  // that controller instead of creating a new one.
  await api.controllerSession(ACCOUNT_TOKEN, 'Renamed Browser', 'web', CTL);
  assert.deepEqual(calls[1].body, { name: 'Renamed Browser', platform: 'web', controller_id: CTL });

  // A non-ctl_ value is not forwarded as an identity.
  await api.controllerSession(ACCOUNT_TOKEN, 'My Browser', 'web', 'nope');
  assert.deepEqual(calls[2].body, { name: 'My Browser', platform: 'web' });
});
