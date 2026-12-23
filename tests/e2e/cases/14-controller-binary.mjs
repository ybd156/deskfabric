// E2E-14 controller 发二进制帧：error FORBIDDEN + close 4006（会话外与会话内均拒绝；host 收到会话结束）
import assert from 'node:assert/strict';
import {
  registerHost,
  pairController,
  connectHost,
  connectController,
  openSession,
  sleep,
} from '../lib/api.mjs';
import { goldenFrame } from '../lib/frames.mjs';

export default [
  {
    id: 'E2E-14',
    name: 'controller-binary-forbidden',
    title: 'controller 发二进制帧 → error FORBIDDEN + close 4006（会话外/会话内）',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'PC-14', platform: 'windows' });
      const ctl = await pairController(api, host, { name: 'web-14', platform: 'web' });
      const hostWs = track(await connectHost(base, host));

      // 1) out of session
      let ctlWs = track(await connectController(base, ctl));
      ctlWs.sendBinary(goldenFrame());
      const err1 = await ctlWs.waitJson('error', { timeoutMs: 3000 });
      assert.equal(err1.json.payload.code, 'FORBIDDEN');
      const closed1 = await ctlWs.waitClose(3000);
      assert.equal(closed1.code, 4006, `expected close 4006, got ${closed1.code}`);

      // 2) inside an active session
      ctlWs = track(await connectController(base, ctl));
      const { session_id } = await openSession({ controllerWs: ctlWs, hostWs, hostDeviceId: host.device_id, reqId: 'c-14' });
      ctlWs.sendBinary(goldenFrame());
      const err2 = await ctlWs.waitJson('error', { timeoutMs: 3000 });
      assert.equal(err2.json.payload.code, 'FORBIDDEN');
      const closed2 = await ctlWs.waitClose(3000);
      assert.equal(closed2.code, 4006, `expected close 4006, got ${closed2.code}`);
      // host must be told the session ended (controller dropped)
      const hc = await hostWs.waitJson('session.closed', { timeoutMs: 3000 });
      assert.equal(hc.json.session_id, session_id);
      assert.ok(['controller_disconnected', 'protocol_error'].includes(hc.json.payload.reason), `host saw reason ${hc.json.payload.reason}`);

      // host frames after that are not delivered anywhere (no crash)
      hostWs.sendBinary(goldenFrame());
      await sleep(150);
    },
  },
];
