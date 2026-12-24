// Unit tests for clients/web/src/protocol.js — protocol v1 envelopes + helpers.
import test from 'node:test';
import assert from 'node:assert/strict';
import * as P from '../src/protocol.js';

test('normalizeRelayBase: empty → same origin; accepts http(s)/ws(s); rejects junk', () => {
  assert.deepEqual(P.normalizeRelayBase('', 'http://127.0.0.1:27183'), { ok: true, base: 'http://127.0.0.1:27183' });
  assert.deepEqual(P.normalizeRelayBase('  https://relay.example.com/  ', ''), { ok: true, base: 'https://relay.example.com' });
  assert.deepEqual(P.normalizeRelayBase('http://127.0.0.1:27183', ''), { ok: true, base: 'http://127.0.0.1:27183' });
  assert.deepEqual(P.normalizeRelayBase('ws://127.0.0.1:27183', ''), { ok: true, base: 'http://127.0.0.1:27183' });
  assert.deepEqual(P.normalizeRelayBase('wss://relay.example.com/base/', ''), { ok: true, base: 'https://relay.example.com/base' });
  for (const bad of ['ftp://x', 'javascript:alert(1)', 'http://u:p@x', 'http://x/?a=1', 'http://x/#f', 'not a url', '   ']) {
    const r = P.normalizeRelayBase(bad, '');
    assert.equal(r.ok, false, `should reject: ${bad}`);
    assert.equal(typeof r.error, 'string');
  }
  assert.equal(P.normalizeRelayBase('', '').ok, false);
});

test('wsUrlFor: http→ws + /ws, https→wss + /ws, trailing slash tolerated', () => {
  assert.equal(P.wsUrlFor('http://127.0.0.1:27183'), 'ws://127.0.0.1:27183/ws');
  assert.equal(P.wsUrlFor('http://127.0.0.1:27183/'), 'ws://127.0.0.1:27183/ws');
  assert.equal(P.wsUrlFor('https://relay.example.com'), 'wss://relay.example.com/ws');
  assert.equal(P.wsUrlFor('https://relay.example.com/rd'), 'wss://relay.example.com/rd/ws');
  assert.throws(() => P.wsUrlFor('ftp://x'));
});

test('controllerPlatform: bridge/iOS UA → ios, desktop → web', () => {
  assert.equal(P.controllerPlatform('Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X)', false), 'ios');
  assert.equal(P.controllerPlatform('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Mobile/15E148', false), 'ios');
  assert.equal(P.controllerPlatform('Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/159', false), 'web');
  assert.equal(P.controllerPlatform('Mozilla/5.0 (Windows NT 10.0)', true), 'ios'); // WKWebView shell bridge
});

test('pairingCodeValid / controllerNameValid', () => {
  assert.equal(P.pairingCodeValid('012345'), true);
  assert.equal(P.pairingCodeValid('12345'), false);
  assert.equal(P.pairingCodeValid('1234567'), false);
  assert.equal(P.pairingCodeValid('12a456'), false);
  assert.equal(P.pairingCodeValid(' 123456'), false);
  assert.equal(P.controllerNameValid('我的 iPhone'), true);
  assert.equal(P.controllerNameValid('a'), true);
  assert.equal(P.controllerNameValid('x'.repeat(64)), true);
  assert.equal(P.controllerNameValid('x'.repeat(65)), false);
  assert.equal(P.controllerNameValid(''), false);
  assert.equal(P.controllerNameValid('bad\u0000name'), false);
  assert.equal(P.controllerNameValid('bad\nname'), false);
});

test('helloEnvelope: proto 1, role controller, controller_id + token + client', () => {
  const m = P.helloEnvelope({ controllerId: 'ctl_0123456789abcdef', token: 'rdt_x', client: { name: '我的 iPhone', platform: 'ios', version: '0.1.0' } });
  assert.equal(m.type, 'hello');
  assert.equal(m.id, 'h-1');
  assert.equal(m.payload.proto, 1);
  assert.equal(m.payload.role, 'controller');
  assert.equal(m.payload.controller_id, 'ctl_0123456789abcdef');
  assert.equal(m.payload.token, 'rdt_x');
  assert.deepEqual(m.payload.client, { name: '我的 iPhone', platform: 'ios', version: '0.1.0' });
  // No token in URL — the hello envelope is the only place the credential is sent.
  assert.equal(m.payload.device_id, undefined);
});

test('session.request carries host_device_id and stream preset', () => {
  const m = P.sessionRequestEnvelope('dev_0123456789abcdef', 'balanced', 'r1');
  assert.equal(m.type, 'session.request');
  assert.equal(m.id, 'r1');
  assert.deepEqual(m.payload, { host_device_id: 'dev_0123456789abcdef', stream: { preset: 'balanced' } });
  const noPreset = P.sessionRequestEnvelope('dev_x', '', 'r2');
  assert.deepEqual(noPreset.payload, { host_device_id: 'dev_x' });
});

test('session-scoped envelopes carry session_id', () => {
  const sid = 'ses_0123456789abcdef';
  const close = P.sessionCloseEnvelope(sid, 'user_closed', 'c1');
  assert.equal(close.type, 'session.close');
  assert.equal(close.session_id, sid);
  assert.deepEqual(close.payload, { reason: 'user_closed' });

  const inp = P.inputEnvelope(sid, { kind: 'pointer.click', x: 0.5, y: 0.5, button: 'left', count: 1 }, 'i1');
  assert.equal(inp.type, 'input');
  assert.equal(inp.session_id, sid);
  assert.equal(inp.payload.action.kind, 'pointer.click');

  const mg = P.modeGetEnvelope(sid, 'm1');
  assert.equal(mg.type, 'mode.get');
  assert.equal(mg.session_id, sid);

  const ms = P.modeSetEnvelope(sid, 'root', 'm2');
  assert.equal(ms.type, 'mode.set');
  assert.deepEqual(ms.payload, { mode: 'root' });

  const sc = P.streamConfigureEnvelope(sid, { preset: 'low' }, 's1');
  assert.equal(sc.type, 'stream.configure');
  // Every configure carries the COMPLETE spec (preset base + all fields).
  assert.deepEqual(sc.payload, { preset: 'low', fps: 30, long_edge: 640, quality: 50, max_bitrate_kbps: 4000 });
  const sc2 = P.streamConfigureEnvelope(sid, { preset: 'balanced', fps: 120, quality: 85, max_bitrate_kbps: 0 }, 's2');
  assert.deepEqual(sc2.payload, { preset: 'balanced', fps: 120, long_edge: 960, quality: 85, max_bitrate_kbps: 0 });
});

test('pingEnvelope keeps echo for RTT', () => {
  const m = P.pingEnvelope('p1', 123456);
  assert.equal(m.type, 'ping');
  assert.deepEqual(m.payload, { echo: 123456 });
});

test('parseServerMessage accepts a valid envelope and rejects junk / oversized', () => {
  const ok = P.parseServerMessage(JSON.stringify({ type: 'pong', id: 'p1', payload: { echo: 1 } }));
  assert.equal(ok.ok, true);
  assert.equal(ok.msg.type, 'pong');
  assert.equal(P.parseServerMessage('').ok, false);
  assert.equal(P.parseServerMessage('{').ok, false);
  assert.equal(P.parseServerMessage('[]').ok, false);
  assert.equal(P.parseServerMessage(JSON.stringify({ payload: {} })).ok, false); // no type
  assert.equal(P.parseServerMessage('x'.repeat(P.LIMITS.maxControlBytes + 1)).ok, false);
});

test('describeClose: auth/protocol/rate close codes map to retry policy', () => {
  const auth = P.describeClose(4002);
  assert.equal(auth.clearToken, true);
  assert.equal(auth.retry, false);
  const normal = P.describeClose(1000);
  assert.equal(normal.text, '连接已关闭');
  assert.equal(typeof normal.retry, 'boolean');
  const replaced = P.describeClose(4011);
  assert.equal(replaced.retry, false, 'device replaced must not auto-retry in a loop');
  const lost = P.describeClose(1006);
  assert.equal(lost.retry, true);
  assert.equal(lost.clearToken, false);
  const shutdown = P.describeClose(4014);
  assert.equal(shutdown.retry, true);
  // every code the client can meet has a non-empty name/text
  for (const code of [1000, 1001, 1006, 1011, 4001, 4002, 4003, 4004, 4009, 4010, 4011, 4012, 4013, 4014]) {
    const d = P.describeClose(code);
    assert.ok(d.name && d.text, `describeClose(${code})`);
    assert.equal(typeof d.retry, 'boolean');
  }
});

test('describeError / describeClosedReason / describeFallbackReason always produce text', () => {
  assert.match(P.describeError('PAIR_CODE_INVALID', ''), /配对码/);
  assert.match(P.describeError('SOME_UNKNOWN_CODE_XYZ', 'detail here'), /detail here|未知|错误/);
  assert.equal(P.describeError('INVITE_TIMEOUT', ''), P.describeError('INVITE_TIMEOUT', ''));
  assert.match(P.describeClosedReason('user_closed', null), /结束/);
  assert.match(P.describeClosedReason('rejected', 'busy'), /忙|拒绝/);
  assert.ok(P.describeClosedReason('whatever_new_reason', null).length > 0);
  assert.ok(P.describeFallbackReason('root_not_granted').length > 0);
  assert.equal(P.describeFallbackReason(null), '');
  assert.equal(P.describeFallbackReason('brand_new_reason'), 'brand_new_reason');
});

test('labels: presets, host platforms, controller platforms, edit keys', () => {
  assert.deepEqual([...P.PRESET_NAMES], ['low', 'balanced', 'high']);
  for (const p of P.PRESET_NAMES) assert.ok(P.PRESET_LABELS[p], p);
  assert.equal(P.hostPlatformLabel('android_tv'), 'Android TV');
  assert.equal(P.hostPlatformLabel('android_phone'), 'Android 手机');
  assert.equal(P.hostPlatformLabel('windows'), 'Windows PC');
  assert.equal(P.hostPlatformLabel('weird'), 'weird');
  assert.equal(P.CONTROLLER_PLATFORM_LABELS.web, '网页');
  assert.equal(P.CONTROLLER_PLATFORM_LABELS.ios, 'iOS');
  assert.deepEqual([...P.EDIT_KEY_ORDER], ['Escape', 'Tab', 'Enter', 'Backspace', 'Delete', 'Space']);
  for (const k of P.EDIT_KEY_ORDER) assert.ok(P.KEY_LABELS[k], k);
  assert.deepEqual([...P.BACKEND_MODES], ['auto', 'root', 'nonroot']);
  assert.equal(P.MODE_LABELS.root, 'root');
  assert.equal(P.MODE_LABELS.nonroot, '非 root');
});

test('protocol constants: input rate + text limits are within relay limits', () => {
  assert.ok(P.INPUT_RATE <= P.LIMITS.maxInputPerSec);
  assert.ok(P.INPUT_RATE >= 30, 'pacing must not starve pointer moves');
  assert.equal(P.TEXT_MAX_SCALARS, 1024);
  assert.equal(P.TEXT_MAX_BYTES, 4096);
  assert.equal(P.SCROLL_LIMIT, 20);
  assert.equal(P.LIMITS.maxFrameBytes, 524288);
  assert.equal(P.LIMITS.maxControlBytes, 65536);
  assert.equal(P.LIMITS.helloTimeoutMs, 5000);
});

test('stream v1.5 presets: low/balanced/high carry fps, long_edge, quality, max_bitrate_kbps', () => {
  assert.deepEqual({ ...P.PRESETS.low }, { preset: 'low', fps: 30, long_edge: 640, quality: 50, max_bitrate_kbps: 4000 });
  assert.deepEqual({ ...P.PRESETS.balanced }, { preset: 'balanced', fps: 60, long_edge: 960, quality: 60, max_bitrate_kbps: 12000 });
  assert.deepEqual({ ...P.PRESETS.high }, { preset: 'high', fps: 60, long_edge: 1280, quality: 70, max_bitrate_kbps: 25000 });
  assert.equal(P.PRESET_LABELS.low, '流畅 640p·30fps');
  assert.equal(P.PRESET_LABELS.balanced, '均衡 960p·60fps');
  assert.equal(P.PRESET_LABELS.high, '清晰 1280p·60fps');
  assert.deepEqual({ ...P.presetFor('nope') }, { ...P.PRESETS.balanced });
  assert.equal(P.LIMITS.maxStreamFps, 240);
  assert.equal(P.LIMITS.maxBitrateKbps, 200000);
});

test('stream v1.5 options: standard fps list, quality list, bitrate list (0 = unlimited)', () => {
  assert.deepEqual([...P.FPS_OPTIONS], [30, 60, 120, 144, 165]);
  assert.deepEqual(P.QUALITY_OPTIONS.map((o) => o.value), [45, 55, 65, 75, 85]);
  for (const o of P.QUALITY_OPTIONS) assert.ok(o.label.includes(String(o.value)), o.label);
  assert.deepEqual(P.BITRATE_OPTIONS.map((o) => o.value), [0, 2000, 4000, 8000, 12000, 20000, 30000, 50000]);
  assert.equal(P.BITRATE_OPTIONS[0].label, '不限');
});

test('buildStreamSpec: preset base, explicit overrides, clamping, unknown preset → balanced', () => {
  assert.deepEqual(P.buildStreamSpec(), { preset: 'balanced', fps: 60, long_edge: 960, quality: 60, max_bitrate_kbps: 12000 });
  assert.deepEqual(P.buildStreamSpec({ preset: 'high', fps: 165 }), { preset: 'high', fps: 165, long_edge: 1280, quality: 70, max_bitrate_kbps: 25000 });
  assert.deepEqual(P.buildStreamSpec({ preset: 'weird' }), { preset: 'balanced', fps: 60, long_edge: 960, quality: 60, max_bitrate_kbps: 12000 });
  // clamps: fps 1..240, long_edge 320..1920, quality 40..85, bitrate 0..200000
  assert.deepEqual(P.buildStreamSpec({ fps: 999, long_edge: 4000, quality: 200, max_bitrate_kbps: 999999 }), { preset: 'balanced', fps: 240, long_edge: 1920, quality: 85, max_bitrate_kbps: 200000 });
  assert.deepEqual(P.buildStreamSpec({ fps: 0, long_edge: 10, quality: 1, max_bitrate_kbps: -5 }), { preset: 'balanced', fps: 1, long_edge: 320, quality: 40, max_bitrate_kbps: 0 });
  // wire strings are coerced; empty/garbage falls back to the preset value
  assert.deepEqual(P.buildStreamSpec({ preset: 'low', fps: '120', quality: '', max_bitrate_kbps: null }), { preset: 'low', fps: 120, long_edge: 640, quality: 50, max_bitrate_kbps: 4000 });
  assert.deepEqual(P.buildStreamSpec({ preset: 'low', fps: 'abc', quality: 'x' }), { preset: 'low', fps: 30, long_edge: 640, quality: 50, max_bitrate_kbps: 4000 });
  // 0 bitrate means unlimited and is NOT replaced by the preset default
  assert.equal(P.buildStreamSpec({ preset: 'high', max_bitrate_kbps: 0 }).max_bitrate_kbps, 0);
});

test('maxFpsFor / maxBitrateFor / formatBitrate / describeStreamSpec', () => {
  assert.equal(P.maxFpsFor({ max_stream_fps: 240 }, { capture: { max_fps: 60 } }), 60);
  assert.equal(P.maxFpsFor({ max_stream_fps: 120 }, { capture: { max_fps: 165 } }), 120);
  assert.equal(P.maxFpsFor(null, null), 240);
  assert.equal(P.maxFpsFor({ max_stream_fps: 240 }, { capture: {} }), 240);
  assert.equal(P.maxBitrateFor({ max_bitrate_kbps: 50000 }), 50000);
  assert.equal(P.maxBitrateFor(null), 200000);
  assert.equal(P.formatBitrate(12000), '12.0 Mbps');
  assert.equal(P.formatBitrate(800), '800 kbps');
  assert.equal(P.formatBitrate(0), '0 kbps');
  assert.equal(P.formatBitrate(null), '—');
  const d = P.describeStreamSpec({ preset: 'high', fps: 120 });
  assert.ok(d.includes('120 fps') && d.includes('1280') && d.includes('25 Mbps'), d);
  assert.ok(P.describeStreamSpec({ preset: 'low', max_bitrate_kbps: 0 }).includes('不限'));
});
