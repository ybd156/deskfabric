// E2E-17 输入限速：>60 条/秒持续 5 s → error RATE_LIMITED（非致命丢弃）→ close 4004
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
    id: 'E2E-17',
    name: 'input-flood-ratelimit',
    title: '持续超速输入（~140/s 共 8s）→ RATE_LIMITED 错误 + close 4004',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'PC-17', platform: 'windows' });
      const ctl = await pairController(api, host, { name: 'web-17', platform: 'web' });
      const hostWs = track(await connectHost(base, host));
      const ctlWs = track(await connectController(base, ctl));
      const { session_id } = await openSession({ controllerWs: ctlWs, hostWs, hostDeviceId: host.device_id });

      let rateLimited = 0;
      let hostClosed = null;
      const action = { kind: 'pointer.click', x: 0.5, y: 0.5 };
      const started = Date.now();
      let n = 0;
      // Schedule-driven pacing (nominal 140 msg/s): Windows timer granularity (~15.6ms)
      // makes sleep(7) yield only ~60/s, so catch up to a target count per elapsed time.
      const RATE = 140;
      // The relay evaluates the 5 s sustained-over-limit close when the next message arrives
      // (bucket drains at ~1.5 s for 140/s; close 4004 at ~6.5 s) — flood for 8 s to cover it.
      while (Date.now() - started < 8000) {
        if (ctlWs.closeInfo) break;
        const target = Math.floor(((Date.now() - started) / 1000) * RATE) + 1;
        while (n < target) {
          ctlWs.sendJson({ type: 'input', id: `f-${n}`, session_id, payload: { action } });
          n += 1;
        }
        for (const m of ctlWs.drain()) {
          if (m.kind === 'text' && m.data.includes('RATE_LIMITED')) rateLimited += 1;
        }
        // 洪水期间 relay 可能在循环尚未结束时就把 controller 踢掉并给 host 发
        // session.closed；必须保留它，不能在排空输入转发消息时一起丢掉。
        for (const m of hostWs.drain()) {
          if (m.kind === 'text' && m.data.includes('"session.closed"')) {
            hostClosed = JSON.parse(m.data);
          }
        }
        await sleep(2);
      }
      // collect whatever errors arrive after the loop
      await sleep(200);
      for (const m of ctlWs.drain()) {
        if (m.kind === 'text' && m.data.includes('RATE_LIMITED')) rateLimited += 1;
      }
      assert.ok(rateLimited > 0, `expected RATE_LIMITED errors while flooding, got ${rateLimited} (sent ${n})`);
      const closed = await ctlWs.waitClose(4000);
      assert.equal(closed.code, 4004, `expected close 4004 after sustained flood, got ${closed.code}`);
      // host saw the session end（可能已在洪水循环内收到，waitJson 只等未读消息）
      const hc = hostClosed
        ? { json: hostClosed }
        : await hostWs.waitJson('session.closed', { timeoutMs: 3000 });
      assert.equal(hc.json.session_id, session_id);
    },
    timeoutMs: 30000,
  },
];
