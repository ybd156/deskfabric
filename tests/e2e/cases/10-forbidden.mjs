// E2E-10 未配对/越权：controller 对未配对 host 发 session.request → error FORBIDDEN，host 不收到 invite
import assert from 'node:assert/strict';
import {
  registerHost,
  pairController,
  connectHost,
  connectController,
  expectError,
  sleep,
} from '../lib/api.mjs';

export default [
  {
    id: 'E2E-10',
    name: 'unpaired-forbidden',
    title: '未配对 session.request → FORBIDDEN 且 host 无 invite；不存在的 host_device_id 同样 FORBIDDEN',
    async fn({ api, base, track }) {
      // hostY: online, never paired with ctlX
      const hostY = await registerHost(api, { name: 'PC-Y', platform: 'windows' });
      const hostWsY = track(await connectHost(base, hostY));

      // hostX paired with ctlX
      const hostX = await registerHost(api, { name: 'PC-X', platform: 'windows' });
      const ctlX = await pairController(api, hostX, { name: 'web-X', platform: 'web' });
      const ctlWsX = track(await connectController(base, ctlX));

      // 1) ctlX → hostY (unpaired)
      ctlWsX.sendJson({ type: 'session.request', id: 'rq-unpaired', payload: { host_device_id: hostY.device_id, stream: { preset: 'balanced' } } });
      const e1 = await expectError(ctlWsX, { ref: 'rq-unpaired' });
      assert.equal(e1.code, 'FORBIDDEN');

      // hostY must not receive any invite
      const inv = await hostWsY.quiet(400);
      assert.equal(inv.filter((m) => m.kind === 'text' && m.data.includes('session.invite')).length, 0, 'unpaired host must not get session.invite');

      // 2) ctlX → non-existent host device
      ctlWsX.sendJson({ type: 'session.request', id: 'rq-ghost', payload: { host_device_id: 'dev_0000000000000000' } });
      const e2 = await expectError(ctlWsX, { ref: 'rq-ghost' });
      assert.ok(['FORBIDDEN', 'NOT_FOUND', 'HOST_OFFLINE'].includes(e2.code), `unexpected code ${e2.code}`);

      // 3) controller paired only to hostZ, asking for hostY
      const hostZ = await registerHost(api, { name: 'PC-Z', platform: 'windows' });
      const ctlZ = await pairController(api, hostZ, { name: 'web-Z', platform: 'web' });
      const ctlWsZ = track(await connectController(base, ctlZ));
      ctlWsZ.sendJson({ type: 'session.request', id: 'rq-z', payload: { host_device_id: hostY.device_id } });
      const e3 = await expectError(ctlWsZ, { ref: 'rq-z' });
      assert.equal(e3.code, 'FORBIDDEN');

      // 4) host receiving session.request (wrong direction) is rejected, not routed
      hostWsY.sendJson({ type: 'session.request', id: 'rq-host', payload: { host_device_id: hostY.device_id } });
      const e4 = await expectError(hostWsY, { ref: 'rq-host' });
      assert.ok(['FORBIDDEN', 'INVALID_REQUEST', 'UNSUPPORTED_TYPE'].includes(e4.code), `unexpected code ${e4.code}`);
      await sleep(50);
    },
  },
];
