// E2E-05 流参数：stream.configure 合法值转发 + 越界值 relay 校验拒绝（INVALID_REQUEST，不转发）；
// host 应用后 stream.state 广播；configure 速率限制 5/s（第 6 次/秒 RATE_LIMITED）
// 依据：PROTOCOL.md §9「硬上限（relay 校验 + host 钳制）：fps∈[1,240]、long_edge∈[320,1920]、quality∈[40,85]、max_bitrate_kbps∈[0,200000]」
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
    id: 'E2E-05',
    name: 'stream-configure-clamp',
    title: 'stream.configure 合法转发 / 越界 → INVALID_REQUEST（不转发）→ host stream.state 广播；第 6 次/秒 RATE_LIMITED',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'PC-05', platform: 'windows' });
      const ctl = await pairController(api, host, { name: 'web-05', platform: 'web' });
      const hostWs = track(await connectHost(base, host));
      const ctlWs = track(await connectController(base, ctl));
      const { session_id } = await openSession({ controllerWs: ctlWs, hostWs, hostDeviceId: host.device_id, preset: 'balanced' });

      // 1) in-range configure is forwarded to the host unchanged
      const req = { preset: 'high', fps: 60, long_edge: 1280, quality: 70, max_bitrate_kbps: 25000 };
      ctlWs.sendJson({ type: 'stream.configure', id: 'sc-1', session_id, payload: req });
      const fwd = await hostWs.waitJson('stream.configure', { timeoutMs: 3000, where: (j) => j.id === 'sc-1' });
      assert.equal(fwd.json.session_id, session_id);
      assert.deepEqual(fwd.json.payload, req, 'in-range configure payload must reach host unchanged');

      // 2) out-of-range values are rejected by the relay (validation, not clamp) and NOT forwarded
      const bad = [
        { id: 'sc-bad-fps', payload: { fps: 241 }, why: 'fps>240' },
        { id: 'sc-bad-fps0', payload: { fps: 0 }, why: 'fps<1' },
        { id: 'sc-bad-edge', payload: { long_edge: 4000 }, why: 'long_edge>1920' },
        { id: 'sc-bad-quality', payload: { quality: 100 }, why: 'quality>85' },
        { id: 'sc-bad-bitrate', payload: { max_bitrate_kbps: 200001 }, why: 'max_bitrate_kbps>200000' },
        { id: 'sc-bad-preset', payload: { preset: 'ultra' }, why: 'unknown preset' },
      ];
      for (const b of bad) {
        ctlWs.sendJson({ type: 'stream.configure', id: b.id, session_id, payload: b.payload });
        const err = await ctlWs.waitJson('error', { timeoutMs: 3000, where: (j) => j.payload?.ref === b.id });
        assert.equal(err.json.payload.code, 'INVALID_REQUEST', `${b.why}: expected INVALID_REQUEST, got ${JSON.stringify(err.json.payload)}`);
      }
      // none of the rejected configures reached the host
      const hostLeak = await hostWs.quiet(250);
      for (const m of hostLeak) {
        if (m.kind === 'text' && m.data.includes('stream.configure')) {
          const j = JSON.parse(m.data.toString('utf8'));
          assert.ok(!bad.some((b) => b.id === j.id), `rejected configure ${j.id} was forwarded to host`);
        }
      }

      // 3) host applies and broadcasts stream.state to the controller (H→R→C; no host echo required)
      const clamped = { preset: 'high', fps: 60, long_edge: 1280, quality: 70, max_bitrate_kbps: 25000, actual_kbps: 0, actual_fps: 0, frame_seq: 0, dropped: 0, adaptive: 'none' };
      hostWs.sendJson({ type: 'stream.state', session_id, payload: clamped });
      const stC = await ctlWs.waitJson('stream.state', { timeoutMs: 3000 });
      assert.deepEqual(stC.json.payload, clamped);

      // 4) burst of 6 valid configure within ~1s: at most 5 accepted, the rest RATE_LIMITED
      const ids = [];
      for (let i = 0; i < 6; i++) {
        const id = `sc-burst-${i}`;
        ids.push(id);
        ctlWs.sendJson({ type: 'stream.configure', id, session_id, payload: { fps: 10 + i } });
      }
      const err = await ctlWs.waitJson('error', {
        timeoutMs: 3000,
        where: (j) => j.payload?.ref != null && ids.includes(j.payload.ref),
      });
      assert.equal(err.json.payload.code, 'RATE_LIMITED');
      // PROTOCOL.md's error shape carries only code/message/retryable(+ref); retry_after_ms is not specified
      if (err.json.payload.retry_after_ms !== undefined) {
        assert.ok(err.json.payload.retry_after_ms > 0, 'retry_after_ms, when present, should be positive');
      }

      // 5) wait out the window, then a single configure is accepted and forwarded again
      await sleep(1200);
      ctlWs.sendJson({ type: 'stream.configure', id: 'sc-after', session_id, payload: { fps: 12 } });
      const after = await hostWs.waitJson('stream.configure', { timeoutMs: 3000, where: (j) => j.id === 'sc-after' });
      assert.deepEqual(after.json.payload, { fps: 12 });
    },
  },
];
