// E2E-18 同身份顶替：同一 host/controller 的新连接使旧连接 close 4011（DEVICE_REPLACED），新连接可正常使用
import assert from 'node:assert/strict';
import {
  registerHost,
  pairController,
  connectHost,
  connectController,
  openSession,
  sleep,
} from '../lib/api.mjs';

export default [
  {
    id: 'E2E-18',
    name: 'device-replaced',
    title: '同身份新连接顶替旧连接 → 旧 close 4011；新连接可开会话',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'PC-18', platform: 'windows' });
      const ctl = await pairController(api, host, { name: 'web-18', platform: 'web' });

      // host replaced
      const hostWs1 = track(await connectHost(base, host));
      const hostWs2 = track(await connectHost(base, host));
      const h1Closed = await hostWs1.waitClose(3000);
      assert.equal(h1Closed.code, 4011, `old host connection should close 4011, got ${h1Closed.code}`);

      // controller replaced
      const ctlWs1 = track(await connectController(base, ctl));
      const ctlWs2 = track(await connectController(base, ctl));
      const c1Closed = await ctlWs1.waitClose(3000);
      assert.equal(c1Closed.code, 4011, `old controller connection should close 4011, got ${c1Closed.code}`);

      // new connections are functional: open a session
      const { session_id } = await openSession({ controllerWs: ctlWs2, hostWs: hostWs2, hostDeviceId: host.device_id, reqId: 'c-18' });
      hostWs2.sendJson({ type: 'ping', id: 'p-18', payload: { echo: 42 } });
      const pong = await hostWs2.waitJson('pong', { timeoutMs: 3000 });
      assert.equal(pong.json.payload.echo, 42);
      ctlWs2.sendJson({ type: 'ping', id: 'p-18b', payload: { echo: 43 } });
      const pong2 = await ctlWs2.waitJson('pong', { timeoutMs: 3000 });
      assert.equal(pong2.json.payload.echo, 43);

      // old connections must not receive anything / cannot be used
      assert.ok(hostWs1.closeInfo && ctlWs1.closeInfo);

      ctlWs2.sendJson({ type: 'session.close', id: 'cl-18', session_id, payload: { reason: 'user_closed' } });
      await ctlWs2.waitJson('session.closed', { timeoutMs: 3000 });
      await hostWs2.waitJson('session.closed', { timeoutMs: 3000 });
      await sleep(20);
    },
  },
];
