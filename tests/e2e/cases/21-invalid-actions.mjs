// E2E-21 非法输入 + 禁用远端切换：
// - remote_switch_allowed=false 时 mode.set → error FORBIDDEN（附 mode.state）
// - §6 非法动作 → error INVALID_ACTION（ref=id），不转发给 host，连接保持
// - 之后合法 input 仍正常转发
import assert from 'node:assert/strict';
import {
  registerHost,
  pairController,
  connectHost,
  connectController,
  openSession,
  expectError,
  capsWith,
  sleep,
} from '../lib/api.mjs';

export const INVALID_ACTIONS = [
  { kind: 'pointer.click', x: 1.2, y: 0.5 },
  { kind: 'pointer.click', x: 0.5, y: -0.01 },
  { kind: 'pointer.click', x: 0.5, y: 0.5, count: 3 },
  { kind: 'pointer.click', x: 0.5, y: 0.5, button: 'back' },
  { kind: 'pointer.scroll', x: 0.5, y: 0.5, delta_x: 0, delta_y: 0 },
  { kind: 'pointer.scroll', x: 0.5, y: 0.5, delta_x: 21, delta_y: 0 },
  { kind: 'pointer.scroll', x: 0.5, y: 0.5, delta_x: 0, delta_y: 1.5 },
  { kind: 'text', text: '' },
  { kind: 'text', text: 'a\u0000b' },
  { kind: 'text', text: 'x'.repeat(1025) },
  { kind: 'text', text: '\u{1F600}'.repeat(1024) + 'x' }, // 4097 UTF-8 bytes
  { kind: 'key', code: 'KeyAA' },
  { kind: 'key', code: 'Enter', action: 'tap' },
  { kind: 'key', code: 'Enter', modifiers: ['ShiftLeft', 'ShiftRight', 'ControlLeft', 'ControlRight', 'AltLeft'] },
  { kind: 'key', code: 'Enter', modifiers: ['KeyA'] },
  { kind: 'pointer.drag', from_x: 0.5, from_y: 0.5, to_x: 0.5, to_y: 0.5, duration_ms: 49 },
  { kind: 'pointer.drag', from_x: 0.5, from_y: 0.5, to_x: 0.5, to_y: 0.5, duration_ms: 3001 },
  { kind: 'pointer.move', x: 0.5 },
  { kind: 'pointer.click', x: NaN, y: 0.5 }, // serialises as null
  { kind: 'hover', x: 0.5, y: 0.5 },
  { kind: 'pointer.drag', from_x: 0.5, from_y: 0.5, to_x: 1.5, to_y: 0.5 },
];

export default [
  {
    id: 'E2E-21',
    name: 'invalid-actions-and-remote-switch-disabled',
    title: 'remote_switch_allowed=false → mode.set FORBIDDEN；21 个非法动作 → INVALID_ACTION 不转发；合法 input 仍转发',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'Pixel-21', platform: 'android_phone' });
      const ctl = await pairController(api, host, { name: 'web-21', platform: 'web' });
      const hostWs = track(await connectHost(base, host));
      const ctlWs = track(await connectController(base, ctl));

      const caps = capsWith({ backend: { remote_switch_allowed: false, requested: 'auto', active: 'nonroot', root_available: false, fallback_reason: 'root_not_granted' } });
      const { session_id } = await openSession({ controllerWs: ctlWs, hostWs, hostDeviceId: host.device_id, capabilities: caps });

      const modeState = {
        requested: 'auto', active: 'nonroot', root_available: false, fallback_reason: 'root_not_granted',
        remote_switch_allowed: false, since: Date.now(), capabilities: caps,
      };
      hostWs.sendJson({ type: 'mode.state', session_id, payload: modeState });
      await ctlWs.waitJson('mode.state', { timeoutMs: 3000 });

      // 1) mode.set while remote switching is disabled → FORBIDDEN (+ optional mode.state)
      ctlWs.sendJson({ type: 'mode.set', id: 'ms-deny', session_id, payload: { mode: 'root' } });
      const deny = await expectError(ctlWs, { ref: 'ms-deny', timeoutMs: 3000 });
      assert.equal(deny.code, 'FORBIDDEN');
      const denyMsg = await ctlWs.waitJson('mode.state', { timeoutMs: 1500 }).catch(() => null);
      if (denyMsg) assert.equal(denyMsg.json.payload.remote_switch_allowed, false);

      // 2) invalid actions: error INVALID_ACTION with ref=id, never forwarded to host
      let i = 0;
      for (const action of INVALID_ACTIONS) {
        i += 1;
        const id = `bad-${i}`;
        ctlWs.sendJson({ type: 'input', id, session_id, payload: { action } });
        const err = await expectError(ctlWs, { ref: id, timeoutMs: 3000 });
        assert.equal(err.code, 'INVALID_ACTION', `action #${i} ${JSON.stringify(action)} → ${err.code}`);
      }
      const hostSaw = await hostWs.quiet(400);
      assert.equal(hostSaw.filter((m) => m.kind === 'text' && m.data.includes('"input"')).length, 0, 'invalid actions must not be forwarded to host');

      // 3) connection is still alive and valid input is forwarded
      ctlWs.sendJson({ type: 'input', id: 'good-1', session_id, payload: { action: { kind: 'pointer.click', x: 0.25, y: 0.75 } } });
      const got = await hostWs.waitJson('input', { timeoutMs: 3000, where: (j) => j.id === 'good-1' });
      assert.deepEqual(got.json.payload.action, { kind: 'pointer.click', x: 0.25, y: 0.75 });

      // ping still works (session + connection healthy)
      ctlWs.sendJson({ type: 'ping', id: 'p-21', payload: { echo: 7 } });
      const pong = await ctlWs.waitJson('pong', { timeoutMs: 3000, where: (j) => j.id === 'p-21' });
      assert.equal(pong.json.payload.echo, 7);
      await sleep(20);
    },
  },
];
