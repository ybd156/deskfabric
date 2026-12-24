// E2E-02 会话：request → invite → accept → opened → 假 host 发 N 帧 → 假 controller 收到 N 帧且帧头字段正确
import assert from 'node:assert/strict';
import {
  registerHost,
  pairController,
  connectHost,
  connectController,
  openSession,
  expectError,
  DEFAULT_CAPS,
  sleep,
} from '../lib/api.mjs';
import { goldenFrame, frameWithJpegBytes, frameOfTotalSize, pseudoJpeg } from '../lib/frames.mjs';

function parseHeader(buf) {
  return {
    magic: buf.subarray(0, 2).toString('hex'),
    version: buf[2],
    flags: buf[3],
    seq: buf.readUInt32BE(4),
    ts: Number(buf.readBigUInt64BE(8)),
    width: buf.readUInt16BE(16),
    height: buf.readUInt16BE(18),
    jpeg_bytes: buf.readUInt32BE(20),
  };
}

export default [
  {
    id: 'E2E-02',
    name: 'session-frames',
    title: '会话建立 + 6 帧转发（含 512KiB 边界）+ 帧头字段正确 + 关闭',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'PC-02', platform: 'windows' });
      const ctl = await pairController(api, host, { name: 'web-02', platform: 'web' });
      const hostWs = track(await connectHost(base, host));
      const ctlWs = track(await connectController(base, ctl));

      const { session_id, invite, openedC, openedH } = await openSession({
        controllerWs: ctlWs,
        hostWs,
        hostDeviceId: host.device_id,
        preset: 'balanced',
      });

      // invite payload
      assert.equal(invite.payload.controller.controller_id, ctl.controller_id);
      assert.equal(invite.payload.controller.name, ctl.name);
      assert.equal(invite.payload.controller.platform, 'web');
      assert.deepEqual(invite.payload.requested, { preset: 'balanced' });

      // opened payload (controller view)
      const p = openedC.payload;
      assert.equal(p.host.device_id, host.device_id);
      assert.equal(p.host.name, host.name);
      assert.equal(p.host.platform, 'windows');
      assert.equal(p.controller.controller_id, ctl.controller_id);
      assert.equal(p.controller.name, ctl.name);
      assert.equal(p.controller.platform, 'web');
      assert.deepEqual(p.capabilities, DEFAULT_CAPS);
      assert.equal(p.stream.preset, 'balanced');
      assert.equal(p.stream.fps, 60);
      assert.equal(p.stream.long_edge, 960);
      assert.equal(p.stream.quality, 60);
      assert.equal(p.stream.max_bitrate_kbps, 12000);
      assert.equal(p.stream.actual_fps, 0);
      assert.equal(p.stream.frame_seq, 0);
      assert.equal(p.stream.dropped, 0);
      assert.equal(p.stream.adaptive, 'none');
      assert.equal(p.limits.max_frame_bytes, 524288);
      assert.equal(p.limits.max_stream_fps, 240);
      assert.equal(p.limits.max_bitrate_kbps, 200000);
      assert.equal(p.limits.max_input_msg_per_sec, 60);
      assert.equal(openedH.payload.session_id, undefined); // session_id lives on the envelope

      // N frames covering golden, mid sizes, min and max legal sizes
      const frames = [
        { buf: goldenFrame(), seq: 1, ts: 1798000000000, w: 960, h: 540, jpeg: 12 },
        { buf: frameWithJpegBytes(1000, { seq: 2, ts: 1798000000100, width: 1280, height: 720 }), seq: 2, ts: 1798000000100, w: 1280, h: 720, jpeg: 1000 },
        { buf: frameOfTotalSize(65560, { seq: 3, ts: 1798000000200, width: 960, height: 540 }), seq: 3, ts: 1798000000200, w: 960, h: 540, jpeg: 65536 },
        { buf: frameOfTotalSize(102424, { seq: 4, ts: 1798000000300, width: 960, height: 540 }), seq: 4, ts: 1798000000300, w: 960, h: 540, jpeg: 102400 },
        { buf: frameWithJpegBytes(4, { seq: 5, ts: 1798000000400, width: 320, height: 240 }), seq: 5, ts: 1798000000400, w: 320, h: 240, jpeg: 4 },
        { buf: frameOfTotalSize(524288, { seq: 6, ts: 1798000000500, width: 1920, height: 1080 }), seq: 6, ts: 1798000000500, w: 1920, h: 1080, jpeg: 524264 },
      ];
      for (const f of frames) hostWs.sendBinary(f.buf);

      const got = [];
      for (let i = 0; i < frames.length; i++) {
        const m = await ctlWs.waitFor((x) => x.kind === 'binary', { timeoutMs: 5000, label: `binary frame #${i + 1}` });
        got.push(m.data);
      }
      for (let i = 0; i < frames.length; i++) {
        const exp = frames[i];
        const buf = got[i];
        assert.equal(buf.length, exp.buf.length, `frame #${i + 1} length`);
        assert.ok(buf.equals(exp.buf), `frame #${i + 1} bytes differ from what host sent`);
        const h = parseHeader(buf);
        assert.equal(h.magic, '5244');
        assert.equal(h.version, 1);
        assert.equal(h.flags, 1);
        assert.equal(h.seq, exp.seq);
        assert.equal(h.ts, exp.ts);
        assert.equal(h.width, exp.w);
        assert.equal(h.height, exp.h);
        assert.equal(h.jpeg_bytes, exp.jpeg);
        assert.equal(h.jpeg_bytes, buf.length - 24);
        assert.equal(buf[24], 0xff);
        assert.equal(buf[25], 0xd8);
        assert.equal(buf[buf.length - 2], 0xff);
        assert.equal(buf[buf.length - 1], 0xd9);
      }
      // no extra binary frames
      const extra = await ctlWs.quiet(250);
      assert.equal(extra.filter((m) => m.kind === 'binary').length, 0, 'unexpected extra binary frames');

      // controller closes the session
      ctlWs.sendJson({ type: 'session.close', id: 'close-1', session_id, payload: { reason: 'user_closed' } });
      const closedC = await ctlWs.waitJson('session.closed', { timeoutMs: 3000 });
      const closedH = await hostWs.waitJson('session.closed', { timeoutMs: 3000 });
      assert.equal(closedC.json.session_id, session_id);
      assert.equal(closedH.json.session_id, session_id);
      assert.equal(closedC.json.payload.reason, 'user_closed');
      assert.equal(closedH.json.payload.reason, 'user_closed');
      assert.ok(closedC.json.payload.detail == null, 'detail should be null/absent');

      // after close: host frames must not reach the controller
      hostWs.sendBinary(goldenFrame());
      const after = await ctlWs.quiet(400);
      assert.equal(after.filter((m) => m.kind === 'binary').length, 0, 'frame after close must not be forwarded');

      // stale session_id is rejected
      ctlWs.sendJson({ type: 'input', id: 'stale-1', session_id, payload: { action: { kind: 'pointer.click', x: 0.5, y: 0.5 } } });
      const err = await expectError(ctlWs, { ref: 'stale-1' });
      assert.ok(['SESSION_NOT_FOUND', 'FORBIDDEN'].includes(err.code), `unexpected error code ${err.code}`);
    },
  },
];
