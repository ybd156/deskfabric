// Unit tests for clients/web/src/state.js, stats.js, reconnect.js, api.js, ws.js.
import test from 'node:test';
import assert from 'node:assert/strict';
import * as S from '../src/state.js';
import { createStats } from '../src/stats.js';
import { backoffDelay, createReconnect, BACKOFF_DEFAULTS } from '../src/reconnect.js';
import { createApi, ApiError } from '../src/api.js';
import { createRelayClient } from '../src/ws.js';

const TOKEN = 'rdt_' + 'a'.repeat(43);
const CTL = 'ctl_0123456789abcdef';
const HOST = 'dev_fedcba9876543210';
const SID = 'ses_0123456789abcdef';

const CAPS_FULL = {
  backend: { requested: 'auto', active: 'nonroot', root_available: false, fallback_reason: 'root_not_granted', remote_switch_allowed: true },
  capture: { backend: 'media_projection', max_fps: 15, max_long_edge: 1280, secure_content_black: true },
  input: { pointer: ['click', 'move', 'down', 'up', 'scroll', 'drag'], keys: ['Enter', 'Backspace', 'Tab'], key_injection: 'accessibility_nodes', text: 'accessibility' },
};
const CAPS_TV = {
  backend: { requested: 'root', active: 'root', root_available: true, fallback_reason: null, remote_switch_allowed: false },
  input: { pointer: [], keys: ['DpadUp', 'DpadDown', 'DpadLeft', 'DpadRight', 'DpadCenter', 'Back', 'Home', 'Menu'], key_injection: 'uinput', text: 'none' },
};
const STREAM = { preset: 'balanced', fps: 12, long_edge: 960, quality: 65, actual_fps: 11.5, frame_seq: 0, dropped: 0, adaptive: 'none' };

test('state: pairing → hosts after config/pairing, logout resets identity but keeps relayBase', () => {
  let s = S.initialState();
  assert.equal(s.phase, 'pairing');
  assert.equal(s.link, 'closed');

  s = S.reducer(s, { type: 'config.loaded', token: '', controllerId: null, platform: 'ios', controllerName: '', relayBase: 'https://r.example' });
  assert.equal(s.phase, 'pairing');
  assert.equal(s.relayBase, 'https://r.example');
  assert.equal(s.platform, 'ios');

  s = S.reducer(s, { type: 'pairing.ok', controllerId: CTL, token: TOKEN, platform: 'ios', controllerName: '我的 iPhone' });
  assert.equal(s.phase, 'hosts');
  assert.equal(s.token, TOKEN);
  assert.equal(s.controllerId, CTL);
  assert.equal(s.controllerName, '我的 iPhone');

  s = S.reducer(s, { type: 'logout' });
  assert.equal(s.token, null);
  assert.equal(s.phase, 'pairing');
  assert.equal(s.relayBase, 'https://r.example', 'relay base survives logout');
});

test('state: ws lifecycle and link labels', () => {
  let s = S.initialState({ token: TOKEN, controllerId: CTL, phase: 'hosts' });
  assert.equal(S.selectLinkLabel(s), '中继未连接');
  s = S.reducer(s, { type: 'ws.connecting' });
  assert.equal(s.link, 'connecting');
  assert.equal(S.selectLinkLabel(s), '连接中继中…');
  s = S.reducer(s, { type: 'ws.open' });
  assert.equal(s.link, 'authenticating');
  assert.equal(S.selectLinkLabel(s), '验证身份中…');
  s = S.reducer(s, { type: 'ws.hello.ok', limits: { max_frame_bytes: 524288 } });
  assert.equal(s.link, 'ready');
  assert.equal(S.selectLinkLabel(s), '已连接中继');
  assert.deepEqual(s.limits, { max_frame_bytes: 524288 });
  // reconnect attempt shown
  s = S.reducer(s, { type: 'reconnect.scheduled' });
  assert.equal(s.reconnectAttempt, 1);
  assert.equal(s.reconnectScheduled, true);
  s = S.reducer(s, { type: 'ws.connecting' });
  assert.equal(S.selectLinkLabel(s), '重连中（第 1 次）…');
  s = S.reducer(s, { type: 'ws.hello.ok' });
  assert.equal(s.reconnectAttempt, 0, 'attempt counter resets only after hello.ok');
  assert.equal(S.selectLinkLabel(s), '已连接中继');
  // unpaired label
  assert.equal(S.selectLinkLabel(S.initialState()), '未配对');
});

test('state: session.request → requesting → session.opened → streaming', () => {
  let s = S.initialState({ token: TOKEN, controllerId: CTL, link: 'ready', phase: 'hosts' });
  s = S.reducer(s, { type: 'session.request', hostDeviceId: HOST, hostName: '客厅 TV', hostPlatform: 'android_tv', preset: 'high' });
  assert.equal(s.phase, 'requesting');
  assert.deepEqual(s.desired, { hostDeviceId: HOST, hostName: '客厅 TV', hostPlatform: 'android_tv', preset: 'high' });
  assert.equal(S.selectStageMessage(s).kind, 'info');
  assert.match(S.selectStageMessage(s).text, /客厅 TV/);

  s = S.reducer(s, { type: 'session.opened', sessionId: SID, host: { device_id: HOST, name: '客厅 TV', platform: 'android_tv' }, controller: { id: CTL, name: '我的 iPhone' }, capabilities: CAPS_FULL, stream: STREAM });
  assert.equal(s.phase, 'streaming');
  assert.equal(s.sessionId, SID);
  assert.equal(s.caps, CAPS_FULL);
  assert.deepEqual(s.stream, STREAM);
  // mode derived from capabilities.backend
  assert.equal(s.mode.requested, 'auto');
  assert.equal(s.mode.active, 'nonroot');
  assert.equal(s.mode.root_available, false);
  assert.equal(s.mode.fallback_reason, 'root_not_granted');
  assert.equal(s.mode.remote_switch_allowed, true);
  assert.equal(S.selectWatchOnly(s), false);
  assert.equal(S.selectInputPlan(s).canClick, true);
});

test('state: session.closed / request.failed carry human text and return to hosts', () => {
  let s = S.initialState({ token: TOKEN, controllerId: CTL, phase: 'requesting', desired: { hostDeviceId: HOST, preset: 'balanced' } });
  s = S.reducer(s, { type: 'session.closed', reason: 'rejected', detail: 'busy' });
  assert.equal(s.phase, 'hosts');
  assert.equal(s.lastClosed.reason, 'rejected');
  assert.match(s.lastClosed.text, /忙/);
  assert.equal(s.desired, null);

  s = S.reducer(s, { type: 'session.request', hostDeviceId: HOST });
  s = S.reducer(s, { type: 'request.failed', code: 'HOST_OFFLINE', text: '主机不在线，请确认主机端已打开并联网' });
  assert.equal(s.phase, 'hosts');
  assert.equal(s.lastClosed.reason, 'HOST_OFFLINE');
  assert.match(s.lastClosed.text, /主机不在线/);

  // cancel while requesting → clean hosts, no lastClosed
  s = S.reducer(s, { type: 'session.request', hostDeviceId: HOST });
  s = S.reducer(s, { type: 'session.cancel' });
  assert.equal(s.phase, 'hosts');
  assert.equal(s.lastClosed, null);
  assert.equal(s.sessionId, null);
});

test('state: ws.closed during session → reconnecting (retry) or closed (non-retry); clearToken wipes identity', () => {
  let s = S.initialState({ token: TOKEN, controllerId: CTL, phase: 'streaming', link: 'ready', sessionId: SID, desired: { hostDeviceId: HOST, preset: 'balanced' } });
  s = S.reducer(s, { type: 'ws.closed', code: 1006, name: 'ABNORMAL', text: '网络中断', retry: true, clearToken: false });
  assert.equal(s.phase, 'reconnecting');
  assert.equal(s.link, 'closed');
  assert.equal(s.sessionId, SID, 'session id kept while reconnecting for UI context');
  // hello.ok while reconnecting with desired → requesting again
  s = S.reducer(s, { type: 'ws.hello.ok' });
  assert.equal(s.phase, 'requesting');
  // now a non-retry close
  s = S.reducer(s, { type: 'ws.closed', code: 4011, name: 'DEVICE_REPLACED', text: '本控制端已在其他窗口/设备登录', retry: false, clearToken: false });
  assert.equal(s.phase, 'hosts');
  assert.equal(s.sessionId, null);
  assert.match(s.notice.text, /其他窗口/);

  // auth failure clears token and drops to pairing
  let s2 = S.initialState({ token: TOKEN, controllerId: CTL, phase: 'hosts', link: 'ready' });
  s2 = S.reducer(s2, { type: 'ws.closed', code: 4002, name: 'AUTH_FAILED', text: '凭据无效或已失效，请重新配对', retry: false, clearToken: true });
  assert.equal(s2.phase, 'pairing');
  assert.equal(s2.token, null);
  assert.equal(s2.controllerId, null);
  assert.equal(s2.authLost, true);
  assert.equal(s2.notice.kind, 'error');
});

test('state: hello.ok while reconnecting without desired → hosts; plain hosts close keeps hosts', () => {
  let s = S.initialState({ token: TOKEN, controllerId: CTL, phase: 'hosts', link: 'ready' });
  s = S.reducer(s, { type: 'ws.closed', code: 1006, name: 'ABNORMAL', text: '网络中断', retry: true });
  assert.equal(s.phase, 'hosts');
  assert.equal(S.selectLinkLabel(s), '中继未连接');
  s = S.reducer(s, { type: 'ws.connecting' });
  assert.equal(s.link, 'connecting');
});

test('state: suspend (pagehide) keeps desired session and re-requests after resume; non-session suspend keeps link closed', () => {
  let s = S.initialState({ token: TOKEN, controllerId: CTL, phase: 'streaming', sessionId: SID, desired: { hostDeviceId: HOST, preset: 'balanced' }, link: 'ready' });
  s = S.reducer(s, { type: 'suspend' });
  assert.equal(s.phase, 'reconnecting');
  assert.equal(s.link, 'closed');
  assert.equal(s.sessionId, null);
  assert.deepEqual(s.desired, { hostDeviceId: HOST, preset: 'balanced' });
  s = S.reducer(s, { type: 'ws.hello.ok' });
  assert.equal(s.phase, 'requesting');

  let h = S.initialState({ token: TOKEN, controllerId: CTL, phase: 'hosts', link: 'ready' });
  assert.equal(S.reducer(h, { type: 'suspend' }).phase, 'hosts');
  assert.equal(S.reducer(h, { type: 'suspend' }).link, 'closed');
});

test('state: mode.request → mode.state clears pending, updates caps from payload, unknown event identity', () => {
  let s = S.initialState({ token: TOKEN, controllerId: CTL, phase: 'streaming', sessionId: SID, caps: CAPS_FULL, mode: { requested: 'auto', active: 'nonroot', root_available: false, fallback_reason: 'root_not_granted', remote_switch_allowed: true } });
  s = S.reducer(s, { type: 'mode.request', mode: 'root' });
  assert.equal(s.pendingMode, 'root');
  assert.equal(S.selectModeControl(s).pending, 'root');
  const nextMode = { requested: 'root', active: 'root', root_available: true, fallback_reason: null, remote_switch_allowed: true, since: 123, capabilities: { ...CAPS_FULL, backend: { requested: 'root', active: 'root', root_available: true, fallback_reason: null, remote_switch_allowed: true } } };
  s = S.reducer(s, { type: 'mode.state', payload: nextMode });
  assert.equal(s.pendingMode, null);
  assert.equal(s.mode.active, 'root');
  assert.equal(s.mode.root_available, true);
  assert.equal(s.caps.backend.active, 'root', 'caps refreshed from mode.state.capabilities');
  assert.equal(S.selectModeControl(s).enabled, true);

  // remote switching disabled → visible but disabled
  let t = S.initialState({ token: TOKEN, phase: 'streaming', caps: CAPS_TV });
  t = S.reducer(t, { type: 'session.opened', sessionId: SID, capabilities: CAPS_TV, stream: STREAM });
  const mc = S.selectModeControl(t);
  assert.equal(mc.visible, true);
  assert.equal(mc.enabled, false);
  assert.equal(mc.remoteSwitchAllowed, false);
  assert.equal(mc.active, 'root');
  // mode control hidden outside a session
  assert.equal(S.selectModeControl(S.initialState()).visible, false);

  assert.equal(S.reducer(s, { type: 'no.such.event' }), s, 'unknown event returns same object');
  assert.equal(S.reducer(s, null), s);
  assert.equal(S.reducer(s, { type: 'mode.state', payload: null }), s);
});

test('state: stream.state merges into stream; notices set/clear', () => {
  let s = S.initialState({ phase: 'streaming', stream: { ...STREAM } });
  s = S.reducer(s, { type: 'stream.state', payload: { actual_fps: 9.5, dropped: 3 } });
  assert.equal(s.stream.actual_fps, 9.5);
  assert.equal(s.stream.dropped, 3);
  assert.equal(s.stream.preset, 'balanced', 'existing fields preserved');
  s = S.reducer(s, { type: 'notice', kind: 'error', text: 'boom' });
  assert.deepEqual(s.notice, { kind: 'error', text: 'boom' });
  s = S.reducer(s, { type: 'notice', kind: 'weird', text: 42 });
  assert.deepEqual(s.notice, { kind: 'info', text: '42' });
  s = S.reducer(s, { type: 'notice.clear' });
  assert.equal(s.notice, null);
  assert.equal(S.reducer(s, { type: 'notice.clear' }), s);
});

test('state: stream.state accepts v1.5 bitrate fields and coerces numeric strings', () => {
  let s = S.initialState({ phase: 'streaming', stream: { ...STREAM, max_bitrate_kbps: 12000 } });
  s = S.reducer(s, { type: 'stream.state', payload: { fps: '120', actual_fps: '118.4', actual_kbps: '23500', max_bitrate_kbps: 25000, quality: 75, long_edge: 1280 } });
  assert.equal(s.stream.fps, 120);
  assert.equal(s.stream.actual_fps, 118.4);
  assert.equal(s.stream.actual_kbps, 23500);
  assert.equal(s.stream.max_bitrate_kbps, 25000);
  assert.equal(s.stream.quality, 75);
  assert.equal(s.stream.long_edge, 1280);
  assert.equal(s.stream.preset, 'balanced', 'existing fields preserved');
  assert.equal(s.stream.adaptive, 'none');
  // max_bitrate_kbps 0 means unlimited and must stay 0
  s = S.reducer(s, { type: 'stream.state', payload: { max_bitrate_kbps: 0 } });
  assert.equal(s.stream.max_bitrate_kbps, 0);
  // non-object payloads are ignored
  assert.equal(S.reducer(s, { type: 'stream.state', payload: null }), s);
  assert.equal(S.reducer(s, { type: 'stream.state', payload: [] }), s);
});

test('state: session.opened keeps stream v1.5 fields; selectors derive spec and HUD meters', () => {
  const stream = { ...STREAM, fps: 60, long_edge: 960, quality: 60, max_bitrate_kbps: 12000, actual_kbps: 8400 };
  let s = S.initialState({ phase: 'requesting', desired: { hostDeviceId: HOST, hostName: 'x', hostPlatform: 'windows', preset: 'balanced' } });
  s = S.reducer(s, { type: 'session.opened', sessionId: SID, host: { device_id: HOST, name: 'PC', platform: 'windows' }, controller: null, capabilities: CAPS_FULL, stream });
  assert.equal(s.stream.max_bitrate_kbps, 12000);
  assert.equal(s.stream.actual_kbps, 8400);
  assert.deepEqual(S.selectStreamSpec(s), { preset: 'balanced', fps: 60, long_edge: 960, quality: 60, max_bitrate_kbps: 12000 });
  const m = S.selectStreamMeters(s);
  assert.equal(m.actualFps, 11.5);
  assert.equal(m.actualKbps, 8400);
  assert.equal(m.quality, 60);
  assert.equal(m.maxBitrateKbps, 12000);
  assert.equal(m.fps, 60);
  // without a reported stream the spec falls back to the desired preset
  const t = S.initialState({ phase: 'streaming', desired: { hostDeviceId: HOST, hostName: 'x', hostPlatform: 'windows', preset: 'high' } });
  assert.deepEqual(S.selectStreamSpec(t), { preset: 'high', fps: 60, long_edge: 1280, quality: 70, max_bitrate_kbps: 25000 });
  assert.equal(S.selectStreamMeters(t).actualKbps, null);
  assert.equal(S.selectStreamSpec(S.initialState()).preset, 'balanced');
});

test('state: watch-only host (no pointer/keys/text) — TV caps with only dpad is NOT watch-only; empty caps is', () => {
  let s = S.initialState({ phase: 'streaming' });
  s = S.reducer(s, { type: 'session.opened', sessionId: SID, capabilities: CAPS_TV, stream: STREAM });
  assert.equal(S.selectWatchOnly(s), false);
  assert.equal(S.selectInputPlan(s).canKeys, true);
  const empty = S.reducer(s, { type: 'session.opened', sessionId: SID, capabilities: { input: {} }, stream: STREAM });
  assert.equal(S.selectWatchOnly(empty), true);
  assert.equal(S.selectStageMessage(empty), null, 'watch-only uses the banner, not the stage overlay');
  // watch-only is only true while streaming
  assert.equal(S.selectWatchOnly(S.initialState()), false);
});

test('state: hosts.loaded stores the list; selectStageMessage covers pairing/requesting/reconnecting/streaming', () => {
  let s = S.initialState({ token: TOKEN, phase: 'hosts' });
  s = S.reducer(s, { type: 'hosts.loaded', hosts: [{ device_id: HOST, name: 'PC', platform: 'windows', online: true }] });
  assert.equal(s.hostsLoaded, true);
  assert.equal(s.hosts.length, 1);
  assert.equal(S.reducer(s, { type: 'hosts.loaded', hosts: 'nope' }).hosts.length, 0);

  assert.equal(S.selectStageMessage(S.initialState()), null);
  const streaming = S.reducer(s, { type: 'session.opened', sessionId: SID, capabilities: CAPS_FULL, stream: STREAM });
  assert.equal(S.selectStageMessage(streaming), null);
  const reconnecting = S.reducer(streaming, { type: 'ws.closed', code: 1006, retry: true });
  assert.match(S.selectStageMessage(reconnecting).text, /重连/);
  assert.equal(S.selectStageMessage(S.initialState({ token: TOKEN, phase: 'hosts', lastClosed: { reason: 'user_closed', text: '会话已结束' } })), null);
});

test('state: streaming with host screen unavailable shows a warn stage message', () => {
  let s = S.initialState({ token: TOKEN, phase: 'hosts' });
  s = S.reducer(s, { type: 'session.opened', sessionId: SID, capabilities: CAPS_FULL, stream: { ...STREAM, screen_available: true } });
  assert.equal(S.selectStageMessage(s), null);
  s = S.reducer(s, { type: 'stream.state', payload: { screen_available: false } });
  const msg = S.selectStageMessage(s);
  assert.equal(msg.kind, 'warn');
  assert.match(msg.text, /主机屏幕暂不可用/);
  s = S.reducer(s, { type: 'stream.state', payload: { screen_available: true } });
  assert.equal(S.selectStageMessage(s), null);
});

test('stats: frames, gap accounting, duplicates, invalid, decode avg, rtt, kbps', () => {
  const st = createStats();
  assert.equal(st.onFrame(1, 20000, 1000), 0);
  assert.equal(st.onFrame(2, 10000, 1100), 0);
  assert.equal(st.onFrame(5, 12000, 1200), 2); // 3,4 dropped
  assert.equal(st.onFrame(5, 12000, 1250), 0); // duplicate
  assert.equal(st.onFrame(4, 12000, 1260), 0); // stale reorder → duplicate
  st.onFrameSize(960, 540);
  st.onDecode(12);
  st.onDecode(8.5);
  st.onDecode(-1);
  st.onInvalid();
  st.onInvalid();
  st.onRtt(42.34);
  const snap = st.snapshot(1300);
  assert.equal(snap.frames, 5);
  assert.equal(snap.dropped, 2);
  assert.equal(snap.duplicates, 2);
  assert.equal(snap.invalid, 2);
  assert.equal(snap.lastSeq, 5);
  assert.equal(snap.width, 960);
  assert.equal(snap.height, 540);
  assert.equal(snap.bytes, 66000);
  assert.equal(snap.lastBytes, 12000);
  assert.equal(snap.rttMs, 42.3);
  assert.equal(snap.decodeSamples, 2);
  assert.equal(snap.decodeAvgMs, 10.3);
  assert.equal(snap.decodeLastMs, 8.5);
  assert.ok(snap.fps > 0, 'fps computed over 1s window');
  assert.ok(snap.kbps > 0, 'kbps computed from bytes over span');
  st.reset();
  const cleared = st.snapshot(2000);
  assert.equal(cleared.frames, 0);
  assert.equal(cleared.bytes, 0);
  assert.equal(cleared.dropped, 0);
  assert.equal(cleared.fps, 0);
  // first frame seq 4 → 3 dropped; frame with non-integer seq ignored for accounting
  const s2 = createStats();
  assert.equal(s2.onFrame(4, 10, 1), 3);
  assert.equal(s2.onFrame('x', 10, 2), 0);
});

test('stats: video frames from requestVideoFrameCallback get their own fps meter', () => {
  const st = createStats();
  st.onFrame(1, 20000, 1000);
  for (let i = 0; i < 30; i += 1) {
    st.onVideoFrame(2000 + i * 16.7, { width: 960, height: 540 });
  }
  const snap = st.snapshot(2500);
  assert.equal(snap.videoFrames, 30);
  assert.equal(snap.videoWidth, 960);
  assert.equal(snap.videoHeight, 540);
  assert.ok(snap.videoFps > 40 && snap.videoFps <= 60, `video fps ${snap.videoFps}`);
  assert.equal(snap.frames, 1);
  st.reset();
  const cleared = st.snapshot(3000);
  assert.equal(cleared.videoFrames, 0);
  assert.equal(cleared.videoFps, 0);
  assert.equal(cleared.videoWidth, 0);
});

test('reconnect: exponential schedule 0.5/1/2/4/8/10s with ±20% jitter, capped', () => {
  const mid = () => 0.5;
  assert.equal(backoffDelay(0, mid), 500);
  assert.equal(backoffDelay(1, mid), 1000);
  assert.equal(backoffDelay(2, mid), 2000);
  assert.equal(backoffDelay(3, mid), 4000);
  assert.equal(backoffDelay(4, mid), 8000);
  assert.equal(backoffDelay(5, mid), 10000);
  assert.equal(backoffDelay(20, mid), 10000);
  assert.equal(backoffDelay(0, () => 0), 400); // -20%
  assert.equal(backoffDelay(0, () => 1), 600); // +20%
  assert.equal(backoffDelay(5, () => 1), 12000); // cap can stretch +20%
  assert.equal(backoffDelay(-3, mid), 500);
  assert.equal(backoffDelay(NaN, mid), 500);
  assert.equal(BACKOFF_DEFAULTS.baseMs, 500);

  const r = createReconnect({ rand: mid });
  assert.equal(r.attempt, 0);
  assert.equal(r.next(), 500);
  assert.equal(r.next(), 1000);
  assert.equal(r.attempt, 2);
  r.setTimer(123);
  assert.equal(r.scheduled, true);
  assert.equal(r.cancel(), true);
  assert.equal(r.cancel(), false);
  r.reset();
  assert.equal(r.attempt, 0);
  assert.equal(r.scheduled, false);
});

test('api: claim/listHosts/deletePairing shape + error mapping + network error', async () => {
  const calls = [];
  const fetchImpl = async (url, init) => {
    calls.push({ url, init });
    if (url.endsWith('/api/v1/pairing/claim')) {
      return { ok: true, status: 200, async text() { return JSON.stringify({ controller_id: CTL, controller_token: TOKEN, host: { device_id: HOST, name: 'PC', platform: 'windows' }, proto: 1 }); } };
    }
    if (url.endsWith('/api/v1/controller/pairings')) {
      return { ok: true, status: 200, async text() { return JSON.stringify({ hosts: [{ device_id: HOST, name: 'PC', platform: 'windows', paired_at: 5, online: true }, { device_id: 'dev_x' }, { bad: 1 }] }); } };
    }
    if (url.includes('/api/v1/controller/pairings/dev_bad')) {
      return { ok: false, status: 404, async text() { return JSON.stringify({ error: { code: 'NOT_FOUND', message: 'not found' } }); } };
    }
    return { ok: true, status: 204, async text() { return ''; } };
  };
  const api = createApi('http://127.0.0.1:27183', { fetchImpl });
  const claim = await api.claim('012345', { name: '我的 iPhone', platform: 'ios' });
  assert.equal(claim.controller_id, CTL);
  assert.equal(claim.controller_token, TOKEN);
  assert.equal(calls[0].url, 'http://127.0.0.1:27183/api/v1/pairing/claim');
  assert.equal(calls[0].init.method, 'POST');
  assert.equal(calls[0].init.body, JSON.stringify({ code: '012345', controller: { name: '我的 iPhone', platform: 'ios' } }));
  assert.equal(calls[0].init.credentials, 'omit');

  const hosts = await api.listHosts(TOKEN);
  assert.equal(hosts.length, 2);
  assert.deepEqual(hosts[0], { device_id: HOST, name: 'PC', platform: 'windows', paired_at: 5, online: true });
  assert.deepEqual(hosts[1], { device_id: 'dev_x', name: '未命名主机', platform: '', paired_at: 0, online: false });
  assert.equal(calls[1].init.headers.Authorization, `Bearer ${TOKEN}`);

  // error mapping keeps code + status
  const badApi = createApi('http://127.0.0.1:27183', {
    fetchImpl: async () => ({ ok: false, status: 400, async text() { return JSON.stringify({ error: { code: 'PAIR_CODE_INVALID', message: 'bad code', retryable: false } }); } }),
  });
  await assert.rejects(() => badApi.claim('000000', { name: 'x', platform: 'web' }), (e) => {
    assert.ok(e instanceof ApiError);
    assert.equal(e.code, 'PAIR_CODE_INVALID');
    assert.equal(e.status, 400);
    return true;
  });
  // network failure → NETWORK_ERROR, retryable
  const netApi = createApi('http://127.0.0.1:27183', { fetchImpl: async () => { throw new TypeError('fetch failed'); } });
  await assert.rejects(() => netApi.listHosts(TOKEN), (e) => e.code === 'NETWORK_ERROR' && e.retryable === true);
  // malformed claim response → INTERNAL_ERROR
  const weirdApi = createApi('http://127.0.0.1:27183', { fetchImpl: async () => ({ ok: true, status: 200, async text() { return JSON.stringify({ ok: true }); } }) });
  await assert.rejects(() => weirdApi.claim('012345', { name: 'x', platform: 'web' }), (e) => e.code === 'INTERNAL_ERROR');
});

test('ws: hello handshake, ready gating for binary, invalid text, timeout, close reporting', () => {
  const instances = [];
  class FakeWS {
    constructor(url) { this.url = url; this.readyState = 0; this.sent = []; instances.push(this); }
    send(d) { this.sent.push(d); }
    close(code, reason) { this.readyState = 3; this.onclose?.({ code, reason }); }
  }
  const timers = [];
  const seen = { opens: 0, hello: null, msgs: [], bins: [], closes: [] };
  const hello = { type: 'hello', id: 'h-1', payload: { proto: 1, role: 'controller', controller_id: CTL, token: TOKEN, client: { name: 'web', platform: 'web', version: '0.1.0' } } };
  const c = createRelayClient({
    url: 'ws://127.0.0.1:27183/ws',
    hello,
    WebSocketImpl: FakeWS,
    setTimer: (fn, ms) => { timers.push({ fn, ms }); return timers.length; },
    clearTimer: () => {},
    onOpen: () => { seen.opens += 1; },
    onHello: (m) => { seen.hello = m; },
    onMessage: (m) => seen.msgs.push(m),
    onBinary: (u8) => seen.bins.push(u8),
    onClose: (info) => seen.closes.push(info),
  });
  c.start();
  const ws = instances[0];
  assert.equal(ws.url, 'ws://127.0.0.1:27183/ws');
  assert.equal(c.link, 'connecting');
  ws.readyState = 1; // OPEN, as a real WebSocket reports inside onopen
  ws.onopen();
  assert.equal(seen.opens, 1);
  assert.equal(c.link, 'authenticating');
  assert.deepEqual(JSON.parse(ws.sent[0]), hello);
  assert.equal(timers[0].ms, 5000, 'hello timeout uses 5s (PROTOCOL §5.1)');
  assert.equal(c.ready, false);
  // binary before hello.ok is dropped
  ws.onmessage({ data: new ArrayBuffer(8) });
  assert.equal(seen.bins.length, 0);
  ws.onmessage({ data: JSON.stringify({ type: 'hello.ok', id: 'h-1', payload: { proto: 1, role: 'controller', controller_id: CTL, limits: { max_frame_bytes: 524288 } } }) });
  assert.equal(c.ready, true);
  assert.equal(seen.hello?.payload?.limits?.max_frame_bytes, 524288);
  ws.onmessage({ data: JSON.stringify({ type: 'pong', id: 'p1', payload: { echo: 1 } }) });
  assert.equal(seen.msgs.at(-1).type, 'pong');
  ws.onmessage({ data: 'not json' });
  assert.equal(seen.msgs.at(-1).type, '__invalid__');
  ws.onmessage({ data: new Uint8Array([1, 2, 3]).buffer });
  assert.equal(seen.bins.length, 1);
  assert.deepEqual([...seen.bins[0]], [1, 2, 3]);
  // send while open
  assert.equal(c.send({ type: 'ping', id: 'p2', payload: { echo: 2 } }), true);
  assert.equal(JSON.parse(ws.sent.at(-1)).id, 'p2');
  // close
  ws.onclose({ code: 4002, reason: 'AUTH_FAILED' });
  assert.equal(c.link, 'closed');
  assert.deepEqual(seen.closes.at(-1), { code: 4002, reason: 'AUTH_FAILED', local: false });
  assert.equal(c.send({ type: 'x' }), false);

  // hello timeout closes with 4000
  const c2 = createRelayClient({ url: 'ws://x/ws', hello, WebSocketImpl: FakeWS, setTimer: (fn) => { fn(); return 1; }, clearTimer: () => {}, onClose: () => {} });
  c2.start();
  instances.at(-1).onopen(); // hello.ok never arrives → 5s timer fires → close(4000)
  assert.equal(instances.at(-1).readyState, 3, 'hello timeout closes the socket with 4000');
  assert.equal(c2.link, 'closed');
});
