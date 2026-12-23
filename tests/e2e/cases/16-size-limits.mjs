// E2E-16 控制消息大小：64 KiB 边界（65536 合法转发，65537 → error PAYLOAD_TOO_LARGE）；
// 二进制 >1 MiB → 连接关闭且 close ∈ {1009, 1006}（或传输层重置），消息不转发（PROTOCOL v1.2 §2.2/§10.1）；
// 512 KiB < len ≤ 1 MiB → error FRAME_TOO_LARGE + close 4009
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
    id: 'E2E-16',
    name: 'control-size-limits',
    title: '文本控制消息 65536B 合法 / 65537B → PAYLOAD_TOO_LARGE；二进制 1MiB+1 → 连接关闭(1009/1006)不转发；600000B 与恰好 1048576B → FRAME_TOO_LARGE + 4009',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'PC-16', platform: 'windows' });
      const ctl = await pairController(api, host, { name: 'web-16', platform: 'web' });
      let hostWs = track(await connectHost(base, host));
      const ctlWs = track(await connectController(base, ctl));
      const { session_id } = await openSession({ controllerWs: ctlWs, hostWs, hostDeviceId: host.device_id });

      // build an input message whose serialized UTF-8 size is exactly `total` bytes
      const buildInput = (id, total) => {
        const baseMsg = { type: 'input', id, session_id, payload: { action: { kind: 'pointer.click', x: 0.5, y: 0.5 }, pad: '' } };
        const baseLen = Buffer.byteLength(JSON.stringify(baseMsg), 'utf8');
        const pad = total - baseLen;
        assert.ok(pad > 0, 'total too small');
        baseMsg.payload.pad = 'a'.repeat(pad);
        const str = JSON.stringify(baseMsg);
        assert.equal(Buffer.byteLength(str, 'utf8'), total);
        return str;
      };

      // 1) exactly 64 KiB: accepted and forwarded to host.
      // NOTE: the relay re-serializes forwarded text messages and adds `ts`, so the forwarded
      // byte length is slightly larger than the inbound 65536 — match by id and assert payload.
      const okStr = buildInput('in-64k', 65536);
      ctlWs.sendText(okStr);
      const got = await hostWs.waitJson('input', { timeoutMs: 3000, where: (j) => j.id === 'in-64k' });
      assert.equal(got.json.id, 'in-64k');
      assert.deepEqual(got.json.payload.action, { kind: 'pointer.click', x: 0.5, y: 0.5 });
      assert.equal(got.json.payload.pad, JSON.parse(okStr).payload.pad);

      // 2) 64 KiB + 1: rejected, not forwarded
      const tooBig = buildInput('in-64k1', 65537);
      ctlWs.sendText(tooBig);
      // relay's PAYLOAD_TOO_LARGE error carries no ref field (PROTOCOL.md shows ref in the error
      // example but does not require it); match on code only
      const err = await expectError(ctlWs, { code: 'PAYLOAD_TOO_LARGE', timeoutMs: 3000 });
      assert.equal(err.code, 'PAYLOAD_TOO_LARGE');
      const hostGot = await hostWs.quiet(300);
      assert.equal(hostGot.filter((m) => m.kind === 'text' && m.data.includes('in-64k1')).length, 0, 'oversized message must not be forwarded');
      // connection: single oversized control message is non-fatal (error only); if relay chooses to close it must be 4010
      if (ctlWs.closeInfo) assert.equal(ctlWs.closeInfo.code, 4010, `unexpected close ${ctlWs.closeInfo.code}`);

      // 3) binary message > 1 MiB: the relay must close the connection and MUST NOT process or
      // forward the message. Per PROTOCOL v1.2 §2.2/§7/§10.1 the client observes close 1009, or a
      // transport reset (1006) when the WS library cannot emit a close frame after the overrun.
      // Sent on the host connection that is in the active session, so forwarding would be observable.
      const huge = Buffer.alloc(1024 * 1024 + 1, 0x5a);
      huge[0] = 0x52;
      huge[1] = 0x44;
      hostWs.sendBinary(huge);
      const closed = await hostWs.waitClose(5000);
      assert.ok([1009, 1006, null].includes(closed.code), `expected close 1009/1006 (or transport reset) for >1MiB binary, got ${closed.code}`);
      const afterHuge = await ctlWs.quiet(300);
      assert.equal(afterHuge.filter((m) => m.kind === 'binary').length, 0, 'oversized binary must not be forwarded to controller');

      // 4) 512 KiB < len <= 1 MiB: in-band check → error FRAME_TOO_LARGE + close 4009
      hostWs = track(await connectHost(base, host));
      const mid = Buffer.alloc(600_000, 0x5a);
      mid[0] = 0x52;
      mid[1] = 0x44;
      hostWs.sendBinary(mid);
      const midErr = await hostWs.waitJson('error', { timeoutMs: 3000 });
      assert.equal(midErr.json.payload.code, 'FRAME_TOO_LARGE', `600000B binary: got ${JSON.stringify(midErr.json.payload)}`);
      const closed2 = await hostWs.waitClose(3000);
      assert.equal(closed2.code, 4009, `600000B binary: expected close 4009, got ${closed2.code}`);
      const afterMid = await ctlWs.quiet(150);
      assert.equal(afterMid.filter((m) => m.kind === 'binary').length, 0, '600000B binary must not be forwarded');

      // 5) exactly 1 MiB (1048576 B): still in-band FRAME_TOO_LARGE + close 4009 (PROTOCOL §7.6/§10.1;
      // only > 1 MiB is the transport-level 1009 path)
      hostWs = track(await connectHost(base, host));
      const exact = Buffer.alloc(1024 * 1024, 0x5a);
      exact[0] = 0x52;
      exact[1] = 0x44;
      hostWs.sendBinary(exact);
      const exactErr = await hostWs.waitJson('error', { timeoutMs: 3000 });
      assert.equal(exactErr.json.payload.code, 'FRAME_TOO_LARGE', `1048576B binary: got ${JSON.stringify(exactErr.json.payload)}`);
      const closed3 = await hostWs.waitClose(3000);
      assert.equal(closed3.code, 4009, `1048576B binary: expected close 4009, got ${closed3.code}`);
      const afterExact = await ctlWs.quiet(150);
      assert.equal(afterExact.filter((m) => m.kind === 'binary').length, 0, '1048576B binary must not be forwarded');
      await sleep(30);
    },
  },
];
