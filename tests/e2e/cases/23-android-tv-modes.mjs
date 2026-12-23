// E2E-23 假 Android 手机 / 假 Android TV 多平台 host：平台枚举与越权隔离、root/非 root 模式状态机、
// 仅观看（R9）能力、remote_switch_allowed=false 的 mode.set 拒绝（relay 强制）、root 态帧转发与 backend_lost 清理。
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
import { buildFrame } from '../lib/frames.mjs';

const PHONE_CAPS = capsWith({
  backend: {
    requested: 'auto',
    active: 'nonroot',
    root_available: true,
    fallback_reason: 'root_not_granted',
    remote_switch_allowed: true,
  },
  capture: { backend: 'media_projection', max_fps: 15, max_long_edge: 1280, secure_content_black: true },
  input: {
    pointer: ['click', 'scroll', 'drag'],
    keys: ['DpadUp', 'DpadDown', 'DpadLeft', 'DpadRight', 'DpadCenter', 'Back', 'Home', 'Menu', 'Enter'],
    key_injection: 'accessibility_nodes',
    text: 'accessibility',
  },
});

// TV 仅观看（R9）+ 不允许控制器远程切换后端
const TV_CAPS = capsWith({
  backend: {
    requested: 'auto',
    active: 'nonroot',
    root_available: false,
    fallback_reason: 'root_not_granted',
    remote_switch_allowed: false,
  },
  capture: { backend: 'media_projection', max_fps: 15, max_long_edge: 1280, secure_content_black: true },
  input: { pointer: [], keys: [], key_injection: 'none', text: 'none' },
});

function modeState(over = {}) {
  return {
    requested: 'auto',
    active: 'nonroot',
    root_available: false,
    fallback_reason: 'root_not_granted',
    remote_switch_allowed: true,
    since: 1798000000000,
    capabilities: { ...PHONE_CAPS },
    ...over,
  };
}

function textType(m) {
  if (!m || m.kind !== 'text') return null;
  try {
    return JSON.parse(m.data).type;
  } catch {
    return null;
  }
}

export default [
  {
    id: 'E2E-23',
    name: 'android-phone-tv-modes',
    title: '假 Android 手机 / TV：平台注册、跨平台越权拒绝、root/nonroot 状态机、仅观看能力、remote_switch 拒绝、backend_lost',
    async fn({ api, base, track }) {
      // ---------- 1. 平台枚举 ----------
      // 合法：android_phone / android_tv；非法 host platform 被拒
      const bad = await api.register({ name: 'bad-platform', platform: 'android' });
      assert.equal(bad.status, 400, `host platform 'android' must be rejected: ${bad.status} ${bad.text}`);
      assert.equal(bad.json?.error?.code, 'INVALID_REQUEST');

      const phoneHost = await registerHost(api, { name: 'Pixel 假手机', platform: 'android_phone' });
      const tvHost = await registerHost(api, { name: '客厅 TV', platform: 'android_tv' });
      assert.equal(phoneHost.platform, 'android_phone');
      assert.equal(tvHost.platform, 'android_tv');

      // controller platform 枚举含 ios / android
      const ctlIos = await pairController(api, phoneHost, { name: 'iPhone 控制端', platform: 'ios' });
      const ctlAndroid = await pairController(api, tvHost, { name: 'Android 控制端', platform: 'android' });

      // ---------- 2. 配对列表按平台暴露 ----------
      const lp = await api.controllerPairings(ctlIos.token);
      assert.equal(lp.status, 200);
      const ph = lp.json.hosts.find((h) => h.device_id === phoneHost.device_id);
      assert.ok(ph, 'ios controller sees paired android_phone host');
      assert.equal(ph.platform, 'android_phone');
      assert.equal(ph.name, 'Pixel 假手机');

      const lt = await api.controllerPairings(ctlAndroid.token);
      const th = lt.json.hosts.find((h) => h.device_id === tvHost.device_id);
      assert.ok(th, 'android controller sees paired android_tv host');
      assert.equal(th.platform, 'android_tv');

      const hp = await api.hostPairings(phoneHost.token);
      assert.equal(hp.json.controllers.find((c) => c.controller_id === ctlIos.controller_id)?.platform, 'ios');
      const ht = await api.hostPairings(tvHost.token);
      assert.equal(ht.json.controllers.find((c) => c.controller_id === ctlAndroid.controller_id)?.platform, 'android');

      // ---------- 3. 连接 ----------
      const phoneWs = track(await connectHost(base, phoneHost));
      const tvWs = track(await connectHost(base, tvHost));
      const iosWs = track(await connectController(base, ctlIos));
      const andWs = track(await connectController(base, ctlAndroid));

      // ---------- 4. 跨平台越权：未配对的 controller 不能向另一平台 host 发起会话 ----------
      iosWs.sendJson({ type: 'session.request', id: 'x-phone-to-tv', payload: { host_device_id: tvHost.device_id } });
      const e1 = await iosWs.waitJson('error', { timeoutMs: 3000 });
      assert.equal(e1.json.payload.code, 'FORBIDDEN');
      assert.equal(e1.json.payload.ref, 'x-phone-to-tv');

      andWs.sendJson({ type: 'session.request', id: 'x-tv-to-phone', payload: { host_device_id: phoneHost.device_id } });
      const e2 = await andWs.waitJson('error', { timeoutMs: 3000 });
      assert.equal(e2.json.payload.code, 'FORBIDDEN');
      assert.equal(e2.json.payload.ref, 'x-tv-to-phone');

      // 两个 host 都不应收到 invite
      await assert.rejects(
        phoneWs.waitFor((m) => textType(m) === 'session.invite', { timeoutMs: 250, label: 'no invite on phone host' }),
        /timeout|no invite/,
      );
      await assert.rejects(
        tvWs.waitFor((m) => textType(m) === 'session.invite', { timeoutMs: 250, label: 'no invite on tv host' }),
        /timeout|no invite/,
      );

      // ---------- 5. Android 手机会话：root ↔ nonroot 状态机 ----------
      const phoneSess = await openSession({
        controllerWs: iosWs,
        hostWs: phoneWs,
        hostDeviceId: phoneHost.device_id,
        capabilities: PHONE_CAPS,
        reqId: 'c-phone-1',
      });
      assert.equal(phoneSess.openedC.payload.host.platform, 'android_phone');
      assert.equal(phoneSess.openedC.payload.controller.platform, 'ios');
      assert.deepEqual(phoneSess.openedC.payload.capabilities.input.pointer, ['click', 'scroll', 'drag']);
      assert.equal(phoneSess.invite.payload.controller.platform, 'ios');

      const ps = phoneSess.session_id;

      // host 主动推送初始 mode.state（nonroot，root 可用但未授权）
      const st0 = modeState({ since: 1798000000001 });
      phoneWs.sendJson({ type: 'mode.state', session_id: ps, payload: st0 });
      const got0 = await iosWs.waitJson('mode.state', { timeoutMs: 3000 });
      assert.equal(got0.json.session_id, ps);
      assert.deepEqual(got0.json.payload, st0);

      // controller mode.set root → host 收到转发 → host 确认 mode.state(active=root)
      iosWs.sendJson({ type: 'mode.set', id: 'ms-root', session_id: ps, payload: { mode: 'root' } });
      const msRoot = await phoneWs.waitJson('mode.set', { timeoutMs: 3000 });
      assert.equal(msRoot.json.session_id, ps);
      assert.equal(msRoot.json.id, 'ms-root');
      assert.deepEqual(msRoot.json.payload, { mode: 'root' });

      const rootCaps = capsWith({
        backend: { requested: 'root', active: 'root', root_available: true, fallback_reason: null, remote_switch_allowed: true },
      });
      const stRoot = modeState({ requested: 'root', active: 'root', root_available: true, fallback_reason: null, since: 1798000000002, capabilities: rootCaps });
      phoneWs.sendJson({ type: 'mode.state', session_id: ps, payload: stRoot });
      const gotRoot = await iosWs.waitJson('mode.state', { timeoutMs: 3000 });
      assert.equal(gotRoot.json.session_id, ps);
      assert.equal(gotRoot.json.payload.active, 'root');
      assert.equal(gotRoot.json.payload.fallback_reason, null);
      assert.deepEqual(gotRoot.json.payload.capabilities, rootCaps);

      // root 态：帧转发与输入注入均可用
      const f1 = buildFrame({ seq: 1, ts: 1798000000100, width: 1280, height: 720, jpeg: Buffer.concat([Buffer.from([0xff, 0xd8]), Buffer.alloc(20, 0x11), Buffer.from([0xff, 0xd9])]) });
      phoneWs.sendBinary(f1);
      const b1 = await iosWs.waitFor((m) => m.kind === 'binary', { timeoutMs: 3000, label: 'root frame #1' });
      assert.ok(b1.data.equals(f1), 'root-mode frame forwarded byte-exact');

      const clickAction = { kind: 'pointer.click', x: 0.5, y: 0.5, button: 'left', count: 1 };
      iosWs.sendJson({ type: 'input', id: 'in-root-1', session_id: ps, payload: { action: clickAction } });
      const inRoot = await phoneWs.waitJson('input', { timeoutMs: 3000 });
      assert.equal(inRoot.json.session_id, ps);
      assert.deepEqual(inRoot.json.payload.action, clickAction);

      // mode.get → host 回 mode.state
      iosWs.sendJson({ type: 'mode.get', id: 'mg-1', session_id: ps, payload: {} });
      const mg = await phoneWs.waitJson('mode.get', { timeoutMs: 3000 });
      assert.equal(mg.json.id, 'mg-1');
      phoneWs.sendJson({ type: 'mode.state', session_id: ps, payload: stRoot });
      const gotMg = await iosWs.waitJson('mode.state', { timeoutMs: 3000 });
      assert.equal(gotMg.json.payload.active, 'root');

      // mode.set 限速 1/2s：等待后 controller 请求 auto → host 回退 nonroot（root 不可用）
      await sleep(2150);
      iosWs.sendJson({ type: 'mode.set', id: 'ms-auto', session_id: ps, payload: { mode: 'auto' } });
      const msAuto = await phoneWs.waitJson('mode.set', { timeoutMs: 3000 });
      assert.equal(msAuto.json.id, 'ms-auto');
      assert.equal(msAuto.json.payload.mode, 'auto');

      const stFallback = modeState({
        requested: 'auto',
        active: 'nonroot',
        root_available: false,
        fallback_reason: 'root_not_granted',
        since: 1798000000003,
      });
      phoneWs.sendJson({ type: 'mode.state', session_id: ps, payload: stFallback });
      const gotFallback = await iosWs.waitJson('mode.state', { timeoutMs: 3000 });
      assert.equal(gotFallback.json.payload.requested, 'auto');
      assert.equal(gotFallback.json.payload.active, 'nonroot');
      assert.equal(gotFallback.json.payload.fallback_reason, 'root_not_granted');

      // nonroot 态仍转发帧
      const f2 = buildFrame({ seq: 2, ts: 1798000000200, width: 960, height: 540 });
      phoneWs.sendBinary(f2);
      const b2 = await iosWs.waitFor((m) => m.kind === 'binary', { timeoutMs: 3000, label: 'nonroot frame #2' });
      assert.ok(b2.data.equals(f2), 'nonroot-mode frame forwarded byte-exact');

      // backend_lost：host 先 mode.state(active=none) 再 session.close
      const stLost = modeState({
        requested: 'auto',
        active: 'none',
        root_available: false,
        fallback_reason: 'nonroot_permission_missing',
        since: 1798000000004,
      });
      phoneWs.sendJson({ type: 'mode.state', session_id: ps, payload: stLost });
      const gotLost = await iosWs.waitJson('mode.state', { timeoutMs: 3000 });
      assert.equal(gotLost.json.payload.active, 'none');
      assert.equal(gotLost.json.payload.fallback_reason, 'nonroot_permission_missing');

      phoneWs.sendJson({ type: 'session.close', id: 'hc-lost', session_id: ps, payload: { reason: 'backend_lost' } });
      const closedC = await iosWs.waitJson('session.closed', { timeoutMs: 3000 });
      const closedH = await phoneWs.waitJson('session.closed', { timeoutMs: 3000 });
      assert.equal(closedC.json.session_id, ps);
      assert.equal(closedC.json.payload.reason, 'backend_lost');
      assert.equal(closedH.json.session_id, ps);
      assert.equal(closedH.json.payload.reason, 'backend_lost');

      // 清理后 controller input → SESSION_NOT_FOUND（带 ref）
      iosWs.sendJson({ type: 'input', id: 'after-lost', session_id: ps, payload: { action: clickAction } });
      const eAfter = await iosWs.waitJson('error', { timeoutMs: 3000 });
      assert.equal(eAfter.json.payload.code, 'SESSION_NOT_FOUND');
      assert.equal(eAfter.json.payload.ref, 'after-lost');

      // ---------- 6. Android TV 会话：仅观看 + remote_switch_allowed=false ----------
      const tvSess = await openSession({
        controllerWs: andWs,
        hostWs: tvWs,
        hostDeviceId: tvHost.device_id,
        capabilities: TV_CAPS,
        reqId: 'c-tv-1',
      });
      const ts = tvSess.session_id;
      assert.equal(tvSess.openedC.payload.host.platform, 'android_tv');
      assert.equal(tvSess.openedC.payload.controller.platform, 'android');
      assert.deepEqual(tvSess.openedC.payload.capabilities.input.pointer, []);
      assert.deepEqual(tvSess.openedC.payload.capabilities.input.keys, []);
      assert.equal(tvSess.openedC.payload.capabilities.input.key_injection, 'none');
      assert.equal(tvSess.openedC.payload.capabilities.input.text, 'none');
      assert.equal(tvSess.invite.payload.controller.platform, 'android');

      // TV 初始 mode.state（仅观看、remote_switch_allowed=false）
      const tvSt0 = modeState({
        requested: 'auto',
        active: 'nonroot',
        root_available: false,
        fallback_reason: 'root_not_granted',
        remote_switch_allowed: false,
        since: 1798000000010,
        capabilities: { ...TV_CAPS },
      });
      tvWs.sendJson({ type: 'mode.state', session_id: ts, payload: tvSt0 });
      const tvGot0 = await andWs.waitJson('mode.state', { timeoutMs: 3000 });
      assert.equal(tvGot0.json.session_id, ts);
      assert.equal(tvGot0.json.payload.remote_switch_allowed, false);
      assert.deepEqual(tvGot0.json.payload.capabilities.input.pointer, []);

      // controller mode.set root → relay 拒绝 FORBIDDEN（附带 mode_state，且不转发给 host）
      andWs.sendJson({ type: 'mode.set', id: 'tv-root', session_id: ts, payload: { mode: 'root' } });
      const tvForbid = await andWs.waitJson('error', { timeoutMs: 3000 });
      assert.equal(tvForbid.json.payload.code, 'FORBIDDEN');
      assert.equal(tvForbid.json.payload.ref, 'tv-root');
      assert.equal(tvForbid.json.payload.retryable, false);
      assert.equal(tvForbid.json.payload.mode_state?.remote_switch_allowed, false, 'error carries current mode_state');

      await assert.rejects(
        tvWs.waitFor((m) => textType(m) === 'mode.set', { timeoutMs: 300, label: 'no mode.set forwarded to TV host' }),
        /timeout|no mode\.set/,
      );

      // TV 帧转发仍可用（仅观看）
      const tvFrame = buildFrame({ seq: 1, ts: 1798000000300, width: 960, height: 540, jpeg: Buffer.concat([Buffer.from([0xff, 0xd8]), Buffer.alloc(16, 0x22), Buffer.from([0xff, 0xd9])]) });
      tvWs.sendBinary(tvFrame);
      const tvBin = await andWs.waitFor((m) => m.kind === 'binary', { timeoutMs: 3000, label: 'tv frame #1' });
      assert.ok(tvBin.data.equals(tvFrame), 'TV frame forwarded byte-exact');

      // TV backend_lost → session.closed 清理
      const tvLost = modeState({
        requested: 'auto',
        active: 'none',
        root_available: false,
        fallback_reason: 'nonroot_permission_missing',
        remote_switch_allowed: false,
        since: 1798000000011,
        capabilities: { ...TV_CAPS },
      });
      tvWs.sendJson({ type: 'mode.state', session_id: ts, payload: tvLost });
      const tvGotLost = await andWs.waitJson('mode.state', { timeoutMs: 3000 });
      assert.equal(tvGotLost.json.payload.active, 'none');

      tvWs.sendJson({ type: 'session.close', id: 'tv-close', session_id: ts, payload: { reason: 'backend_lost' } });
      const tvClosedC = await andWs.waitJson('session.closed', { timeoutMs: 3000 });
      const tvClosedH = await tvWs.waitJson('session.closed', { timeoutMs: 3000 });
      assert.equal(tvClosedC.json.session_id, ts);
      assert.equal(tvClosedC.json.payload.reason, 'backend_lost');
      assert.equal(tvClosedH.json.payload.reason, 'backend_lost');

      // 清理后 controller input → SESSION_NOT_FOUND
      andWs.sendJson({
        type: 'input',
        id: 'tv-after',
        session_id: ts,
        payload: { action: { kind: 'key', code: 'DpadDown', action: 'press', modifiers: [] } },
      });
      const tvErr = await andWs.waitJson('error', { timeoutMs: 3000 });
      assert.equal(tvErr.json.payload.code, 'SESSION_NOT_FOUND');
      assert.equal(tvErr.json.payload.ref, 'tv-after');

      // ---------- 7. 同一 host 可重开（断线清理后无残留会话） ----------
      const reopen = await openSession({
        controllerWs: andWs,
        hostWs: tvWs,
        hostDeviceId: tvHost.device_id,
        capabilities: TV_CAPS,
        reqId: 'c-tv-2',
      });
      assert.notEqual(reopen.session_id, ts, 'reopened session gets a fresh session_id');
      andWs.sendJson({ type: 'session.close', id: 'c-close', session_id: reopen.session_id, payload: { reason: 'user_closed' } });
      const reClosedC = await andWs.waitJson('session.closed', { timeoutMs: 3000 });
      const reClosedH = await tvWs.waitJson('session.closed', { timeoutMs: 3000 });
      assert.equal(reClosedC.json.payload.reason, 'user_closed');
      assert.equal(reClosedH.json.payload.reason, 'user_closed');
    },
  },
];
