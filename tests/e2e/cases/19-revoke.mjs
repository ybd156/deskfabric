// E2E-19 撤销配对：host 撤销 controller / controller 撤销 host → 204；进行中会话 session.closed{rejected, unpaired}；
// 后续 session.request → FORBIDDEN；列表清空；重复 DELETE → 404 NOT_FOUND
import assert from 'node:assert/strict';
import {
  registerHost,
  pairController,
  connectHost,
  connectController,
  openSession,
  expectError,
  sleep,
} from '../lib/api.mjs';

export default [
  {
    id: 'E2E-19',
    name: 'revoke-pairing',
    title: 'host/controller 双向撤销配对：活跃会话关闭 rejected/unpaired + 后续 FORBIDDEN + 列表清空 + 404',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'PC-19', platform: 'windows' });
      const t0 = Date.now();
      const ctl1 = await pairController(api, host, { name: 'web-19a', platform: 'web' });
      const hostWs = track(await connectHost(base, host));
      const ctlWs1 = track(await connectController(base, ctl1));

      // --- A: host revokes controller while a session is active ---
      const s1 = await openSession({ controllerWs: ctlWs1, hostWs, hostDeviceId: host.device_id, reqId: 'c-19a' });
      const del1 = await api.deleteHostPairing(host.token, ctl1.controller_id);
      assert.equal(del1.status, 204, `DELETE host pairing → ${del1.status} ${del1.text}`);

      const cc = await ctlWs1.waitJson('session.closed', { timeoutMs: 3000 });
      const hc = await hostWs.waitJson('session.closed', { timeoutMs: 3000 });
      assert.equal(cc.json.session_id, s1.session_id);
      assert.equal(hc.json.session_id, s1.session_id);
      assert.equal(cc.json.payload.reason, 'rejected');
      assert.equal(cc.json.payload.detail, 'unpaired');
      assert.equal(hc.json.payload.reason, 'rejected');
      assert.equal(hc.json.payload.detail, 'unpaired');

      // subsequent session.request is forbidden and host gets no invite
      ctlWs1.sendJson({ type: 'session.request', id: 'rq-after-revoke', payload: { host_device_id: host.device_id } });
      const e1 = await expectError(ctlWs1, { ref: 'rq-after-revoke' });
      assert.equal(e1.code, 'FORBIDDEN');
      const inv = await hostWs.quiet(300);
      assert.equal(inv.filter((m) => m.kind === 'text' && m.data.includes('session.invite')).length, 0, 'no invite after revoke');

      // lists are empty
      const hl = await api.hostPairings(host.token);
      assert.equal(hl.status, 200);
      assert.deepEqual(hl.json.controllers, []);
      const cl = await api.controllerPairings(ctl1.token);
      assert.equal(cl.status, 200);
      assert.deepEqual(cl.json.hosts, []);

      // second delete → 404 NOT_FOUND
      const del1b = await api.deleteHostPairing(host.token, ctl1.controller_id);
      assert.equal(del1b.status, 404, del1b.text);
      assert.equal(del1b.json.error.code, 'NOT_FOUND');

      // --- B: controller revokes host ---
      const since = Date.now() - t0;
      if (since < 5200) await sleep(5200 - since);
      const ctl2 = await pairController(api, host, { name: 'web-19b', platform: 'web' });
      const ctlWs2 = track(await connectController(base, ctl2));
      const del2 = await api.deleteControllerPairing(ctl2.token, host.device_id);
      assert.equal(del2.status, 204, `DELETE controller pairing → ${del2.status} ${del2.text}`);

      ctlWs2.sendJson({ type: 'session.request', id: 'rq-after-revoke-b', payload: { host_device_id: host.device_id } });
      const e2 = await expectError(ctlWs2, { ref: 'rq-after-revoke-b' });
      assert.equal(e2.code, 'FORBIDDEN');
      const invB = await hostWs.quiet(300);
      assert.equal(invB.filter((m) => m.kind === 'text' && m.data.includes('session.invite')).length, 0, 'no invite after controller revoke');

      const hl2 = await api.hostPairings(host.token);
      assert.deepEqual(hl2.json.controllers, []);
      const cl2 = await api.controllerPairings(ctl2.token);
      assert.deepEqual(cl2.json.hosts, []);

      const del2b = await api.deleteControllerPairing(ctl2.token, host.device_id);
      assert.equal(del2b.status, 404, del2b.text);
      assert.equal(del2b.json.error.code, 'NOT_FOUND');
    },
    timeoutMs: 30000,
  },
];
