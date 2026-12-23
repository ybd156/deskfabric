// E2E-15 非法帧：每个负向向量 → error INVALID_FRAME（单次非致命，丢弃、不转发）；10 个/10 s → close 4003；
// 超限 524289 → error FRAME_TOO_LARGE + close 4009
import assert from 'node:assert/strict';
import {
  registerHost,
  pairController,
  connectHost,
  connectController,
  openSession,
  sleep,
} from '../lib/api.mjs';
import { vector, vectors, goldenFrame, MAX_FRAME_BYTES } from '../lib/frames.mjs';

export default [
  {
    id: 'E2E-15',
    name: 'invalid-frames',
    title: '非法帧向量逐个 → INVALID_FRAME（不转发）；累计 10 个/10s → close 4003；>512KiB → FRAME_TOO_LARGE + close 4009',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'PC-15', platform: 'windows' });
      const ctl = await pairController(api, host, { name: 'web-15', platform: 'web' });
      let hostWs = track(await connectHost(base, host));
      const ctlWs = track(await connectController(base, ctl));
      const { session_id } = await openSession({ controllerWs: ctlWs, hostWs, hostDeviceId: host.device_id });

      const negs = vectors().filter((v) => v.group === 'negative' || v.group === 'extra_negative');
      assert.ok(negs.length >= 8, 'expected at least 8 negative vectors');

      // A) one by one, spaced >1.2 s (error emission is rate-limited to 1/s; keeps <10 invalid frames per 10 s)
      for (const v of negs) {
        hostWs.sendBinary(v.bytes);
        const err = await hostWs.waitJson('error', { timeoutMs: 3000, label: `INVALID_FRAME for ${v.name}` });
        assert.equal(err.json.payload.code, 'INVALID_FRAME', `${v.name}: got ${err.json.payload.code}`);
        assert.equal(err.json.payload.retryable, true, `${v.name}: INVALID_FRAME retryable must be true (§7:444 / §10.2)`);
        const leaked = await ctlWs.quiet(60);
        assert.equal(leaked.filter((m) => m.kind === 'binary').length, 0, `${v.name} must not be forwarded to controller`);
        await sleep(1150);
      }

      // valid frame still works after all those invalid ones (connection is alive, session intact)
      hostWs.sendBinary(goldenFrame());
      const ok = await ctlWs.waitFor((m) => m.kind === 'binary', { timeoutMs: 3000 });
      assert.ok(ok.data.equals(goldenFrame()), 'valid frame after invalid ones must be forwarded');

      // B) 10 invalid frames within 10 s on one connection → close 4003
      hostWs.destroy();
      hostWs = track(await connectHost(base, host));
      const neg = vector('negative_magic_5245').bytes;
      for (let i = 0; i < 10; i++) {
        hostWs.sendBinary(neg);
        await sleep(30);
      }
      const closed = await hostWs.waitClose(4000);
      assert.equal(closed.code, 4003, `expected close 4003 after 10 invalid frames, got ${closed.code}`);

      // C) oversized frame → error FRAME_TOO_LARGE + close 4009
      hostWs = track(await connectHost(base, host));
      const over = vector('over_limit_total_524289').bytes;
      assert.equal(over.length, MAX_FRAME_BYTES + 1);
      hostWs.sendBinary(over);
      const err = await hostWs.waitJson('error', { timeoutMs: 3000, label: 'FRAME_TOO_LARGE' });
      assert.equal(err.json.payload.code, 'FRAME_TOO_LARGE');
      const closed2 = await hostWs.waitClose(3000);
      assert.equal(closed2.code, 4009, `expected close 4009, got ${closed2.code}`);

      // controller saw none of the invalid/oversized frames
      const all = await ctlWs.quiet(150);
      assert.equal(all.filter((m) => m.kind === 'binary').length, 0, 'no invalid/oversized frame may reach controller');
    },
    timeoutMs: 45000,
  },
];
