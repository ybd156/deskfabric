// E2E-01 注册 → 生成配对码 → claim → 配对列表可见（host online=true）
// plus pairing-code lifecycle: single use, new code invalidates old, create rate limit.
import assert from 'node:assert/strict';
import {
  expectRestError,
  registerHost,
  pairController,
  connectHost,
  connectController,
  sleep,
} from '../lib/api.mjs';

export default [
  {
    id: 'E2E-01',
    name: 'pairing-happy-path',
    title: '注册 → 配对码 → claim → 配对列表 online 状态',
    async fn({ api, track }) {
      const h = await api.healthz();
      assert.equal(h.status, 200);
      assert.equal(h.json.status, 'ok');
      assert.equal(h.json.proto, 1);
      assert.equal(typeof h.json.time, 'number');
      assert.equal(typeof h.json.devices_online, 'number');

      const host = await registerHost(api, { name: '客厅电视', platform: 'android_tv', client_version: '0.1.0' });

      const c = await api.createCode(host.token);
      assert.equal(c.status, 201, c.text);
      assert.match(c.json.code, /^[0-9]{6}$/);
      assert.equal(c.json.ttl_s, 300);
      assert.equal(typeof c.json.expires_at, 'number');
      const now = Date.now();
      assert.ok(c.json.expires_at > now + 250_000 && c.json.expires_at < now + 310_000, `expires_at not ~now+300s: ${c.json.expires_at} vs ${now}`);

      const r = await api.claim({ code: c.json.code, controller: { name: 'iPhone 15', platform: 'ios' } });
      assert.equal(r.status, 200, r.text);
      assert.match(r.json.controller_id, /^ctl_[0-9a-f]{16}$/);
      assert.match(r.json.controller_token, /^rdt_[A-Za-z0-9_-]{43}$/);
      assert.equal(r.json.proto, 1);
      assert.equal(r.json.host.device_id, host.device_id);
      assert.equal(r.json.host.name, '客厅电视');
      assert.equal(r.json.host.platform, 'android_tv');
      // host credential must never leak in the claim response
      assert.ok(!r.text.includes(host.token), 'claim response leaked host device_token');

      // single-use
      const again = await api.claim({ code: c.json.code, controller: { name: 'second', platform: 'web' } });
      expectRestError(again, { status: 409, code: 'PAIR_CODE_USED' });

      const ctl = { controller_id: r.json.controller_id, token: r.json.controller_token, name: 'iPhone 15', platform: 'ios' };

      // pairing lists (nobody connected yet)
      const hp = await api.hostPairings(host.token);
      assert.equal(hp.status, 200, hp.text);
      assert.equal(hp.json.controllers.length, 1);
      const hc = hp.json.controllers[0];
      assert.equal(hc.controller_id, ctl.controller_id);
      assert.equal(hc.name, 'iPhone 15');
      assert.equal(hc.platform, 'ios');
      assert.equal(typeof hc.paired_at, 'number');
      assert.equal(hc.online, false);

      const cp = await api.controllerPairings(ctl.token);
      assert.equal(cp.status, 200, cp.text);
      assert.equal(cp.json.hosts.length, 1);
      const ch = cp.json.hosts[0];
      assert.equal(ch.device_id, host.device_id);
      assert.equal(ch.name, '客厅电视');
      assert.equal(ch.platform, 'android_tv');
      assert.equal(typeof ch.paired_at, 'number');
      assert.equal(ch.online, false);

      // online flags follow WS presence
      const hostWs = track(await connectHost(ctxBase(api), host));
      await sleep(100);
      const hp2 = await api.hostPairings(host.token);
      assert.equal(hp2.json.controllers[0].online, false, 'controller still offline');
      const cp2 = await api.controllerPairings(ctl.token);
      assert.equal(cp2.json.hosts[0].online, true, 'host should be online once WS is connected');

      const ctlWs = track(await connectController(ctxBase(api), ctl));
      await sleep(100);
      const hp3 = await api.hostPairings(host.token);
      assert.equal(hp3.json.controllers[0].online, true, 'controller should be online once WS is connected');

      // healthz devices_online reflects connected host
      const h2 = await api.healthz();
      assert.ok(h2.json.devices_online >= 1, `devices_online=${h2.json.devices_online}`);

      hostWs.sendClose(1000);
      ctlWs.sendClose(1000);
      await hostWs.waitClose(2000);
      await ctlWs.waitClose(2000);
      await sleep(100);
      const hp4 = await api.hostPairings(host.token);
      assert.equal(hp4.json.controllers[0].online, false, 'controller offline after close');
    },
  },
  {
    id: 'E2E-01b',
    name: 'pairing-code-lifecycle',
    title: '配对码：创建限速 1/5s、新码作废旧码、旧码 claim 失败',
    timeoutMs: 30000,
    async fn({ api }) {
      const host = await registerHost(api, { name: 'PC-01', platform: 'windows' });
      const c1 = await api.createCode(host.token);
      assert.equal(c1.status, 201, c1.text);
      const rl = await api.createCode(host.token);
      expectRestError(rl, { status: 429, code: 'RATE_LIMITED' });

      await sleep(5200);
      const c2 = await api.createCode(host.token);
      assert.equal(c2.status, 201, c2.text);
      assert.notEqual(c2.json.code, c1.json.code, 'new code should differ from old');

      const old = await api.claim({ code: c1.json.code, controller: { name: 'ctl-old', platform: 'web' } });
      expectRestError(old, { status: 400, code: 'PAIR_CODE_INVALID' });

      const ok = await api.claim({ code: c2.json.code, controller: { name: 'ctl-new', platform: 'web' } });
      assert.equal(ok.status, 200, ok.text);
      assert.equal(ok.json.host.device_id, host.device_id);
    },
  },
];

// helper: api.base is the relay base URL; connectHost expects base string
function ctxBase(api) {
  return api.base;
}
