// E2E-04 模式切换：假 host `mode.state` 上报 `auto→nonroot(root_not_granted)`；`mode.set nonroot` 应答；`active=none` 时 `backend_lost` 关会话
import assert from 'node:assert/strict';
import {
  registerHost,
  pairController,
  connectHost,
  connectController,
  openSession,
  capsWith,
  sleep,
} from '../lib/api.mjs';

export default [
  {
    id: 'E2E-04',
    name: 'backend-mode-protocol',
    title: 'mode.state 转发 / mode.get / mode.set 应答 / active=none → backend_lost',
    async fn({ api, base, track }) {
      const host = await registerHost(api, { name: 'Pixel-04', platform: 'android_phone' });
      const ctl = await pairController(api, host, { name: 'iPhone-04', platform: 'ios' });
      const hostWs = track(await connectHost(base, host));
      const ctlWs = track(await connectController(base, ctl));

      const caps = capsWith({
        backend: {
          requested: 'auto',
          active: 'nonroot',
          root_available: false,
          fallback_reason: 'root_not_granted',
          remote_switch_allowed: true,
        },
      });
      const { session_id } = await openSession({
        controllerWs: ctlWs,
        hostWs,
        hostDeviceId: host.device_id,
        capabilities: caps,
      });

      const since = Date.now();
      const stateAuto = {
        requested: 'auto',
        active: 'nonroot',
        root_available: false,
        fallback_reason: 'root_not_granted',
        remote_switch_allowed: true,
        since,
        capabilities: caps,
      };

      // 1) host reports initial auto→nonroot state; relay forwards to controller
      hostWs.sendJson({ type: 'mode.state', session_id, payload: stateAuto });
      const st1 = await ctlWs.waitJson('mode.state', { timeoutMs: 3000 });
      assert.equal(st1.json.session_id, session_id);
      assert.deepEqual(st1.json.payload, stateAuto);

      // 2) controller asks for state (mode.get forwarded to host)
      ctlWs.sendJson({ type: 'mode.get', id: 'mg-1', session_id, payload: {} });
      const mg = await hostWs.waitJson('mode.get', { timeoutMs: 3000 });
      assert.equal(mg.json.session_id, session_id);
      assert.equal(mg.json.id, 'mg-1');
      hostWs.sendJson({ type: 'mode.state', session_id, payload: stateAuto });
      const st2 = await ctlWs.waitJson('mode.state', { timeoutMs: 3000 });
      assert.deepEqual(st2.json.payload, stateAuto);

      // 3) controller requests nonroot; host acknowledges with mode.state (only confirmation)
      ctlWs.sendJson({ type: 'mode.set', id: 'ms-1', session_id, payload: { mode: 'nonroot' } });
      const ms = await hostWs.waitJson('mode.set', { timeoutMs: 3000 });
      assert.equal(ms.json.session_id, session_id);
      assert.equal(ms.json.id, 'ms-1');
      assert.deepEqual(ms.json.payload, { mode: 'nonroot' });

      const stateNonroot = {
        ...stateAuto,
        requested: 'nonroot',
        active: 'nonroot',
        fallback_reason: null,
        since: Date.now(),
      };
      hostWs.sendJson({ type: 'mode.state', session_id, payload: stateNonroot });
      const st3 = await ctlWs.waitJson('mode.state', { timeoutMs: 3000 });
      assert.equal(st3.json.payload.requested, 'nonroot');
      assert.equal(st3.json.payload.active, 'nonroot');

      // 4) backend lost: host sends mode.state{active:"none"} then session.close{backend_lost}
      const stateNone = {
        ...stateAuto,
        requested: 'nonroot',
        active: 'none',
        fallback_reason: 'nonroot_permission_missing',
        since: Date.now(),
      };
      hostWs.sendJson({ type: 'mode.state', session_id, payload: stateNone });
      hostWs.sendJson({ type: 'session.close', id: 'hc-1', session_id, payload: { reason: 'backend_lost' } });

      const st4 = await ctlWs.waitJson('mode.state', { timeoutMs: 3000 });
      assert.equal(st4.json.payload.active, 'none');
      const closedC = await ctlWs.waitJson('session.closed', { timeoutMs: 3000 });
      assert.equal(closedC.json.session_id, session_id);
      assert.equal(closedC.json.payload.reason, 'backend_lost');
      const closedH = await hostWs.waitJson('session.closed', { timeoutMs: 3000 });
      assert.equal(closedH.json.payload.reason, 'backend_lost');

      // session is dead afterwards
      ctlWs.sendJson({ type: 'input', id: 'after-1', session_id, payload: { action: { kind: 'pointer.click', x: 0.5, y: 0.5 } } });
      const err = await ctlWs.waitJson('error', { timeoutMs: 3000, where: (j) => j.payload?.ref === 'after-1' });
      assert.ok(['SESSION_NOT_FOUND', 'FORBIDDEN'].includes(err.json.payload.code), err.json.payload.code);
    },
  },
];
