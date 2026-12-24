// E2E-25 P2P 信令转发（PROTOCOL.md §10）：controller↔host 会话内转发 p2p.offer/answer/ice/failed，
// 校验 session_id 归属与方向；错误方向 FORBIDDEN；缺 session_id / payload.session_id 不一致 → INVALID_REQUEST；
// 未知会话 → SESSION_NOT_FOUND；大 SDP（>4KB）原样转发。
import assert from 'node:assert/strict';
import {
  registerHost,
  pairController,
  connectHost,
  connectController,
  openSession,
} from '../lib/api.mjs';

export default [
  {
    id: 'E2E-25',
    name: 'p2p-signalling',
    title: 'p2p.offer/answer/ice/failed 会话内双向转发 + 方向/会话校验 + 大 SDP 透传',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'PC-25', platform: 'windows' });
      const ctl = await pairController(api, host, { name: 'web-25', platform: 'web' });
      const hostWs = track(await connectHost(base, host));
      const ctlWs = track(await connectController(base, ctl));
      const { session_id } = await openSession({ controllerWs: ctlWs, hostWs, hostDeviceId: host.device_id, preset: 'balanced' });

      // 1) controller → host: p2p.offer with a large SDP (~6KB) forwarded verbatim
      const sdp = 'v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n'.repeat(160);
      ctlWs.sendJson({ type: 'p2p.offer', id: 'po-1', session_id, payload: { session_id, sdp: { type: 'offer', sdp } } });
      const offer = await hostWs.waitJson('p2p.offer', { timeoutMs: 3000, where: (j) => j.id === 'po-1' });
      assert.equal(offer.json.session_id, session_id);
      assert.equal(offer.json.payload.session_id, session_id);
      assert.equal(offer.json.payload.sdp.type, 'offer');
      assert.equal(offer.json.payload.sdp.sdp, sdp);

      // 2) host → controller: p2p.answer
      hostWs.sendJson({ type: 'p2p.answer', id: 'pa-1', session_id, payload: { session_id, sdp: { type: 'answer', sdp: 'v=0\r\nanswer' } } });
      const answer = await ctlWs.waitJson('p2p.answer', { timeoutMs: 3000, where: (j) => j.id === 'pa-1' });
      assert.equal(answer.json.payload.sdp.type, 'answer');

      // 3) p2p.ice both directions, candidate may be null (end-of-candidates)
      ctlWs.sendJson({
        type: 'p2p.ice', id: 'pi-1', session_id,
        payload: { session_id, candidate: { candidate: 'candidate:1 1 udp 2122260223 192.168.1.2 50000 typ host', sdpMid: '0', sdpMLineIndex: 0, usernameFragment: 'abcd' } },
      });
      const iceC = await hostWs.waitJson('p2p.ice', { timeoutMs: 3000, where: (j) => j.id === 'pi-1' });
      assert.equal(iceC.json.payload.candidate.sdpMid, '0');
      assert.equal(iceC.json.payload.candidate.sdpMLineIndex, 0);
      assert.equal(iceC.json.payload.candidate.usernameFragment, 'abcd');

      hostWs.sendJson({ type: 'p2p.ice', id: 'pi-2', session_id, payload: { session_id, candidate: null } });
      const iceH = await ctlWs.waitJson('p2p.ice', { timeoutMs: 3000, where: (j) => j.id === 'pi-2' });
      assert.equal(iceH.json.payload.candidate, null);

      // 4) p2p.failed both directions
      hostWs.sendJson({ type: 'p2p.failed', id: 'pf-1', session_id, payload: { session_id, reason: 'ice_failed' } });
      const failed = await ctlWs.waitJson('p2p.failed', { timeoutMs: 3000, where: (j) => j.id === 'pf-1' });
      assert.equal(failed.json.payload.reason, 'ice_failed');

      // 5) wrong direction: host may not send p2p.offer, controller may not send p2p.answer
      hostWs.sendJson({ type: 'p2p.offer', id: 'po-h', session_id, payload: { session_id, sdp: { type: 'offer', sdp: 'v=0' } } });
      const e1 = await hostWs.waitJson('error', { timeoutMs: 3000, where: (j) => j.payload?.ref === 'po-h' });
      assert.equal(e1.json.payload.code, 'FORBIDDEN');

      ctlWs.sendJson({ type: 'p2p.answer', id: 'pa-c', session_id, payload: { session_id, sdp: { type: 'answer', sdp: 'v=0' } } });
      const e2 = await ctlWs.waitJson('error', { timeoutMs: 3000, where: (j) => j.payload?.ref === 'pa-c' });
      assert.equal(e2.json.payload.code, 'FORBIDDEN');

      // 6) missing envelope session_id → INVALID_REQUEST
      ctlWs.sendJson({ type: 'p2p.offer', id: 'po-x', payload: { sdp: { type: 'offer', sdp: 'v=0' } } });
      const e3 = await ctlWs.waitJson('error', { timeoutMs: 3000, where: (j) => j.payload?.ref === 'po-x' });
      assert.equal(e3.json.payload.code, 'INVALID_REQUEST');

      // 7) payload.session_id disagreeing with the envelope → INVALID_REQUEST
      ctlWs.sendJson({ type: 'p2p.offer', id: 'po-m', session_id, payload: { session_id: 'ses_0000000000000000', sdp: { type: 'offer', sdp: 'v=0' } } });
      const e4 = await ctlWs.waitJson('error', { timeoutMs: 3000, where: (j) => j.payload?.ref === 'po-m' });
      assert.equal(e4.json.payload.code, 'INVALID_REQUEST');

      // 8) unknown session → SESSION_NOT_FOUND
      ctlWs.sendJson({ type: 'p2p.offer', id: 'po-u', session_id: 'ses_ffffffffffffffff', payload: { session_id: 'ses_ffffffffffffffff', sdp: { type: 'offer', sdp: 'v=0' } } });
      const e5 = await ctlWs.waitJson('error', { timeoutMs: 3000, where: (j) => j.payload?.ref === 'po-u' });
      assert.equal(e5.json.payload.code, 'SESSION_NOT_FOUND');

      // 9) signalling failures do not break the session: a valid offer still forwards
      ctlWs.sendJson({ type: 'p2p.offer', id: 'po-2', session_id, payload: { session_id, sdp: { type: 'offer', sdp: 'v=0\r\nsecond' } } });
      const offer2 = await hostWs.waitJson('p2p.offer', { timeoutMs: 3000, where: (j) => j.id === 'po-2' });
      assert.equal(offer2.json.payload.sdp.sdp, 'v=0\r\nsecond');
    },
  },
];
