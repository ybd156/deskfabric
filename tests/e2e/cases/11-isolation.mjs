// E2E-11 会话隔离：会话 A 的帧/输入只到 A 的成员；非成员（B）引用 A 的 session_id 被拒（error FORBIDDEN + close 4006，
// 依据 PROTOCOL §10.1 4006「越权路由：非会话成员发会话消息」）；B 的帧不进 A；A 不受影响
import assert from 'node:assert/strict';
import {
  registerHost,
  pairController,
  connectHost,
  connectController,
  openSession,
  sleep,
} from '../lib/api.mjs';
import { goldenFrame as gf } from '../lib/frames.mjs';

/** Send one session-scoped message from a non-member; the relay must answer with an
 *  error (FORBIDDEN/SESSION_NOT_FOUND) and/or close the offending connection with 4006. */
async function expectNonMemberRejected(ws, msg, label) {
  let gotError = null;
  ws.sendJson(msg);
  const first = await ws.waitFor((m) => (m.kind === 'text' && m.data.includes('"error"')) || m.kind === 'close', {
    timeoutMs: 3000,
    label: `${label} error/close`,
  });
  if (first.kind === 'text') {
    const j = JSON.parse(first.data.toString('utf8'));
    gotError = j.payload?.code ?? j.code ?? null;
    assert.ok(['FORBIDDEN', 'SESSION_NOT_FOUND'].includes(gotError), `${label}: unexpected error ${gotError}`);
    // protocol: non-member session message → the offending connection is closed with 4006
    const close = await ws.waitClose(3000);
    assert.equal(close.code, 4006, `${label}: expected close 4006 FORBIDDEN, got ${close.code}`);
    return { error: gotError, close: close.code };
  }
  assert.equal(first.code, 4006, `${label}: expected close 4006 FORBIDDEN, got ${first.code}`);
  return { error: null, close: first.code };
}

export default [
  {
    id: 'E2E-11',
    name: 'session-isolation',
    title: '两会话并行隔离：帧/输入/关闭均不可跨会话；非成员引用 session_id → FORBIDDEN/close 4006',
    async fn({ api, base, track }) {
      const hostA = await registerHost(api, { name: 'PC-A', platform: 'windows' });
      const ctlA = await pairController(api, hostA, { name: 'web-A', platform: 'web' });
      const hostB = await registerHost(api, { name: 'PC-B', platform: 'windows' });
      const ctlB = await pairController(api, hostB, { name: 'web-B', platform: 'web' });

      const hostWsA = track(await connectHost(base, hostA));
      const ctlWsA = track(await connectController(base, ctlA));
      const hostWsB = track(await connectHost(base, hostB));
      let ctlWsB = track(await connectController(base, ctlB));

      // open session A only
      const A = await openSession({ controllerWs: ctlWsA, hostWs: hostWsA, hostDeviceId: hostA.device_id, reqId: 'c-a' });

      // 1) ctlB sends input tagged with A's session_id → rejected (error FORBIDDEN) + connection closed 4006
      const r1 = await expectNonMemberRejected(
        ctlWsB,
        { type: 'input', id: 'in-iso', session_id: A.session_id, payload: { action: { kind: 'pointer.click', x: 0.5, y: 0.5 } } },
        'non-member input'
      );
      assert.equal(r1.close, 4006);
      // hostA must not have received the foreign input
      const hostAExtra = await hostWsA.quiet(200);
      assert.equal(hostAExtra.filter((m) => m.kind === 'text' && m.data.includes('in-iso')).length, 0, 'non-member input leaked to hostA');

      // 2) ctlB reconnects and tries to close A's session → rejected + closed 4006; A stays active
      ctlWsB = track(await connectController(base, ctlB));
      const r2 = await expectNonMemberRejected(
        ctlWsB,
        { type: 'session.close', id: 'close-iso', session_id: A.session_id, payload: { reason: 'user_closed' } },
        'non-member session.close'
      );
      assert.equal(r2.close, 4006);
      const ctlAExtra = await ctlWsA.quiet(200);
      assert.equal(ctlAExtra.filter((m) => m.kind === 'text' && m.data.includes('session.closed')).length, 0, 'A was closed by a non-member');

      // 3) hostB sends frames (not in any session) → ctlA must not receive them
      hostWsB.sendBinary(gf());
      const leakedToA = await ctlWsA.quiet(400);
      assert.equal(leakedToA.filter((m) => m.kind === 'binary').length, 0, 'hostB frame leaked to ctlA');

      // 4) A is still active: ctlA input reaches hostA; frame from hostA reaches ctlA
      ctlWsA.sendJson({ type: 'input', id: 'in-a', session_id: A.session_id, payload: { action: { kind: 'pointer.click', x: 0.2, y: 0.3 } } });
      const gotA = await hostWsA.waitJson('input', { timeoutMs: 3000, where: (j) => j.id === 'in-a' });
      assert.deepEqual(gotA.json.payload.action, { kind: 'pointer.click', x: 0.2, y: 0.3 });
      hostWsA.sendBinary(gf());
      const frameA = await ctlWsA.waitFor((m) => m.kind === 'binary', { timeoutMs: 3000 });
      assert.ok(frameA.data.equals(gf()));
      // hostB gets no input from ctlA
      const hostBExtra = await hostWsB.quiet(100);
      assert.equal(hostBExtra.filter((m) => m.kind === 'text' && m.data.includes('"input"')).length, 0, 'ctlA input leaked to hostB');

      // 5) open session B while A is active → both run independently
      ctlWsB = track(await connectController(base, ctlB));
      const B = await openSession({ controllerWs: ctlWsB, hostWs: hostWsB, hostDeviceId: hostB.device_id, reqId: 'c-b' });
      assert.notEqual(B.session_id, A.session_id);

      hostWsB.sendBinary(gf());
      const frameB = await ctlWsB.waitFor((m) => m.kind === 'binary', { timeoutMs: 3000 });
      assert.ok(frameB.data.equals(gf()));
      const noCross = await ctlWsA.quiet(300);
      assert.equal(noCross.filter((m) => m.kind === 'binary').length, 0, 'session B frame leaked into ctlA');

      ctlWsB.sendJson({ type: 'input', id: 'in-b', session_id: B.session_id, payload: { action: { kind: 'key', code: 'Enter' } } });
      const gotB = await hostWsB.waitJson('input', { timeoutMs: 3000, where: (j) => j.id === 'in-b' });
      assert.deepEqual(gotB.json.payload.action, { kind: 'key', code: 'Enter' });
      const noCross2 = await hostWsA.quiet(200);
      assert.equal(noCross2.length, 0, 'session B input leaked into hostA');

      // 6) close B: A unaffected
      ctlWsB.sendJson({ type: 'session.close', id: 'close-b', session_id: B.session_id, payload: { reason: 'user_closed' } });
      await ctlWsB.waitJson('session.closed', { timeoutMs: 3000, where: (j) => j.session_id === B.session_id });
      await hostWsB.waitJson('session.closed', { timeoutMs: 3000, where: (j) => j.session_id === B.session_id });
      const aMsgs = await ctlWsA.quiet(300);
      assert.equal(aMsgs.filter((m) => m.kind === 'text' && m.data.includes('session.closed')).length, 0, 'closing B must not notify A');

      // A still forwards
      hostWsA.sendBinary(gf());
      const frameA2 = await ctlWsA.waitFor((m) => m.kind === 'binary', { timeoutMs: 3000 });
      assert.ok(frameA2.data.equals(gf()));
      await sleep(20);
    },
  },
];
