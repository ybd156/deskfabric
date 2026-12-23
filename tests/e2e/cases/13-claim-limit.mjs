// E2E-13 配对码爆破防护：同一码 5 次错误后第 6 次（即使正确）→ 429 PAIR_ATTEMPTS_EXCEEDED 且该码作废；
// 新码在 5 s 冷却后可创建并正常领取
import assert from 'node:assert/strict';
import { registerHost, expectRestError, sleep } from '../lib/api.mjs';

export default [
  {
    id: 'E2E-13',
    name: 'claim-attempts-limit',
    title: '5 次错误尝试后正确码也 429 PAIR_ATTEMPTS_EXCEEDED；新码冷却后可用',
    async fn({ api }) {
      const host = await registerHost(api, { name: 'PC-13', platform: 'windows' });
      const c = await api.createCode(host.token);
      assert.equal(c.status, 201, c.text);
      const real = c.json.code;
      const wrong = String((Number(real) + 1) % 1000000).padStart(6, '0');

      for (let i = 0; i < 5; i++) {
        const r = await api.claim({ code: wrong, controller: { name: 'attacker', platform: 'web' } });
        expectRestError(r, { status: 400, code: 'PAIR_CODE_INVALID' });
      }
      // 6th attempt with the correct code must be rejected: code is burned
      const r6 = await api.claim({ code: real, controller: { name: 'victim', platform: 'web' } });
      expectRestError(r6, { status: 429, code: 'PAIR_ATTEMPTS_EXCEEDED' });
      // still rejected on retry
      const r7 = await api.claim({ code: real, controller: { name: 'victim', platform: 'web' } });
      assert.equal(r7.status, 429, r7.text);
      assert.equal(r7.json.error.code, 'PAIR_ATTEMPTS_EXCEEDED');

      // no pairing was created
      const list = await api.hostPairings(host.token);
      assert.equal(list.status, 200, list.text);
      assert.deepEqual(list.json.controllers, []);

      // wait out the 5 s code-creation cooldown, then a fresh code works
      await sleep(5200);
      const c2 = await api.createCode(host.token);
      assert.equal(c2.status, 201, c2.text);
      assert.notEqual(c2.json.code, real);
      const ok = await api.claim({ code: c2.json.code, controller: { name: 'legit', platform: 'web' } });
      assert.equal(ok.status, 200, ok.text);
      assert.equal(ok.json.host.device_id, host.device_id);
    },
    timeoutMs: 20000,
  },
];
