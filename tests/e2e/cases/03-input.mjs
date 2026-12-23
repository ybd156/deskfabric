// E2E-03 输入转发：controller 发 §6 每类动作（合法边界值）→ host 收到原样动作
import assert from 'node:assert/strict';
import {
  registerHost,
  pairController,
  connectHost,
  connectController,
  openSession,
  sleep,
} from '../lib/api.mjs';

export const VALID_ACTIONS = [
  { kind: 'pointer.move', x: 0, y: 0 },
  { kind: 'pointer.move', x: 1, y: 1 },
  { kind: 'pointer.click', x: 0.5123, y: 0.441, button: 'left', count: 1 },
  { kind: 'pointer.click', x: 0.9999, y: 0.0001, button: 'right', count: 2 },
  { kind: 'pointer.down', x: 0.5, y: 0.5, button: 'middle' },
  { kind: 'pointer.up', x: 0.5, y: 0.5 },
  { kind: 'pointer.scroll', x: 0.5, y: 0.5, delta_x: 0, delta_y: 20 },
  { kind: 'pointer.scroll', x: 0.5, y: 0.5, delta_x: -20, delta_y: 0 },
  { kind: 'pointer.drag', from_x: 0, from_y: 0, to_x: 1, to_y: 1, duration_ms: 50 },
  { kind: 'pointer.drag', from_x: 0.25, from_y: 0.75, to_x: 0.75, to_y: 0.25, duration_ms: 3000 },
  { kind: 'key', code: 'Enter' },
  { kind: 'key', code: 'DpadCenter', action: 'press', modifiers: [] },
  { kind: 'key', code: 'F12', action: 'down', modifiers: ['ShiftLeft', 'ControlRight', 'AltLeft', 'MetaRight'] },
  { kind: 'key', code: 'ArrowUp', action: 'up' },
  { kind: 'text', text: 'Hello 世界\n\t' },
  { kind: 'text', text: 'x'.repeat(1024) },
  { kind: 'text', text: '\u{1F600}'.repeat(1024) }, // 1024 scalars, exactly 4096 UTF-8 bytes
];

export default [
  {
    id: 'E2E-03',
    name: 'input-forwarding-valid',
    title: '§6 全部合法动作（含边界值）原样转发到 host',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'PC-03', platform: 'windows' });
      const ctl = await pairController(api, host, { name: 'web-03', platform: 'web' });
      const hostWs = track(await connectHost(base, host));
      const ctlWs = track(await connectController(base, ctl));
      const { session_id } = await openSession({ controllerWs: ctlWs, hostWs, hostDeviceId: host.device_id });

      const sent = [];
      VALID_ACTIONS.forEach((action, i) => {
        const id = `in-${i + 1}`;
        ctlWs.sendJson({ type: 'input', id, session_id, payload: { action } });
        sent.push({ id, action });
      });

      for (const { id, action } of sent) {
        const { json } = await hostWs.waitJson('input', {
          timeoutMs: 4000,
          label: `input id=${id} kind=${action.kind}`,
          where: (j) => j.id === id,
        });
        assert.equal(json.session_id, session_id, `session_id for ${id}`);
        assert.equal(json.type, 'input');
        assert.deepEqual(json.payload.action, action, `action for ${id} not forwarded verbatim`);
      }

      // nothing else must arrive at the host
      const extra = await hostWs.quiet(250);
      assert.equal(extra.length, 0, `unexpected extra host messages: ${extra.map((m) => m.kind).join(',')}`);

      // no error frames were sent to the controller
      const ctlExtra = await ctlWs.quiet(100);
      assert.equal(ctlExtra.filter((m) => m.kind === 'text').length, 0, 'controller got unexpected text frames');
    },
  },
];
