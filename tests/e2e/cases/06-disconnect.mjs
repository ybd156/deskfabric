// E2E-06 断线清理：controller 断线 → host 收到 session.closed{controller_disconnected}；
// host 断线 → controller 收到 session.closed{host_disconnected}；离线端 session.request → HOST_OFFLINE；重连后可开新会话
import assert from 'node:assert/strict';
import {
  registerHost,
  pairController,
  connectHost,
  connectController,
  openSession,
  expectError,
  DEFAULT_CAPS,
  DEFAULT_STREAM,
  sleep,
} from '../lib/api.mjs';

export default [
  {
    id: 'E2E-06',
    name: 'disconnect-cleanup',
    title: '两端断线分别通知对方 + HOST_OFFLINE + 重连重开会话',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'PC-06', platform: 'windows' });
      const ctl = await pairController(api, host, { name: 'web-06', platform: 'web' });
      let hostWs = track(await connectHost(base, host));
      let ctlWs = track(await connectController(base, ctl));

      // --- A: controller drops mid-session ---
      const s1 = await openSession({ controllerWs: ctlWs, hostWs, hostDeviceId: host.device_id });
      ctlWs.destroy();
      const c1 = await hostWs.waitJson('session.closed', { timeoutMs: 4000 });
      assert.equal(c1.json.session_id, s1.session_id);
      assert.equal(c1.json.payload.reason, 'controller_disconnected');

      // controller reconnects; host is still online → new session works
      ctlWs = track(await connectController(base, ctl));
      const s2 = await openSession({ controllerWs: ctlWs, hostWs, hostDeviceId: host.device_id, reqId: 'c-2' });

      // --- B: host drops mid-session ---
      hostWs.destroy();
      const c2 = await ctlWs.waitJson('session.closed', { timeoutMs: 4000 });
      assert.equal(c2.json.session_id, s2.session_id);
      assert.equal(c2.json.payload.reason, 'host_disconnected');

      // host offline → session.request returns HOST_OFFLINE
      ctlWs.sendJson({ type: 'session.request', id: 'rq-offline', payload: { host_device_id: host.device_id, requested: { preset: 'balanced' } } });
      const e1 = await expectError(ctlWs, { ref: 'rq-offline', timeoutMs: 3000 });
      assert.equal(e1.code, 'HOST_OFFLINE');

      // host reconnects → session.request works again
      hostWs = track(await connectHost(base, host));
      ctlWs.sendJson({ type: 'session.request', id: 'rq-again', payload: { host_device_id: host.device_id, stream: { preset: 'balanced' } } });
      const inv = await hostWs.waitJson('session.invite', { timeoutMs: 3000 });
      assert.match(inv.json.session_id, /^ses_[0-9a-f]{16}$/);
      assert.equal(inv.json.payload.controller.controller_id, ctl.controller_id);
      const s3 = inv.json.session_id;
      hostWs.sendJson({ type: 'session.accept', session_id: s3, payload: { capabilities: DEFAULT_CAPS, stream: DEFAULT_STREAM } });
      const openedC = await ctlWs.waitJson('session.opened', { timeoutMs: 3000 });
      const openedH = await hostWs.waitJson('session.opened', { timeoutMs: 3000 });
      assert.equal(openedC.json.session_id, s3);
      assert.equal(openedH.json.session_id, s3);

      // clean shutdown
      ctlWs.sendJson({ type: 'session.close', id: 'close-final', session_id: s3, payload: { reason: 'user_closed' } });
      await ctlWs.waitJson('session.closed', { timeoutMs: 3000 });
      await hostWs.waitJson('session.closed', { timeoutMs: 3000 });
      await sleep(50);
    },
  },
];
