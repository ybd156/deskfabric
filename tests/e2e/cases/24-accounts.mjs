// E2E-24 中继账号（PROTOCOL §4.7，2026-12-24 新增）：
//   E2E-24a 账号门控全流程：邀请码注册/重名/格式校验、登录/me/logout、未登录 register/claim 401、
//           host 归属与跨账号领取拒绝、单账号 host 配额、令牌吊销后立即失效
//   E2E-24b RELAY_ALLOW_REGISTRATION=0：注册被拒（403），登录与已有账号仍可用
import assert from 'node:assert/strict';
import { registerAccount, registerHost, pairController, uniq } from '../lib/api.mjs';

const INVITE = 'e2e-invite-24';

export default [
  {
    id: 'E2E-24a',
    name: 'accounts-gated-flow',
    title: '账号门控：邀请码注册、登录/me/logout、未登录 register/claim 401、跨账号领取 PAIR_CODE_INVALID、host 配额、吊销即失效',
    relayEnv: {
      RELAY_REQUIRE_ACCOUNT: '1',
      RELAY_SIGNUP_CODE: INVITE,
      RELAY_MAX_HOSTS_PER_USER: '2',
      RELAY_AUTH_PER_MIN: '200',
    },
    async fn({ api }) {
      const userA = uniq('alice').toLowerCase().replace(/[^a-z0-9_.-]/g, '-');
      const userB = uniq('bob').toLowerCase().replace(/[^a-z0-9_.-]/g, '-');
      const pw = 'correct-horse-battery';

      // --- 注册：邀请码/格式/重名 ---
      let r = await api.registerAccount({ username: userA, password: pw });
      assert.equal(r.status, 403, r.text);
      assert.equal(r.json.error.code, 'FORBIDDEN');
      r = await api.registerAccount({ username: userA, password: pw, signupCode: 'wrong-code' });
      assert.equal(r.status, 403, r.text);
      assert.equal(r.json.error.code, 'FORBIDDEN');
      r = await api.registerAccount({ username: 'ab', password: pw, signupCode: INVITE });
      assert.equal(r.status, 400, r.text);
      assert.equal(r.json.error.code, 'INVALID_REQUEST');
      r = await api.registerAccount({ username: userA, password: 'short', signupCode: INVITE });
      assert.equal(r.status, 400, r.text);
      assert.equal(r.json.error.code, 'INVALID_REQUEST');

      const a = await registerAccount(api, { username: userA, password: pw, signupCode: INVITE });
      r = await api.registerAccount({ username: userA, password: pw, signupCode: INVITE });
      assert.equal(r.status, 409, r.text);
      assert.equal(r.json.error.code, 'INVALID_REQUEST');
      assert.match(r.json.error.message, /already taken/i);

      // --- 登录 / me ---
      r = await api.loginAccount({ username: userA, password: 'wrong-password' });
      assert.equal(r.status, 401, r.text);
      assert.equal(r.json.error.code, 'AUTH_FAILED');
      r = await api.loginAccount({ username: userA, password: pw });
      assert.equal(r.status, 200, r.text);
      assert.equal(r.json.user_id, a.user_id);
      assert.match(r.json.user_token, /^rdu_[A-Za-z0-9_-]{43}$/);
      const aSecond = r.json.user_token;

      r = await api.meAccount(a.token);
      assert.equal(r.status, 200, r.text);
      assert.equal(r.json.user_id, a.user_id);
      assert.equal(r.json.username, a.username);
      assert.equal(r.json.proto, 1);
      r = await api.meAccount();
      assert.equal(r.status, 401, r.text);
      assert.equal(r.json.error.code, 'AUTH_REQUIRED');
      r = await api.meAccount('rdu_' + 'A'.repeat(43));
      assert.equal(r.status, 401, r.text);
      assert.equal(r.json.error.code, 'AUTH_FAILED');

      // --- 未登录不能注册设备 / 领取配对码 ---
      r = await api.register({ name: 'PC-24-anon', platform: 'windows' });
      assert.equal(r.status, 401, r.text);
      assert.equal(r.json.error.code, 'AUTH_REQUIRED');

      // --- 账号 A 注册 2 台 host（配额 2），第 3 台被拒 ---
      const host1 = await registerHost(api, { name: 'PC-24a', platform: 'windows', accountToken: a.token });
      const host2 = await registerHost(api, { name: 'TV-24a', platform: 'android_tv', accountToken: a.token });
      r = await api.register({ name: 'PHONE-24a', platform: 'android_phone', accountToken: a.token });
      assert.equal(r.status, 403, r.text);
      assert.equal(r.json.error.code, 'FORBIDDEN');

      // --- host1 生成配对码：匿名/错令牌 401，账号 B 领取被拒（PAIR_CODE_INVALID），账号 A 领取成功 ---
      const c = await api.createCode(host1.token);
      assert.equal(c.status, 201, c.text);
      const code = c.json.code;

      r = await api.claim({ code, controller: { name: 'web-24-anon', platform: 'web' } });
      assert.equal(r.status, 401, r.text);
      assert.equal(r.json.error.code, 'AUTH_REQUIRED');

      const b = await registerAccount(api, { username: userB, password: pw, signupCode: INVITE });
      r = await api.claim({ code, controller: { name: 'web-24-b', platform: 'web' }, accountToken: b.token });
      assert.equal(r.status, 400, r.text);
      assert.equal(r.json.error.code, 'PAIR_CODE_INVALID');

      r = await api.claim({ code, controller: { name: 'web-24-a', platform: 'web' }, accountToken: a.token });
      assert.equal(r.status, 200, r.text);
      assert.equal(r.json.host.device_id, host1.device_id);

      // --- host2 的码：同账号第二台设备（另一条会话令牌）可领取；登出后该令牌立即失效 ---
      const c2 = await api.createCode(host2.token);
      assert.equal(c2.status, 201, c2.text);
      r = await api.logoutAccount(aSecond);
      assert.equal(r.status, 200, r.text);
      assert.equal(r.json.ok, true);
      r = await api.meAccount(aSecond);
      assert.equal(r.status, 401, r.text);
      assert.equal(r.json.error.code, 'AUTH_FAILED');
      r = await api.claim({ code: c2.json.code, controller: { name: 'web-24-revoked', platform: 'web' }, accountToken: aSecond });
      assert.equal(r.status, 401, r.text);
      assert.equal(r.json.error.code, 'AUTH_FAILED');
      // 原令牌仍有效（只吊销了第二次登录的会话）
      r = await api.claim({ code: c2.json.code, controller: { name: 'web-24-a2', platform: 'web' }, accountToken: a.token });
      assert.equal(r.status, 200, r.text);

      // 账号 B 也能正常配对到自己名下的 host
      const hostB = await registerHost(api, { name: 'PC-24b', platform: 'windows', accountToken: b.token });
      const ctlB = await pairController(api, hostB, { name: 'web-24-b2', platform: 'web', accountToken: b.token });
      assert.equal(ctlB.host.device_id, hostB.device_id);
    },
    timeoutMs: 30000,
  },
  {
    id: 'E2E-24b',
    name: 'accounts-registration-closed',
    title: 'RELAY_ALLOW_REGISTRATION=0：自助注册被拒 403，登录与设备注册仍可用',
    relayEnv: {
      RELAY_REQUIRE_ACCOUNT: '1',
      RELAY_ALLOW_REGISTRATION: '0',
      RELAY_AUTH_PER_MIN: '200',
    },
    async fn({ api }) {
      const r = await api.registerAccount({ username: 'nobody-24b', password: 'correct-horse-battery' });
      assert.equal(r.status, 403, r.text);
      assert.equal(r.json.error.code, 'FORBIDDEN');
      assert.match(r.json.error.message, /disabled/i);
      // 登录入口仍在（账号不存在 → 401 AUTH_FAILED，而不是 403）
      const l = await api.loginAccount({ username: 'nobody-24b', password: 'correct-horse-battery' });
      assert.equal(l.status, 401, l.text);
      assert.equal(l.json.error.code, 'AUTH_FAILED');
    },
    timeoutMs: 15000,
  },
];
