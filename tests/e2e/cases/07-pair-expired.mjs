// E2E-07 过期配对码：TTL 为协议常量 300 s（固定）。若 relay 提供测试用 TTL 覆盖（RELAY_PAIR_TTL_S），
// 用 1 s TTL 实测 410 PAIR_CODE_EXPIRED；否则跳过并说明原因（不以 300 s 长等代替）。
import assert from 'node:assert/strict';
import { expectRestError, sleep } from '../lib/api.mjs';

export default [
  {
    id: 'E2E-07',
    name: 'pair-code-expired',
    title: '配对码过期 → 410 PAIR_CODE_EXPIRED（需 relay 支持 RELAY_PAIR_TTL_S 测试覆盖，否则 SKIP）',
    relayEnv: { RELAY_PAIR_TTL_S: '1' },
    async fn({ api }) {
      const reg = await api.register({ name: 'TTL-Host', platform: 'windows' });
      assert.equal(reg.status, 201, reg.text);
      const token = reg.json.device_token;
      const c = await api.createCode(token);
      assert.equal(c.status, 201, c.text);
      if (Number(c.json.ttl_s) !== 1) {
        return {
          skip: `relay 固定 TTL ${c.json.ttl_s}s（协议常量 300 s），未提供可注入 TTL 的测试开关（尝试 RELAY_PAIR_TTL_S=1 无效），无法在合理时间内实测过期；逻辑由 relay 单测覆盖，E2E 未验证`,
        };
      }
      const expiresAt = Number(c.json.expires_at);
      const waitMs = Math.max(0, expiresAt - Date.now()) + 300;
      await sleep(waitMs);
      const claim = await api.claim({ code: c.json.code, controller: { name: 'Late', platform: 'web' } });
      expectRestError(claim, { status: 410, code: 'PAIR_CODE_EXPIRED' });
      // expired code stays unusable
      const claim2 = await api.claim({ code: c.json.code, controller: { name: 'Late2', platform: 'web' } });
      expectRestError(claim2, { status: 410, code: 'PAIR_CODE_EXPIRED' });
    },
  },
];
